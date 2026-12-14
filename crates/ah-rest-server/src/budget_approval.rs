// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Budget approval: raising a tripped spend ceiling and resuming the sessions
//! it paused (`specs/Spend-Circuit-Breakers.md` § "Resuming via CLI, REST, and
//! WebUI" and § "Authority Check and Audit Trail"; milestone M5).
//!
//! Routes:
//! - `POST /api/v1/sessions/{id}/approve-budget` ([`approve_session_budget`])
//! - `POST /api/v1/tasks/{taskId}/approve-budget` ([`approve_task_budget`])
//!
//! # One approval, end to end
//!
//! 1. **The pause.** The session must be `paused_by_budget`; its pause is the
//!    `BudgetCircuitBreakerTripped` its timeline holds
//!    ([`crate::inbox::WaitFold`]), which names the tripped ceiling's scope,
//!    window and unit, the ceiling in force and what was spent. A task's
//!    approval takes the one ceiling its paused sessions stand on.
//! 2. **The top-up.** It must be in the ceiling's unit and raise it: `add`
//!    by a positive amount, or `set` above both the ceiling and the spend,
//!    and fit the ledger's signed 64-bit integer. Its explicit top-ups of
//!    other levels (`topUps`, `--top-up <level>=<delta>`) are positive, fit
//!    the same integer, and are one per level and unit ([`explicit_top_ups`]).
//!    The other ceilings are every policy cap the session's next turn is
//!    weighed against, at any level, except the tripped one
//!    ([`other_ceilings`]): an ancestor level's, a narrower level's and the
//!    tripped level's other windows. The own ceilings of every sibling the
//!    approval resumes (the other sessions paused on the same ceiling) are
//!    checked with them ([`sibling_ceilings`], M5-2 (a)). None is ever
//!    raised automatically. A `set` top-up of a level is the new ceiling of
//!    each of its windows that would trip again, decided in the transaction
//!    (`ah_local_db::BudgetTopUpAmount::Set`, M5-1 (b)).
//! 3. **Who approves.** The organization context is resolved as for every
//!    session decision (`crate::config::resolve_session_org_context`). With
//!    no `[org]` the workspace is solo and its operator holds unlimited
//!    `spend.approve` ([`solo_operator`]): on the single-user daemon a caller
//!    that authenticated with an API key or a signed token, or the
//!    unauthenticated local owner presenting the local approver credential,
//!    which no sandboxed agent can read
//!    (`crate::handlers::proposals::request_presents_local_approver`); on a
//!    hosted server an organization owner or operator.
//!    With `[org]`, the authenticated account must be a person of the
//!    organization who holds `spend.approve` and has a `[org.spend]`
//!    envelope. Refusals are `403 spend_approval_forbidden` or
//!    `spend_envelope_exceeded`, naming the next role of the `spend.approve`
//!    escalation chain.
//! 4. **The transaction** ([`ah_local_db::SpendLedgerStore::approve_budget`]):
//!    the `spend_budget_overrides` audit row is written, then checked
//!    against a concurrent approval of the same pause and the window's spend
//!    against the raised ceiling's hard threshold. Every other ceiling that
//!    would trip again must have an explicit top-up of its level that clears
//!    it (`409 spend_ancestor_top_up_required`, naming each level's minimum,
//!    the largest over the level's re-tripping windows), and a top-up of a
//!    level that would not is refused (`422 spend_top_up_not_required`);
//!    each raised ceiling gets its own row of the same approval. The approver's month approvals, this one
//!    charged its largest single top-up, are checked against their envelope.
//!    A failed check writes nothing.
//! 5. **The gates honour it.** The ceiling is never stored as a number:
//!    every [`ah_spend_gate::SpendGate`] (the proxies' turn gate, the
//!    dispatch gate, the Manager's turn gate) reads the window's approved
//!    top-ups and weighs `base_policy_ceiling + sum(active_overrides)`
//!    ([`ah_spend_gate::SpendGate::effective_limits`]), so the resumed
//!    session's next turn is admitted.
//! 6. **Resume.** Every session of the organization paused on the same
//!    ceiling, or on another ceiling the approval raised
//!    ([`crate::budget_pause::pause_key`]), leaves `paused_by_budget`
//!    in one conditional write each
//!    ([`crate::models::SessionStore::transition_session_status`]), gets
//!    `BudgetOverrideApproved` (which releases its Smart Inbox item) and
//!    `SessionResumed`, and its waiting agent is handed a continuation
//!    ([`wake`]). The pause's page is retracted.
//!
//! While a cap blocks the session, a message, a Manager decision or a plain
//! resume does not release a budget pause ([`paused_by_budget_refusal`]):
//! only an approval raises the ceiling the next turn needs. Once no cap
//! blocks it, the pause is released without one (`crate::budget_release`).

use std::collections::BTreeMap;

use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
use ah_local_db::{
    AbsoluteTopUpFault, BudgetAncestorCeiling, BudgetAncestorGap, BudgetAncestorTopUp,
    BudgetApproval, BudgetApprovalOutcome, BudgetCeilingBase, BudgetCeilingGap, BudgetTopUpAmount,
    SpendApprovalUnit, SpendLedgerStore, SpendRollupKey, SpendTurnScopes, TenantContext,
};
use ah_org_context::{MonthlyUsd, OrgContext, RequestCategory};
use ah_rest_api_contract::budget_approval::{
    NOT_PAUSED_BY_BUDGET, SESSION_PAUSED_BY_BUDGET, SPEND_ANCESTOR_TOP_UP_REQUIRED,
    SPEND_APPROVAL_AMBIGUOUS, SPEND_APPROVAL_FORBIDDEN, SPEND_ENVELOPE_EXCEEDED,
    SPEND_PAUSE_ALREADY_APPROVED, SPEND_TOP_UP_INVALID, SPEND_TOP_UP_NOT_REQUIRED,
};
use ah_rest_api_contract::{
    ApproveBudgetRequest, ApproveBudgetResponse, BudgetAncestorLevel, BudgetPauseState,
    BudgetRaisedAncestor, BudgetResumedSession, BudgetTopUpMode, BudgetTopUpUnit, FilterQuery,
    Session, SessionBudgetOverrideApprovedEvent, SessionDeliverer, SessionEvent, SessionStatus,
    SpendApprovalErrorBody, SpendNextApprover, SpendTopUpGap,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
};

use crate::dependencies::AgentProcessOwnership;
use crate::error::{ServerError, ServerResult};
use crate::inbox::WaitFold;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::spend_dispatch::DispatchTarget;
use crate::state::AppState;

/// The longest approval note kept in the audit row.
pub(crate) const MAX_REASON_CHARS: usize = 2_000;

/// The refusal of a message, a Manager decision or a plain resume that
/// reached a session paused by budget while a cap blocks it:
/// `409 session_paused_by_budget`, naming `blocking`, the cap that blocks
/// (its scope, window, unit, ceiling and spend), and saying how to approve
/// (`specs/Spend-Circuit-Breakers.md` § "Release when no cap blocks").
/// `None` when the blocking cap could not be read: the refusal still says
/// how to approve.
pub(crate) fn paused_by_budget_refusal(
    session_id: &str,
    blocking: Option<&BudgetPauseState>,
) -> ServerError {
    let (cap, example) = match blocking {
        Some(cap) => (
            format!(
                "its {} {} ceiling of {} is spent ({} spent)",
                cap.scope,
                cap.window,
                display(&cap.unit, cap.limit_value),
                display(&cap.unit, cap.spent_value)
            ),
            if cap.suggested_top_up > 0 {
                format!("+{}", display(&cap.unit, cap.suggested_top_up))
            } else {
                "+$50".to_string()
            },
        ),
        None => (
            "a hard spend ceiling tripped".to_string(),
            "+$50".to_string(),
        ),
    };
    refusal(
        StatusCode::CONFLICT,
        SESSION_PAUSED_BY_BUDGET,
        format!(
            "session {session_id} is paused by budget: {cap}, and its next turn would be refused \
             again, so neither a message, a Manager decision nor a plain resume continues it. A \
             person with spend.approve authority raises the ceiling and resumes it with \
             `ah session resume {session_id} --approve-budget <delta>` (for example {example}), \
             POST /api/v1/sessions/{session_id}/approve-budget, or the Smart Inbox. It resumes by \
             itself once no cap blocks it"
        ),
        None,
    )
}

/// [`paused_by_budget_refusal`] naming the cap the session's budget pause
/// stands on, the trip its stored timeline holds, for a delivery that reaches
/// a `paused_by_budget` session without the server's spend policy at hand.
/// The routes that have it weigh the session's current caps first
/// (`crate::budget_release::admit_continuation`), so this names the cap of a
/// session that was paused again between that check and the delivery.
pub(crate) async fn paused_by_budget_refusal_on_record(
    store: &dyn crate::models::SessionStore,
    session_id: &str,
) -> ServerError {
    let events = match store.get_session_events(session_id).await {
        Ok(events) => events,
        Err(error) => {
            tracing::warn!(session_id, %error, "the budget pause of a refused delivery could not be read");
            Vec::new()
        }
    };
    let pause = WaitFold::of(&events)
        .waiting()
        .filter(|waiting| waiting.kind == ah_inbox::InboxItemKind::BudgetApprovalRequired)
        .and_then(|waiting| waiting.budget.clone());
    paused_by_budget_refusal(session_id, pause.as_ref())
}

pub(crate) fn refusal(
    status: StatusCode,
    code: &str,
    detail: String,
    next_approver: Option<SpendNextApprover>,
) -> ServerError {
    ServerError::SpendApproval {
        status,
        body: Box::new(SpendApprovalErrorBody {
            error: code.to_string(),
            detail,
            next_approver,
            top_up_gaps: Vec::new(),
        }),
    }
}

pub(crate) fn invalid(detail: String) -> ServerError {
    refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        SPEND_TOP_UP_INVALID,
        detail,
        None,
    )
}

/// The ledger window of `pause` for session `session_id` of `target`: the
/// rollup row whose spend tripped it, which is also the key its top-ups are
/// recorded under. `None` for a scope or window this server cannot name.
pub(crate) fn window_key(
    pause: &BudgetPauseState,
    target: &DispatchTarget,
    session_id: &str,
) -> Option<SpendRollupKey> {
    let window = SpendWindowKind::parse(&pause.window)?;
    let (kind, id) = match pause.scope.as_str() {
        "branch" => (SpendScopeKind::Branch, session_id.to_string()),
        "campaign" => (SpendScopeKind::Campaign, target.campaign.clone()?),
        "org" => (SpendScopeKind::Org, target.org_id.clone()),
        scope => match scope.split_once(':') {
            Some(("role", id)) => (SpendScopeKind::Role, id.to_string()),
            Some(("department", id)) => (SpendScopeKind::Department, id.to_string()),
            _ => return None,
        },
    };
    let scopes = SpendTurnScopes {
        org_id: target.org_id.clone(),
        team_id: target.department.clone(),
        campaign_id: target.campaign.clone(),
        session_id: session_id.to_string(),
        // Not part of any window key.
        role: String::new(),
    };
    scopes.rollup_key(
        kind,
        &id,
        window,
        i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX),
    )
}

/// Whether `pause` of `session` was decided before an approval of its window
/// raised the ceiling (a refused turn racing the approval). The budget-pause
/// coordinator then leaves the session as it is.
pub(crate) async fn trip_predates_approval(
    state: &AppState,
    session: &Session,
    pause: &BudgetPauseState,
) -> anyhow::Result<bool> {
    let target = crate::spend_dispatch::session_target(state, session)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let Some(key) = window_key(pause, &target, &session.id) else {
        return Ok(false);
    };
    let latest = SpendLedgerStore::new(state.db.pool())
        .latest_override_at(&target.org_id, &key)
        .await?;
    let tripped_at = i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX);
    Ok(latest.is_some_and(|approved_at| approved_at >= tripped_at))
}

/// A session paused by budget, with what an approval of its pause needs.
#[derive(Debug, Clone)]
pub(crate) struct PausedSession {
    pub(crate) session: Session,
    pub(crate) pause: BudgetPauseState,
    pub(crate) target: DispatchTarget,
    /// [`crate::budget_pause::pause_key`]: the sessions sharing it stand on
    /// the same ceiling.
    pub(crate) key: String,
}

/// `session`'s pause, when it is `paused_by_budget` and its timeline holds
/// the trip.
pub(crate) async fn paused_session(
    state: &AppState,
    session: &Session,
) -> ServerResult<Option<PausedSession>> {
    if session.status != SessionStatus::PausedByBudget {
        return Ok(None);
    }
    let history = crate::handlers::sessions::load_session_history(
        state.session_store.as_ref(),
        state.config.recordings_dir.as_deref(),
        &session.id,
        "budget_approval",
    )
    .await;
    let fold = WaitFold::of(&history);
    let Some(pause) = fold
        .waiting_in(Some(&session.status))
        .filter(|waiting| waiting.kind == ah_inbox::InboxItemKind::BudgetApprovalRequired)
        .and_then(|waiting| waiting.budget.clone())
    else {
        return Ok(None);
    };
    let target = crate::spend_dispatch::session_target(state, session).await?;
    let key = crate::budget_pause::pause_key(&pause, &session.id, target.campaign.as_deref());
    Ok(Some(PausedSession {
        session: session.clone(),
        pause,
        target,
        key,
    }))
}

/// Who is asking, as far as an approval can trust it.
pub(crate) struct Caller {
    /// The authenticated account: a signed token's subject, the hosted
    /// principal, or the user a per-user API key maps to.
    account: Option<String>,
    /// Whether the caller authenticated with a credential an agent does not
    /// hold: a signed token or an API key (`AhSdkToken` and the cooperative
    /// `X-User-Id` header do not count).
    authenticated: bool,
    /// Whether the caller presented the local approver credential.
    local_owner: bool,
    /// On a hosted server, whether the caller's live membership role is an
    /// organization owner or operator
    /// ([`AuthenticatedTenantPrincipal::can_access_org_level_resources`]).
    /// Always `false` elsewhere.
    hosted_org_admin: bool,
}

pub(crate) async fn caller(
    state: &AppState,
    principal: &AuthenticatedTenantPrincipal,
    claims: &RequestPrincipal,
    headers: &HeaderMap,
) -> Caller {
    if state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant {
        // The hosted middleware resolved the account from a credential it
        // verified (a signed token or a browser session), never from a header
        // hint, and the role from live membership. A hosted server has no
        // local owner.
        let account = claims
            .0
            .as_ref()
            .map(|claims| claims.sub.clone())
            .or_else(|| principal.user_id.clone());
        return Caller {
            authenticated: account.is_some(),
            account,
            local_owner: false,
            hosted_org_admin: principal.can_access_org_level_resources(),
        };
    }
    let local_owner =
        crate::handlers::proposals::request_presents_local_approver(state, headers).await;
    if let Some(claims) = claims.0.as_ref() {
        return Caller {
            account: Some(claims.sub.clone()),
            authenticated: true,
            local_owner,
            hosted_org_admin: false,
        };
    }
    let api_key = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("ApiKey "))
        .map(str::trim);
    match api_key
        .map(|key| crate::auth::AuthConfig::from_server_config(&state.config).validate_api_key(key))
    {
        Some(Ok(account)) => Caller {
            account,
            authenticated: true,
            local_owner,
            hosted_org_admin: false,
        },
        _ => Caller {
            account: None,
            authenticated: false,
            local_owner,
            hosted_org_admin: false,
        },
    }
}

/// The approver an approval is recorded under.
pub(crate) struct Approver {
    pub(crate) user_id: Option<String>,
    pub(crate) person: Option<String>,
    /// `approved_by` of the event and the response.
    pub(crate) label: String,
    /// The monthly envelope in microdollars; `None` when unlimited.
    pub(crate) envelope_microdollars: Option<u64>,
    /// Who to name when the envelope check fails.
    pub(crate) next: Option<SpendNextApprover>,
}

/// The next role of the `spend.approve` chain after `person`'s, or its first
/// role when `person` is not in it.
fn next_approver(org: &OrgContext, person: Option<&str>) -> Option<SpendNextApprover> {
    let levels = org.escalation_levels(RequestCategory::SpendApprove);
    let position =
        person.and_then(|person| levels.iter().position(|level| level.people.contains(&person)));
    let next = match position {
        Some(index) => levels.get(index + 1),
        None => levels.first(),
    }?;
    Some(SpendNextApprover {
        role: next.role.to_string(),
        people: next.people.iter().map(|person| (*person).to_string()).collect(),
    })
}

pub(crate) fn naming(next: Option<&SpendNextApprover>) -> String {
    match next {
        Some(next) if next.people.is_empty() => {
            format!(
                " The next role of the spend.approve chain is {}.",
                next.role
            )
        }
        Some(next) => format!(
            " The next role of the spend.approve chain is {} ({}).",
            next.role,
            next.people.join(", ")
        ),
        None => " Nobody follows in the spend.approve chain.".to_string(),
    }
}

/// A USD envelope in whole microdollars, rounded down.
fn usd_to_microdollars(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * 1_000_000.0).floor() as u64
}

/// Whether `caller` is the operator of a workspace with no `[org]`, who
/// holds unlimited `spend.approve`.
///
/// - On a hosted server, an authenticated member whose live role is an
///   organization owner or operator. Any other member of the tenant is not:
///   with no `[org]`, nothing grants them `spend.approve`, as the grantee
///   resolver gives a role-less principal no grant either.
/// - Otherwise (the single-user daemon), a caller authenticated by an API
///   key or a signed token, or the unauthenticated local owner of the
///   default tenant presenting the local approver credential, as connector
///   proposals recognise the owner (`crate::handlers::proposals`).
fn solo_operator(mode: crate::config::DeploymentMode, caller: &Caller, org_id: &str) -> bool {
    if mode == crate::config::DeploymentMode::MultiTenant {
        return caller.authenticated && caller.hosted_org_admin;
    }
    caller.authenticated || (caller.local_owner && org_id == ah_local_db::DEFAULT_TENANT_ID)
}

/// Step 3 of the module docs: who approves, and against which envelope.
///
/// `units` are the units of every ceiling the approval raises: a token
/// top-up of any of them needs an unlimited envelope. The `spend.approve`
/// grant is not scoped by level, so holding it covers every level the
/// approval raises (the tripped one and each level it tops up explicitly).
async fn authorize(
    state: &AppState,
    caller: &Caller,
    session: &Session,
    units: &[SpendApprovalUnit],
) -> ServerResult<Approver> {
    let org_id = crate::spend_dispatch::session_tenant(session)?.org_id().as_str().to_string();
    let workspace = (!session.workspace.mount_path.is_empty())
        .then(|| std::path::Path::new(&session.workspace.mount_path));
    let org = crate::config::resolve_session_org_context(&state.db, &org_id, workspace)
        .await
        .map_err(|error| {
            tracing::warn!(
                session_id = %session.id,
                error = %format!("{error:#}"),
                "the organization context of a budget approval could not be resolved"
            );
            refusal(
                StatusCode::FORBIDDEN,
                SPEND_APPROVAL_FORBIDDEN,
                "the organization context of the session's workspace could not be resolved (the \
                 server log says why), so nobody's spend.approve authority can be checked"
                    .to_string(),
                None,
            )
        })?;

    authorize_in(state, caller, &org_id, org.as_ref(), units)
}

/// [`authorize`] against an organization context already resolved: `org`
/// is `None` for a workspace with no `[org]`, whose operator holds
/// unlimited `spend.approve`. The approval of a workspace breaker's window
/// resolves the workspace's own context (`crate::workspace_breaker_approval`).
pub(crate) fn authorize_in(
    state: &AppState,
    caller: &Caller,
    org_id: &str,
    org: Option<&OrgContext>,
    units: &[SpendApprovalUnit],
) -> ServerResult<Approver> {
    let Some(org) = org else {
        // Solo: the operator holds unlimited spend.approve.
        if solo_operator(state.config.deployment_mode, caller, org_id) {
            return Ok(Approver {
                user_id: caller.account.clone(),
                person: None,
                label: caller.account.clone().unwrap_or_else(|| "owner".to_string()),
                envelope_microdollars: None,
                next: None,
            });
        }
        return Err(refusal(
            StatusCode::FORBIDDEN,
            SPEND_APPROVAL_FORBIDDEN,
            if state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant {
                "with no [org] configuration, only an owner or operator of the organization \
                 approves a budget; an [org] with spend.approve grants and [org.spend] envelopes \
                 lets other people approve"
            } else {
                "approving a budget without signing in needs the local approver credential, which \
                 `ah session resume <id> --approve-budget <delta>` presents when it runs on this \
                 machine outside a sandbox; an agent cannot approve its own budget"
            }
            .to_string(),
            None,
        ));
    };

    let person = caller
        .account
        .as_deref()
        .filter(|_| caller.authenticated)
        .and_then(|account| org.person_for_account(account))
        .map(str::to_string);
    let Some(person) = person else {
        let next = next_approver(org, None);
        return Err(refusal(
            StatusCode::FORBIDDEN,
            SPEND_APPROVAL_FORBIDDEN,
            format!(
                "the caller is not signed in as a person of the organization ([[org.people]] \
                 ah-user-ids), so it holds no spend.approve authority.{}",
                naming(next.as_ref())
            ),
            next,
        ));
    };
    let next = next_approver(org, Some(&person));
    if !org.resolve(&person, None).holds(RequestCategory::SpendApprove) {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            SPEND_APPROVAL_FORBIDDEN,
            format!(
                "{person} does not hold the spend.approve grant.{}",
                naming(next.as_ref())
            ),
            next,
        ));
    }
    let envelope_microdollars = match org.spend_envelope(&person) {
        None => {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                SPEND_APPROVAL_FORBIDDEN,
                format!(
                    "{person} has no [org.spend] envelope, which is no spend.approve authority.{}",
                    naming(next.as_ref())
                ),
                next,
            ));
        }
        Some(MonthlyUsd::Unlimited) => None,
        // A token top-up has no USD amount, and a fixed envelope authorizes
        // only a specified amount up to its cap (`MonthlyUsd::covers(None)`).
        Some(MonthlyUsd::Amount(cap)) if units.contains(&SpendApprovalUnit::Tokens) => {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                SPEND_ENVELOPE_EXCEEDED,
                format!(
                    "{person}'s envelope is ${cap:.2} a month, and a token top-up has no USD \
                     amount to check against it: only an unlimited envelope covers one.{}",
                    naming(next.as_ref())
                ),
                next,
            ));
        }
        Some(MonthlyUsd::Amount(cap)) => Some(usd_to_microdollars(cap)),
    };
    Ok(Approver {
        user_id: caller.account.clone(),
        person: Some(person.clone()),
        label: person,
        envelope_microdollars,
        next,
    })
}

/// An amount of `unit` for a person to read.
pub(crate) fn display(unit: &str, value: u64) -> String {
    match unit {
        "usd" => format!("${:.2}", value as f64 / 1_000_000.0),
        _ => format!("{value} {unit}"),
    }
}

/// Step 2 of the module docs, first half: the unit of the top-up `request`
/// makes of `pause`'s ceiling, which must be the ceiling's.
fn top_up_unit(
    request: &ApproveBudgetRequest,
    pause: &BudgetPauseState,
) -> ServerResult<SpendApprovalUnit> {
    let unit = match pause.unit.as_str() {
        "usd" => SpendApprovalUnit::Usd,
        "tokens" => SpendApprovalUnit::Tokens,
        other => {
            return Err(invalid(format!(
                "the tripped ceiling is in {other}, which no top-up raises"
            )));
        }
    };
    if request.unit.as_str() != pause.unit {
        return Err(invalid(format!(
            "the tripped ceiling ({} {}) is in {}, not {}: approve a top-up in {}",
            pause.scope,
            pause.window,
            pause.unit,
            request.unit.as_str(),
            pause.unit
        )));
    }
    Ok(unit)
}

/// Step 2 of the module docs, second half: the top-up `request` makes of a
/// ceiling of `in_force` (the effective ceiling now) for `pause`.
fn top_up_delta(
    request: &ApproveBudgetRequest,
    pause: &BudgetPauseState,
    in_force: u64,
) -> ServerResult<u64> {
    // The ledger stores an amount as a signed 64-bit integer; a larger one
    // is the caller's error (an invalid delta), not the server's.
    if i64::try_from(request.amount).is_err() {
        return Err(invalid(format!(
            "the top-up of the tripped {} {} ceiling is too large: an amount is at most {}",
            pause.scope,
            pause.window,
            i64::MAX
        )));
    }
    let delta = match request.mode {
        BudgetTopUpMode::Add => request.amount,
        BudgetTopUpMode::Set => {
            if request.amount <= pause.spent_value {
                return Err(invalid(format!(
                    "a new ceiling of {} is not above the {} already spent",
                    display(&pause.unit, request.amount),
                    display(&pause.unit, pause.spent_value)
                )));
            }
            request.amount.saturating_sub(in_force)
        }
    };
    if delta == 0 {
        return Err(invalid(format!(
            "the top-up must raise the ceiling of {}",
            display(&pause.unit, in_force)
        )));
    }
    Ok(delta)
}

/// The base of the raised ceiling (step 3 of the specification's "Clear
/// `PausedByBudget` and resume"): the current cap of the tripped window in
/// `unit` before approved top-ups, with its hard threshold, and the ceiling
/// in force now (that cap plus the window's approved top-ups). The current
/// cap is the policy's, as the layers resolve it now, or, for the task's
/// `campaign` `per_campaign` window that the policy does not cap, the task's
/// own ceiling, which the session's turn gate weighs there
/// ([`crate::spend_dispatch::task_ceiling_cap`]).
///
/// `None` when no current cap caps the window in the unit: there is nothing
/// to approve, and the session is released instead
/// ([`crate::budget_release`], `specs/Spend-Circuit-Breakers.md` § "Release
/// when no cap blocks").
pub(crate) async fn ceiling_now(
    state: &AppState,
    paused: &PausedSession,
    key: &SpendRollupKey,
    unit: SpendApprovalUnit,
) -> ServerResult<Option<(BudgetCeilingBase, u8, u64)>> {
    let branch_role = if key.scope_kind == SpendScopeKind::Role {
        key.scope_id.clone()
    } else {
        crate::spend_dispatch::session_role(&paused.session)
    };
    let usd = unit == SpendApprovalUnit::Usd;
    let mut current =
        crate::spend_dispatch::policy_ceiling(state, &paused.target, &branch_role, key, usd)
            .await?;
    if current.is_none() {
        current = crate::spend_dispatch::task_ceiling_cap(state, &paused.session, &paused.target)
            .await?
            .filter(|limit| {
                limit.scope_kind == key.scope_kind
                    && limit.scope_id == key.scope_id
                    && limit.window == key.window_kind
            })
            .and_then(|limit| {
                let cap = if usd {
                    limit.usd_microdollars
                } else {
                    limit.tokens
                };
                cap.map(|cap| (cap, limit.hard_limit_percent))
            });
    }
    let Some((cap, hard_limit_percent)) = current else {
        return Ok(None);
    };
    let (approved_usd, approved_tokens) = SpendLedgerStore::new(state.db.pool())
        .override_totals(&paused.target.org_id, key)
        .await
        .map_err(|error| ServerError::Internal(format!("reading the spend ledger: {error}")))?;
    let approved = if usd { approved_usd } else { approved_tokens };
    Ok(Some((
        BudgetCeilingBase::Policy(cap),
        hard_limit_percent,
        cap.saturating_add(approved),
    )))
}

/// `POST /api/v1/sessions/{id}/approve-budget`.
pub async fn approve_session_budget(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Extension(claims): Extension<RequestPrincipal>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(request): Json<ApproveBudgetRequest>,
) -> ServerResult<Json<ApproveBudgetResponse>> {
    let internal =
        crate::handlers::sessions::require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let Some(paused) = paused_session(&state, &internal.session).await? else {
        return Err(refusal(
            StatusCode::CONFLICT,
            NOT_PAUSED_BY_BUDGET,
            format!(
                "session {session_id} is {}, not paused by budget: there is no tripped ceiling to \
                 raise",
                internal.session.status
            ),
            None,
        ));
    };
    let caller = caller(&state, &principal, &claims, &headers).await;
    approve(&state, &tenant_ctx, &caller, paused, request).await.map(Json)
}

/// `POST /api/v1/tasks/{taskId}/approve-budget`: the ceiling the task's
/// paused sessions stand on, and every session paused on it.
pub async fn approve_task_budget(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Extension(claims): Extension<RequestPrincipal>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
    Json(request): Json<ApproveBudgetRequest>,
) -> ServerResult<Json<ApproveBudgetResponse>> {
    // Refuses a task the tenant does not hold.
    crate::spend_dispatch::task_target(&state, &tenant_ctx, &task_id).await?;
    let sessions = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                task_id: Some(task_id.clone()),
                ..FilterQuery::default()
            },
            tenant_ctx.org_id().as_str(),
            crate::handlers::sessions::allow_unscoped_sessions(&state),
        )
        .await?;
    let mut by_ceiling: BTreeMap<String, Vec<PausedSession>> = BTreeMap::new();
    for session in sessions
        .iter()
        .filter(|session| session.status == SessionStatus::PausedByBudget)
    {
        if let Some(paused) = paused_session(&state, session).await? {
            by_ceiling.entry(paused.key.clone()).or_default().push(paused);
        }
    }
    let mut ceilings = by_ceiling.into_values();
    let (Some(mut paused), None) = (ceilings.next(), ceilings.next()) else {
        let (code, detail) = if sessions.iter().any(|s| s.status == SessionStatus::PausedByBudget) {
            (
                SPEND_APPROVAL_AMBIGUOUS,
                format!(
                    "the paused sessions of task {task_id} stand on more than one tripped \
                     ceiling; approve each with POST /api/v1/sessions/{{id}}/approve-budget"
                ),
            )
        } else {
            (
                NOT_PAUSED_BY_BUDGET,
                format!("no session of task {task_id} is paused by budget"),
            )
        };
        return Err(refusal(StatusCode::CONFLICT, code, detail, None));
    };
    // The earliest trip stands for the pause, as in the Smart Inbox item.
    paused.sort_by_key(|paused| paused.pause.tripped_at_ms);
    let first = paused.remove(0);
    let caller = caller(&state, &principal, &claims, &headers).await;
    approve(&state, &tenant_ctx, &caller, first, request).await.map(Json)
}

fn level_kind(level: BudgetAncestorLevel) -> SpendScopeKind {
    match level {
        BudgetAncestorLevel::Branch => SpendScopeKind::Branch,
        BudgetAncestorLevel::Campaign => SpendScopeKind::Campaign,
        BudgetAncestorLevel::Role => SpendScopeKind::Role,
        BudgetAncestorLevel::Department => SpendScopeKind::Department,
        BudgetAncestorLevel::Org => SpendScopeKind::Org,
    }
}

/// The level of a scope kind, as `--top-up` and `topUps` name it; `None`
/// for the Manager's own budget, which no approval tops up: it is raised in
/// configuration (`specs/Spend-Circuit-Breakers.md` § "The Manager's own
/// budget", item 7). No session's gate holds that scope and the override
/// table refuses it, so the approval paths never meet it.
pub(crate) fn kind_level(kind: SpendScopeKind) -> Option<BudgetAncestorLevel> {
    match kind {
        SpendScopeKind::Branch => Some(BudgetAncestorLevel::Branch),
        SpendScopeKind::Campaign => Some(BudgetAncestorLevel::Campaign),
        SpendScopeKind::Role => Some(BudgetAncestorLevel::Role),
        SpendScopeKind::Department => Some(BudgetAncestorLevel::Department),
        SpendScopeKind::Org => Some(BudgetAncestorLevel::Org),
        SpendScopeKind::ManagerOwn => None,
    }
}

/// The name of a scope kind's level, for a message: the `--top-up` level, or
/// the scope kind's own name when no approval tops it up.
pub(crate) fn level_name(kind: SpendScopeKind) -> &'static str {
    kind_level(kind).map_or(kind.as_str(), |level| level.as_str())
}

pub(crate) fn ledger_unit(unit: BudgetTopUpUnit) -> SpendApprovalUnit {
    match unit {
        BudgetTopUpUnit::Usd => SpendApprovalUnit::Usd,
        BudgetTopUpUnit::Tokens => SpendApprovalUnit::Tokens,
    }
}

pub(crate) fn wire_unit(unit: SpendApprovalUnit) -> BudgetTopUpUnit {
    match unit {
        SpendApprovalUnit::Usd => BudgetTopUpUnit::Usd,
        SpendApprovalUnit::Tokens => BudgetTopUpUnit::Tokens,
    }
}

/// A top-up for a person to read and to type back: `+$12.01` (USD rounded
/// up to the cent, so it still clears what it names) or `+40001t`.
pub(crate) fn top_up_text(unit: SpendApprovalUnit, value: u64) -> String {
    match unit {
        SpendApprovalUnit::Usd => {
            let cents = value.div_ceil(10_000);
            format!("+${}.{:02}", cents / 100, cents % 100)
        }
        SpendApprovalUnit::Tokens => format!("+{value}t"),
    }
}

/// The request's explicit top-ups of other levels, checked on their own:
/// positive, within the ledger's signed 64-bit integer, and one per level
/// and unit (`spend_top_up_invalid` otherwise). Which levels need one, and
/// whether a `set` amount is a valid new ceiling, depends on the ceilings
/// (the ledger transaction).
pub(crate) fn explicit_top_ups(
    request: &ApproveBudgetRequest,
) -> ServerResult<Vec<ah_rest_api_contract::BudgetAncestorTopUp>> {
    let mut top_ups: Vec<ah_rest_api_contract::BudgetAncestorTopUp> =
        Vec::with_capacity(request.top_ups.len());
    for top_up in &request.top_ups {
        if top_up.amount == 0 {
            return Err(invalid(format!(
                "the top-up of the {} level must be positive",
                top_up.level.as_str()
            )));
        }
        // The ledger stores an amount as a signed 64-bit integer; a larger
        // one is the caller's error, not the server's.
        if i64::try_from(top_up.amount).is_err() {
            return Err(invalid(format!(
                "the top-up of the {} level is too large",
                top_up.level.as_str()
            )));
        }
        if top_up.mode == BudgetTopUpMode::Set && top_up.unit == BudgetTopUpUnit::Tokens {
            // The `--approve-budget` grammar has no absolute token ceiling.
            return Err(invalid(format!(
                "the top-up of the {} level sets a token ceiling, which no approval does: give \
                 an addition (+2M-tokens)",
                top_up.level.as_str()
            )));
        }
        if top_ups
            .iter()
            .any(|earlier| earlier.level == top_up.level && earlier.unit == top_up.unit)
        {
            return Err(invalid(format!(
                "the {} level is topped up twice in {}: give one top-up per level and unit",
                top_up.level.as_str(),
                top_up.unit.as_str()
            )));
        }
        top_ups.push(*top_up);
    }
    Ok(top_ups)
}

/// Every other ceiling of `paused`'s session: each capped unit of each
/// policy cap a turn of the session is weighed against, at any level, in
/// the window instance its next turn falls in (now), except the tripped
/// ceiling itself (the window at `tripped` in `tripped_unit`). That is an
/// ancestor level's ceiling, a narrower level's (the session's own when the
/// campaign tripped), and another window or unit of the tripped level (the
/// organization's month when its day tripped).
async fn other_ceilings(
    state: &AppState,
    paused: &PausedSession,
    tripped: &SpendRollupKey,
    tripped_unit: SpendApprovalUnit,
    now_ms: i64,
) -> ServerResult<Vec<BudgetAncestorCeiling>> {
    let role = crate::spend_dispatch::session_role(&paused.session);
    let limits =
        crate::spend_dispatch::session_limits(state, &paused.target, &role, &paused.session.id)
            .await?;
    let scopes = SpendTurnScopes {
        org_id: paused.target.org_id.clone(),
        team_id: paused.target.department.clone(),
        campaign_id: paused.target.campaign.clone(),
        session_id: paused.session.id.clone(),
        role,
    };
    let mut ceilings = Vec::new();
    for limit in limits {
        let Some(key) = scopes.rollup_key(limit.scope_kind, &limit.scope_id, limit.window, now_ms)
        else {
            continue;
        };
        for (unit, cap) in [
            (SpendApprovalUnit::Usd, limit.usd_microdollars),
            (SpendApprovalUnit::Tokens, limit.tokens),
        ] {
            let Some(policy_cap) = cap else {
                continue;
            };
            if key == *tripped && unit == tripped_unit {
                continue;
            }
            ceilings.push(BudgetAncestorCeiling {
                level: limit.scope_kind,
                key: key.clone(),
                unit,
                policy_cap,
                hard_limit_percent: limit.hard_limit_percent,
            });
        }
    }
    Ok(ceilings)
}

/// The ceilings that only a resumed sibling's turns are weighed against, by
/// window and unit, with the sibling they belong to.
#[derive(Debug, Default)]
struct SiblingCeilings {
    owners: Vec<(SpendRollupKey, SpendApprovalUnit, String)>,
}

impl SiblingCeilings {
    /// The sibling whose own ceiling `key` in `unit` is, if it is one.
    fn owner(&self, key: &SpendRollupKey, unit: SpendApprovalUnit) -> Option<&str> {
        self.owners
            .iter()
            .find(|(owned, owned_unit, _)| owned == key && *owned_unit == unit)
            .map(|(_, _, session)| session.as_str())
    }
}

/// Add to `ceilings` the own ceilings of every sibling of `paused` the
/// approval resumes (M5-2 (a), the operator's answer of 2026-11-24): each
/// other session of the organization paused on the same ceiling (its
/// [`crate::budget_pause::pause_key`]), whose other ceilings
/// ([`other_ceilings`], with its own role, campaign, department and branch)
/// that are not already among `ceilings` (one window and unit) are checked
/// by the transaction like the session's. Returns which sibling each added
/// ceiling belongs to, for the refusal's detail.
async fn sibling_ceilings(
    state: &AppState,
    tenant_ctx: &TenantContext,
    paused: &PausedSession,
    unit: SpendApprovalUnit,
    now_ms: i64,
    ceilings: &mut Vec<BudgetAncestorCeiling>,
) -> ServerResult<SiblingCeilings> {
    let candidates = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: Some(SessionStatus::PausedByBudget.to_string()),
                ..FilterQuery::default()
            },
            tenant_ctx.org_id().as_str(),
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
        .await?;
    let mut siblings = SiblingCeilings::default();
    for session in &candidates {
        if session.id == paused.session.id || session.status != SessionStatus::PausedByBudget {
            continue;
        }
        let Some(sibling) = Box::pin(paused_session(state, session)).await? else {
            continue;
        };
        if sibling.key != paused.key {
            continue;
        }
        // The sibling stands on the same ceiling; its own ledger window of it
        // is excluded as the session's is.
        let Some(tripped) = window_key(&sibling.pause, &sibling.target, &sibling.session.id) else {
            continue;
        };
        for ceiling in Box::pin(other_ceilings(state, &sibling, &tripped, unit, now_ms)).await? {
            let known = ceilings
                .iter()
                .any(|known| known.key == ceiling.key && known.unit == ceiling.unit);
            if known {
                continue;
            }
            siblings.owners.push((
                ceiling.key.clone(),
                ceiling.unit,
                sibling.session.id.clone(),
            ));
            ceilings.push(ceiling);
        }
    }
    Ok(siblings)
}

/// The refusal of a top-up of `level` in `unit` that raises nothing:
/// `422 spend_top_up_not_required`. `bound` says whether the session has
/// such a ceiling at all (it does, and none would trip again); `tripped`
/// says whether the level and unit are the tripped ceiling's, whose own
/// top-up is the approval's amount.
fn not_required(level: &str, unit: &str, bound: bool, tripped: bool) -> ServerError {
    let detail = if bound {
        format!(
            "no {unit} ceiling of the {level} level would trip again after this approval, so it \
             takes no top-up; nothing was written"
        )
    } else if tripped {
        format!(
            "the session has no {unit} ceiling at the {level} level other than the tripped one, \
             whose top-up is the approval's own amount (--approve-budget), so there is nothing \
             else to top up; nothing was written"
        )
    } else {
        format!(
            "the session has no {unit} ceiling at the {level} level, so there is nothing to top \
             up; nothing was written"
        )
    };
    refusal(
        StatusCode::UNPROCESSABLE_ENTITY,
        SPEND_TOP_UP_NOT_REQUIRED,
        detail,
        None,
    )
}

/// The request's explicit top-ups as the ledger takes them: an addition, or
/// an absolute new ceiling, which the transaction makes the new ceiling of
/// each of the level's windows that would trip again, each recorded as its
/// own difference from its ceiling in force (M5-1 (b),
/// `ah_local_db::BudgetTopUpAmount::Set`).
pub(crate) fn ledger_top_ups(
    requested: &[ah_rest_api_contract::BudgetAncestorTopUp],
) -> Vec<BudgetAncestorTopUp> {
    requested
        .iter()
        .map(|top_up| BudgetAncestorTopUp {
            level: level_kind(top_up.level),
            unit: ledger_unit(top_up.unit),
            amount: match top_up.mode {
                BudgetTopUpMode::Add => BudgetTopUpAmount::Add(top_up.amount),
                BudgetTopUpMode::Set => BudgetTopUpAmount::Set(top_up.amount),
            },
        })
        .collect()
}

/// The refusal of an absolute top-up that cannot be the new ceiling of one
/// of its level's windows that would trip again:
/// `422 spend_top_up_invalid`, naming the window and why.
#[allow(clippy::too_many_arguments)]
pub(crate) fn absolute_top_up_refusal(
    level: SpendScopeKind,
    key: &SpendRollupKey,
    unit: SpendApprovalUnit,
    new_ceiling: u64,
    in_force: u64,
    spent: u64,
    hard_limit_percent: u8,
    fault: AbsoluteTopUpFault,
) -> ServerError {
    let level_name = level_name(level);
    let ceiling = format!(
        "the {} {} ceiling",
        ah_spend_gate::scope_name(level, &key.scope_id),
        key.window_kind.as_str()
    );
    let amount = top_up_text(unit, new_ceiling);
    let amount = amount.trim_start_matches('+');
    let unit_name = unit.as_str();
    let why = match fault {
        AbsoluteTopUpFault::NotAboveCeiling => format!(
            "{amount} is not above the {} ceiling in force of {ceiling}, and an absolute top-up \
             never lowers a ceiling or leaves it as it is",
            display(unit_name, in_force)
        ),
        AbsoluteTopUpFault::NotAboveSpend => format!(
            "a new {level_name} ceiling of {amount} is not above the {} its window already spent \
             ({ceiling})",
            display(unit_name, spent)
        ),
        AbsoluteTopUpFault::StillTrips => format!(
            "{} spent leaves a ceiling of {amount} at or above its {hard_limit_percent}% hard \
             threshold, so {ceiling} would trip again",
            display(unit_name, spent)
        ),
    };
    invalid(format!(
        "--top-up {level_name}={amount} is the new ceiling of each {level_name} ceiling in \
         {unit_name} that would trip again, but {why}: give a new ceiling that clears each of \
         them, or an addition (--top-up {level_name}=+<amount>); nothing was written"
    ))
}

/// The refusal of an approval that would leave other ceilings of the
/// session tripping again: `409 spend_ancestor_top_up_required` naming each
/// level and its minimum (the largest over its re-tripping ceilings in the
/// unit), or `422 spend_top_up_invalid` when a level's hard threshold is 0%,
/// which no top-up clears.
fn ancestor_gaps_refusal(
    pause: &BudgetPauseState,
    unit: SpendApprovalUnit,
    delta: u64,
    gaps: &[BudgetAncestorGap],
    ceilings: &[BudgetCeilingGap],
    siblings: &SiblingCeilings,
) -> ServerError {
    let mut wire = Vec::with_capacity(gaps.len());
    for gap in gaps {
        let Some(minimum) = gap.minimum else {
            return invalid(format!(
                "the {} ceiling in {} stands at its hard threshold, which is 0%, so no top-up \
                 clears it and the session cannot resume until the policy changes",
                gap.level.as_str(),
                gap.unit.as_str()
            ));
        };
        let Some(level) = kind_level(gap.level) else {
            continue;
        };
        wire.push(SpendTopUpGap {
            level,
            unit: wire_unit(gap.unit),
            minimum,
        });
    }
    let needs: Vec<String> = wire
        .iter()
        .map(|gap| {
            format!(
                "{} needs at least {}",
                gap.level.as_str(),
                top_up_text(ledger_unit(gap.unit), gap.minimum)
            )
        })
        .collect();
    let flags: Vec<String> = wire
        .iter()
        .map(|gap| {
            format!(
                "--top-up {}={}",
                gap.level.as_str(),
                top_up_text(ledger_unit(gap.unit), gap.minimum)
            )
        })
        .collect();
    // A resumed sibling's own ceiling that would trip again is named with
    // the sibling and its own gap (M5-2 (a)).
    let mut owned: Vec<String> = Vec::new();
    for ceiling in ceilings {
        let Some(session) = siblings.owner(&ceiling.key, ceiling.unit) else {
            continue;
        };
        let gap = ceiling.minimum.map_or_else(
            || "cannot be cleared".to_string(),
            |minimum| format!("needs at least {}", top_up_text(ceiling.unit, minimum)),
        );
        owned.push(format!(
            "session {session}'s own {} {} ceiling {gap}",
            level_name(ceiling.level),
            ceiling.key.window_kind.as_str()
        ));
    }
    let siblings_text = if owned.is_empty() {
        String::new()
    } else {
        format!(
            " (sibling sessions this approval resumes: {})",
            owned.join(", ")
        )
    };
    let detail = format!(
        "approving {} on the {} {} ceiling alone leaves other ceilings of the session, or of the \
         sibling sessions it resumes, at their hard threshold, so they would be paused again on \
         their next turn: {}{}. Approve again with an explicit top-up of each level, which raises \
         each of its ceilings that would trip again by that amount (`{}` with `ah session \
         resume`, or `topUps` in the request); nothing was written",
        top_up_text(unit, delta),
        pause.scope,
        pause.window,
        needs.join(", "),
        siblings_text,
        flags.join(" ")
    );
    ServerError::SpendApproval {
        status: StatusCode::CONFLICT,
        body: Box::new(SpendApprovalErrorBody {
            error: SPEND_ANCESTOR_TOP_UP_REQUIRED.to_string(),
            detail,
            next_approver: None,
            top_up_gaps: wire,
        }),
    }
}

/// Steps 2 to 6 of the module docs for `paused`'s ceiling, and the other
/// ceilings the request tops up explicitly.
async fn approve(
    state: &AppState,
    tenant_ctx: &TenantContext,
    caller: &Caller,
    paused: PausedSession,
    request: ApproveBudgetRequest,
) -> ServerResult<ApproveBudgetResponse> {
    let pause = &paused.pause;
    let unit = top_up_unit(&request, pause)?;
    let reason = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_string);
    if reason.as_ref().is_some_and(|reason| reason.chars().count() > MAX_REASON_CHARS) {
        return Err(ServerError::BadRequest(format!(
            "an approval's reason is at most {MAX_REASON_CHARS} characters"
        )));
    }
    let key = window_key(pause, &paused.target, &paused.session.id).ok_or_else(|| {
        ServerError::Internal(format!(
            "the tripped ceiling {} {} of session {} names no ledger window",
            pause.scope, pause.window, paused.session.id
        ))
    })?;
    let requested = explicit_top_ups(&request)?;
    let units: Vec<SpendApprovalUnit> = std::iter::once(unit)
        .chain(requested.iter().map(|top_up| ledger_unit(top_up.unit)))
        .collect();
    let approver = authorize(state, caller, &paused.session, &units).await?;
    let Some((ceiling, hard_limit_percent, in_force)) =
        ceiling_now(state, &paused, &key, unit).await?
    else {
        // The fallback to the ceiling the trip recorded is gone: a window no
        // current cap caps has nothing to approve, so the session is
        // released, or named the cap that still blocks it.
        return Err(Box::pin(crate::budget_release::release_uncapped(state, &paused)).await);
    };
    let delta = top_up_delta(&request, pause, in_force)?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    // Boxed, as the route's other large awaits are: the approval runs deep
    // in a request's stack (the round B note in the M5 milestone).
    let mut others = Box::pin(other_ceilings(state, &paused, &key, unit, now_ms)).await?;
    let siblings = Box::pin(sibling_ceilings(
        state,
        tenant_ctx,
        &paused,
        unit,
        now_ms,
        &mut others,
    ))
    .await?;
    let top_ups = ledger_top_ups(&requested);
    let approved_kind = key.scope_kind;
    let outcome = SpendLedgerStore::new(state.db.pool())
        .approve_budget(&BudgetApproval {
            org_id: paused.target.org_id.clone(),
            team_id: paused.target.department.clone(),
            key,
            unit,
            delta,
            ceiling,
            hard_limit_percent,
            tripped_at_ms: i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX),
            ancestors: others,
            ancestor_top_ups: top_ups,
            approved_by_user_id: approver.user_id.clone(),
            approved_by_person_id: approver.person.clone(),
            envelope_microdollars: approver.envelope_microdollars,
            month_start_ms: SpendWindowKind::Monthly.window_start_ms(now_ms),
            reason: reason.clone(),
            created_at_ms: now_ms,
        })
        .await
        .map_err(|error| {
            ServerError::Internal(format!("recording the budget approval: {error}"))
        })?;
    let (override_id, new_limit, spent, raised, envelope_charge) = match outcome {
        BudgetApprovalOutcome::Approved {
            override_id,
            new_limit,
            spent,
            ancestors,
            envelope_charge,
        } => (override_id, new_limit, spent, ancestors, envelope_charge),
        BudgetApprovalOutcome::EnvelopeExceeded {
            used_before,
            envelope,
            charge,
        } => {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                SPEND_ENVELOPE_EXCEEDED,
                format!(
                    "{} approved {} of a {} monthly envelope this month, so an approval charging \
                     {} (its largest single top-up) exceeds it.{}",
                    approver.label,
                    display("usd", used_before),
                    display("usd", envelope),
                    display("usd", charge),
                    naming(approver.next.as_ref())
                ),
                approver.next,
            ));
        }
        BudgetApprovalOutcome::AlreadyApproved => {
            return Err(refusal(
                StatusCode::CONFLICT,
                SPEND_PAUSE_ALREADY_APPROVED,
                format!(
                    "the {} {} ceiling was already raised since it tripped; its sessions are \
                     resuming",
                    pause.scope, pause.window
                ),
                None,
            ));
        }
        BudgetApprovalOutcome::StillTripped { spent, new_limit } => {
            return Err(invalid(format!(
                "{} spent leaves a ceiling of {} at or above its {}% hard threshold: approve a \
                 larger top-up (the suggested one is +{})",
                display(&pause.unit, spent),
                display(&pause.unit, new_limit),
                hard_limit_percent,
                display(&pause.unit, pause.suggested_top_up)
            )));
        }
        BudgetApprovalOutcome::AncestorTopUpsRequired { gaps, ceilings } => {
            return Err(ancestor_gaps_refusal(
                pause, unit, delta, &gaps, &ceilings, &siblings,
            ));
        }
        BudgetApprovalOutcome::AbsoluteTopUpInvalid {
            level,
            key,
            unit,
            new_ceiling,
            in_force,
            spent,
            hard_limit_percent,
            fault,
        } => {
            return Err(absolute_top_up_refusal(
                level,
                &key,
                unit,
                new_ceiling,
                in_force,
                spent,
                hard_limit_percent,
                fault,
            ));
        }
        BudgetApprovalOutcome::TopUpNotRequired {
            level,
            unit: level_unit,
            bound,
        } => {
            return Err(not_required(
                level_name(level),
                level_unit.as_str(),
                bound,
                (level, level_unit) == (approved_kind, unit),
            ));
        }
    };

    // Every raised ceiling answers the sessions paused on it: the tripped
    // one's, and each other raised ceiling's (whose window now has a top-up made
    // after their trip, so their own approval would be refused as already
    // approved).
    let campaign = paused.target.campaign.as_deref();
    let mut ceilings = vec![RaisedForResume {
        key: paused.key.clone(),
        event: SessionBudgetOverrideApprovedEvent {
            override_id: override_id.clone().into_bytes(),
            scope: pause.scope.clone().into_bytes(),
            window: pause.window.clone().into_bytes(),
            unit: pause.unit.clone().into_bytes(),
            delta,
            new_limit,
            approved_by: approver.label.clone().into_bytes(),
            reason: reason.clone().unwrap_or_default().into_bytes(),
            timestamp: u64::try_from(now_ms).unwrap_or_default(),
        },
        message: resume_message(
            &pause.scope,
            &pause.window,
            &pause.unit,
            new_limit,
            &approver.label,
            delta,
        ),
    }];
    let mut ancestors = Vec::with_capacity(raised.len());
    for ancestor in &raised {
        let Some(level) = kind_level(ancestor.level) else {
            continue;
        };
        let scope = ah_spend_gate::scope_name(ancestor.level, &ancestor.key.scope_id);
        let window = ancestor.key.window_kind.as_str();
        let unit = ancestor.unit.as_str();
        // A `per_branch` window and the branch scope belong to one session,
        // which is a resumed sibling's when the approval raised its own.
        let owner = match (ancestor.key.window_kind, ancestor.level) {
            (SpendWindowKind::PerBranch, _) => ancestor.key.window_id.as_str(),
            (_, SpendScopeKind::Branch) => ancestor.key.scope_id.as_str(),
            _ => paused.session.id.as_str(),
        };
        ceilings.push(RaisedForResume {
            key: crate::budget_pause::ceiling_key(&scope, window, owner, campaign),
            event: SessionBudgetOverrideApprovedEvent {
                override_id: ancestor.override_id.clone().into_bytes(),
                scope: scope.clone().into_bytes(),
                window: window.to_string().into_bytes(),
                unit: unit.to_string().into_bytes(),
                delta: ancestor.delta,
                new_limit: ancestor.new_limit,
                approved_by: approver.label.clone().into_bytes(),
                reason: reason.clone().unwrap_or_default().into_bytes(),
                timestamp: u64::try_from(now_ms).unwrap_or_default(),
            },
            message: resume_message(
                &scope,
                window,
                unit,
                ancestor.new_limit,
                &approver.label,
                ancestor.delta,
            ),
        });
        ancestors.push(BudgetRaisedAncestor {
            override_id: ancestor.override_id.clone(),
            level,
            scope,
            window: window.to_string(),
            unit: wire_unit(ancestor.unit),
            delta: ancestor.delta,
            new_limit: ancestor.new_limit,
            spent: ancestor.spent,
        });
    }
    let mut resumed = Vec::new();
    for (session_id, index) in sessions_paused_on(state, tenant_ctx, &paused, &ceilings).await? {
        let ceiling = &ceilings[index];
        resumed.push(resume(state, &session_id, &ceiling.event, &ceiling.message).await);
    }
    for ceiling in &ceilings {
        retract_pages(state, &paused.target.org_id, &ceiling.key).await;
    }
    tracing::info!(
        target: "ah_audit",
        event = "budget_override_approved",
        override_id = %override_id,
        scope = %pause.scope,
        window = %pause.window,
        unit = %pause.unit,
        delta,
        new_limit,
        ancestors = ancestors.len(),
        envelope_charge,
        approved_by = %approver.label,
        resumed = resumed.len(),
        "a spend ceiling was raised and its sessions resumed"
    );
    Ok(ApproveBudgetResponse {
        override_id,
        scope: pause.scope.clone(),
        window: pause.window.clone(),
        unit: pause.unit.clone(),
        delta,
        new_limit,
        spent,
        approved_by: approver.label,
        resumed,
        ancestors,
    })
}

/// A ceiling an approval raised, with what a session paused on it is told
/// when it resumes.
struct RaisedForResume {
    /// [`crate::budget_pause::pause_key`] of the ceiling.
    key: String,
    event: SessionBudgetOverrideApprovedEvent,
    message: String,
}

/// The continuation a resumed session's agent is handed.
pub(crate) fn resume_message(
    scope: &str,
    window: &str,
    unit: &str,
    new_limit: u64,
    approved_by: &str,
    delta: u64,
) -> String {
    format!(
        "The spend budget was raised: the {scope} {window} ceiling is now {} ({approved_by} \
         approved +{}). Continue the task from where you stopped.",
        display(unit, new_limit),
        display(unit, delta),
    )
}

/// The sessions of the organization paused on one of `ceilings`, each with
/// the index of the ceiling it stands on; `paused`'s own first, on the
/// tripped ceiling (index 0).
async fn sessions_paused_on(
    state: &AppState,
    tenant_ctx: &TenantContext,
    paused: &PausedSession,
    ceilings: &[RaisedForResume],
) -> ServerResult<Vec<(String, usize)>> {
    let candidates = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: Some(SessionStatus::PausedByBudget.to_string()),
                ..FilterQuery::default()
            },
            tenant_ctx.org_id().as_str(),
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
        .await?;
    let mut ids = vec![(paused.session.id.clone(), 0)];
    for session in &candidates {
        if session.id == paused.session.id || session.status != SessionStatus::PausedByBudget {
            continue;
        }
        if let Some(sibling) = paused_session(state, session).await? {
            if let Some(index) = ceilings.iter().position(|ceiling| ceiling.key == sibling.key) {
                ids.push((session.id.clone(), index));
            }
        }
    }
    Ok(ids)
}

/// Resume one session paused on the approved ceiling (step 6 of the module
/// docs). Never fails the approval, which is already recorded: what happened
/// is reported per session.
pub(crate) async fn resume(
    state: &AppState,
    session_id: &str,
    approved: &SessionBudgetOverrideApprovedEvent,
    message: &str,
) -> BudgetResumedSession {
    let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
    resume_with(
        state,
        session_id,
        SessionEvent::BudgetOverrideApproved(approved.clone()),
        SessionDeliverer::Human,
        now_ms,
        message,
    )
    .await
    .0
}

/// Clear the budget hold of `session_id` and wake it: the resume an
/// approval does ([`resume`]) and the release when no cap blocks does
/// (`crate::budget_release`).
///
/// The hold is left in one conditional write (`paused_by_budget` to
/// `running`, or `paused` when the session has no live process), under the
/// session's [`crate::budget_pause::process_retirement_lock`]. So of an
/// approval and a release of the same pause, or of two passes, exactly one
/// moves the session and records `released` (the event that releases the
/// Smart Inbox item: `BudgetOverrideApproved` or `BudgetConstraintExpired`)
/// and its `SessionResumed` (by `deliverer`); the other finds it no longer
/// paused and records nothing. `resumed_at_ms` stamps the `SessionResumed`.
/// Returns the session's report and whether this call moved it.
pub(crate) async fn resume_with(
    state: &AppState,
    session_id: &str,
    released: SessionEvent,
    deliverer: SessionDeliverer,
    resumed_at_ms: u64,
    message: &str,
) -> (BudgetResumedSession, bool) {
    // Held until the session has left `paused_by_budget`: the paused-process
    // retirement takes the same lock, so it cannot end the process this
    // resume reads as live (`crate::budget_pause::process_retirement_lock`).
    let serialized = crate::budget_pause::process_retirement_lock(session_id).await;
    let ownership = match &state.task_controller {
        Some(controller) => Some(controller.agent_process_ownership(session_id).await),
        None => None,
    };
    // A session whose agent process is gone (a daemon restart while it was
    // paused) is resumed through the dormant continuation, as a parked
    // rate-limit wait is: it goes `paused` and the delivery launches it.
    let status = if ownership == Some(AgentProcessOwnership::NotRunning) {
        SessionStatus::Paused
    } else {
        SessionStatus::Running
    };
    let report =
        |status: SessionStatus, woken: bool, detail: Option<String>| BudgetResumedSession {
            session_id: session_id.to_string(),
            status,
            woken,
            detail,
        };
    match state
        .session_store
        .transition_session_status(session_id, &[SessionStatus::PausedByBudget], status.clone())
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            let now = state
                .session_store
                .get_session(session_id)
                .await
                .ok()
                .flatten()
                .map_or(SessionStatus::PausedByBudget, |now| now.session.status);
            return (
                report(
                    now,
                    false,
                    Some("it was no longer paused by budget".to_string()),
                ),
                false,
            );
        }
        Err(error) => {
            tracing::warn!(session_id, error = %format!("{error:#}"), "a budget-paused session could not be resumed");
            return (
                report(
                    SessionStatus::PausedByBudget,
                    false,
                    Some(format!("its status could not be changed: {error}")),
                ),
                false,
            );
        }
    }
    // The session is out of `paused_by_budget`: no retirement touches it now.
    drop(serialized);
    let mut events = vec![released];
    if status == SessionStatus::Running {
        events.push(SessionEvent::session_resumed(deliverer, resumed_at_ms));
    }
    for event in events {
        if let Err(error) = state.session_store.add_session_event(session_id, event).await {
            tracing::warn!(session_id, error = %format!("{error:#}"), "a budget release event could not be recorded");
        }
    }
    let (woken, detail) = wake(state, session_id, status.clone(), ownership, message).await;
    (report(status, woken, detail), true)
}

/// Hand the waiting agent of `session_id` its continuation: into its live
/// process (the same route a follow-up prompt takes), or, when it has none,
/// through the dormant continuation that launches one. A server that runs no
/// agent processes (no task controller) has nothing to wake: the session is
/// `running` and its executor's next turn is admitted.
async fn wake(
    state: &AppState,
    session_id: &str,
    status: SessionStatus,
    ownership: Option<AgentProcessOwnership>,
    message: &str,
) -> (bool, Option<String>) {
    if ownership.is_none() {
        return (
            false,
            Some("this server runs no agent processes; the session's next turn is admitted".into()),
        );
    }
    match crate::session_delivery::deliver_to_session(
        state.session_store.clone(),
        state.task_controller.clone(),
        None,
        session_id,
        status,
        message,
        SessionDeliverer::System,
    )
    .await
    {
        Ok(_) => (true, None),
        Err(error) => {
            tracing::warn!(session_id, %error, "the continuation of a budget-resumed session could not be delivered");
            (
                false,
                Some(format!(
                    "its continuation could not be delivered ({error}); `ah session prompt` or \
                     `ah session resume` continues it"
                )),
            )
        }
    }
}

/// Retract the open page of the pause `key`: the approval answered it.
pub(crate) async fn retract_pages(state: &AppState, org_id: &str, key: &str) {
    let Some(store) = state.notification_routes.as_ref() else {
        return;
    };
    match store.find_live_by_correlation(org_id, key).await {
        Ok(Some(page)) => {
            if let Err(error) = store.retract_if_open(org_id, page.id).await {
                tracing::warn!(%error, "the page of an approved budget pause could not be retracted");
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "the page of an approved budget pause could not be read")
        }
    }
}

#[cfg(test)]
mod tests {
    //! The pure halves: the ledger window of a pause, the top-up arithmetic
    //! and the next approver. No mocks; the organization context is parsed
    //! from the configuration shape the server resolves.
    use super::*;
    use ah_rest_api_contract::BudgetTopUpUnit;

    fn pause(scope: &str, window: &str, unit: &str, limit: u64, spent: u64) -> BudgetPauseState {
        BudgetPauseState {
            tripped_at_ms: 1_800_014_400_000,
            scope: scope.to_string(),
            window: window.to_string(),
            unit: unit.to_string(),
            limit_value: limit,
            spent_value: spent,
            suggested_top_up: BudgetPauseState::suggested_top_up_for(limit, spent),
        }
    }

    fn target() -> DispatchTarget {
        DispatchTarget {
            org_id: "org-1".to_string(),
            team_id: Some("team-uuid".to_string()),
            department: Some("platform".to_string()),
            campaign: Some("task-1".to_string()),
            workspace_uid: None,
            manager_own_user: None,
        }
    }

    #[test]
    fn a_pause_names_the_ledger_window_that_tripped() {
        let campaign = window_key(
            &pause("campaign", "per_campaign", "usd", 1, 2),
            &target(),
            "s",
        )
        .expect("a campaign window");
        assert_eq!(campaign.scope_kind, SpendScopeKind::Campaign);
        assert_eq!(campaign.scope_id, "task-1");
        assert_eq!(campaign.window_id, "task-1");
        assert_eq!(campaign.window_start_ms, 0);

        let role = window_key(
            &pause("role:reviewer", "daily", "usd", 1, 2),
            &target(),
            "s",
        )
        .expect("a role window");
        assert_eq!(
            (role.scope_kind, role.scope_id.as_str()),
            (SpendScopeKind::Role, "reviewer")
        );
        assert_eq!(role.window_id, "");
        assert_eq!(
            role.window_start_ms,
            SpendWindowKind::Daily.window_start_ms(1_800_014_400_000)
        );

        let branch = window_key(
            &pause("branch", "per_branch", "tokens", 1, 2),
            &target(),
            "s",
        )
        .expect("a branch window");
        assert_eq!(
            (branch.scope_id.as_str(), branch.window_id.as_str()),
            ("s", "s")
        );
        let department = window_key(
            &pause("department:platform", "monthly", "usd", 1, 2),
            &target(),
            "s",
        )
        .expect("a department window");
        assert_eq!(department.scope_kind, SpendScopeKind::Department);
        let org = window_key(&pause("org", "weekly", "usd", 1, 2), &target(), "s").expect("org");
        assert_eq!(org.scope_id, "org-1");
        assert!(window_key(&pause("planet", "daily", "usd", 1, 2), &target(), "s").is_none());
    }

    fn request(unit: BudgetTopUpUnit, mode: BudgetTopUpMode, amount: u64) -> ApproveBudgetRequest {
        ApproveBudgetRequest {
            unit,
            mode,
            amount,
            reason: None,
            top_ups: Vec::new(),
        }
    }

    #[test]
    fn a_top_up_must_raise_the_ceiling_in_its_unit() {
        let usd = pause("campaign", "per_campaign", "usd", 10_000_000, 10_040_000);
        let add = request(BudgetTopUpUnit::Usd, BudgetTopUpMode::Add, 50_000_000);
        assert_eq!(top_up_unit(&add, &usd).ok(), Some(SpendApprovalUnit::Usd));
        assert_eq!(top_up_delta(&add, &usd, 10_000_000).ok(), Some(50_000_000));
        // $150 absolute over a $10 ceiling is +$140; over the $12 in force
        // now (a policy edit or an earlier top-up) it is +$138.
        let set = request(BudgetTopUpUnit::Usd, BudgetTopUpMode::Set, 150_000_000);
        assert_eq!(top_up_delta(&set, &usd, 10_000_000).ok(), Some(140_000_000));
        assert_eq!(top_up_delta(&set, &usd, 12_000_000).ok(), Some(138_000_000));
        // Not above what was spent, or not above the ceiling in force.
        let below_spent = request(BudgetTopUpUnit::Usd, BudgetTopUpMode::Set, 10_040_000);
        assert!(top_up_delta(&below_spent, &usd, 10_000_000).is_err());
        let below_ceiling = request(BudgetTopUpUnit::Usd, BudgetTopUpMode::Set, 11_000_000);
        assert!(top_up_delta(&below_ceiling, &usd, 12_000_000).is_err());
        let tokens = request(BudgetTopUpUnit::Tokens, BudgetTopUpMode::Add, 1_000);
        assert!(top_up_unit(&tokens, &usd).is_err(), "another unit");
        let window = pause(
            "campaign",
            "per_campaign",
            "subscription_window_percent",
            1,
            2,
        );
        assert!(
            top_up_unit(&add, &window).is_err(),
            "a window cap takes no top-up"
        );
    }

    fn org() -> OrgContext {
        let config: ah_config_types::org::OrgConfig = serde_json::from_value(serde_json::json!({
            "roles": [
                { "id": "founder", "grants": ["*"] },
                { "id": "product-owner", "grants": ["spend.approve"] },
                { "id": "team-lead", "grants": ["spend.approve"] }
            ],
            "people": [
                { "id": "lee", "roles": ["team-lead"] },
                { "id": "maria", "roles": ["product-owner"] },
                { "id": "zahary", "roles": ["founder"] }
            ],
            "escalation": { "spend.approve": ["team-lead", "product-owner", "founder"] },
            "spend": { "team-lead": { "monthly-usd": 30 } }
        }))
        .expect("org config");
        OrgContext::from_config(Some(&config)).expect("org context")
    }

    #[test]
    fn only_the_operator_approves_without_an_org() {
        use crate::config::DeploymentMode::{MultiTenant, SingleUser};
        let caller = |authenticated: bool, local_owner: bool, hosted_org_admin: bool| Caller {
            account: authenticated.then(|| "acct".to_string()),
            authenticated,
            local_owner,
            hosted_org_admin,
        };
        let default = ah_local_db::DEFAULT_TENANT_ID;
        // The single-user daemon: an API key or a signed token, or the local
        // owner's credential on the default tenant.
        assert!(solo_operator(
            SingleUser,
            &caller(true, false, false),
            default
        ));
        assert!(solo_operator(
            SingleUser,
            &caller(false, true, false),
            default
        ));
        assert!(!solo_operator(
            SingleUser,
            &caller(false, true, false),
            "org-2"
        ));
        // An agent: unauthenticated (an SDK token or `X-User-Id` count for
        // nothing) and without the credential.
        assert!(!solo_operator(
            SingleUser,
            &caller(false, false, false),
            default
        ));
        // A hosted server: an owner or operator only, never a plain member,
        // and never a local owner.
        assert!(solo_operator(
            MultiTenant,
            &caller(true, false, true),
            "org-2"
        ));
        assert!(!solo_operator(
            MultiTenant,
            &caller(true, false, false),
            "org-2"
        ));
        assert!(!solo_operator(
            MultiTenant,
            &caller(false, true, false),
            default
        ));
        assert!(!solo_operator(
            MultiTenant,
            &caller(false, false, true),
            "org-2"
        ));
    }

    /// Round D's `ancestors_are_the_broader_levels_and_are_topped_up_once_each`,
    /// updated for round D2. Round D refused a top-up of a level not above
    /// the tripped one before the transaction (`spend_top_up_not_required`
    /// for `campaign=` on a tripped campaign); the operator's answer of
    /// 2026-11-18 makes any level with a re-tripping ceiling take one, so
    /// that refusal moved to the transaction, which knows the ceilings (the
    /// REST tests cover it). `level_rank` went with it; the level order it
    /// pinned is kept below as the order of `BudgetAncestorLevel::ALL`. The
    /// checks of the request on its own are unchanged.
    #[test]
    fn every_level_is_named_and_topped_up_once_each() {
        use ah_rest_api_contract::{BudgetAncestorLevel, BudgetAncestorTopUp};
        // The hierarchy order of round D, broadest first: org, department,
        // role, campaign, branch. Round D2 no longer uses it to decide which
        // ceilings are checked, but it is still the order the levels are
        // listed in (`ALL`, narrowest first, and the derived `Ord`), and the
        // spec's "ancestor" and "narrower level" still mean it.
        assert_eq!(
            BudgetAncestorLevel::ALL.map(level_kind),
            [
                SpendScopeKind::Branch,
                SpendScopeKind::Campaign,
                SpendScopeKind::Role,
                SpendScopeKind::Department,
                SpendScopeKind::Org,
            ],
            "narrowest first"
        );
        for pair in BudgetAncestorLevel::ALL.windows(2) {
            assert!(pair[0] < pair[1], "{pair:?}");
        }
        for level in BudgetAncestorLevel::ALL {
            assert_eq!(kind_level(level_kind(level)), Some(level));
            assert_eq!(
                ah_spend_gate::scope_name(level_kind(level), "id").split(':').next(),
                Some(level.as_str()),
                "a level is spelled as its scope is"
            );
        }
        let with = |flags: &[&str]| {
            let mut request = request(BudgetTopUpUnit::Usd, BudgetTopUpMode::Add, 1);
            request.top_ups = BudgetAncestorTopUp::from_flags(flags).expect("flags parse");
            request
        };
        let code = |error: ServerError| match error {
            ServerError::SpendApproval { body, .. } => body.error,
            other => panic!("not a spend refusal: {other:?}"),
        };
        // Every level, the branch included, and an absolute USD ceiling.
        let top_ups = explicit_top_ups(&with(&[
            "branch=+$1",
            "campaign=$12",
            "role=+$1",
            "department=+$1",
            "org=+2M-tokens",
        ]))
        .expect("five levels");
        assert_eq!(top_ups.len(), 5);
        assert_eq!(top_ups[1].mode, BudgetTopUpMode::Set);
        assert_eq!(top_ups[4].unit, BudgetTopUpUnit::Tokens);
        // A duplicate, a zero amount, an amount beyond the ledger's integer
        // or an absolute token ceiling sent in the body is refused.
        let mut duplicate = with(&["org=+$1"]);
        duplicate.top_ups.push(duplicate.top_ups[0]);
        assert_eq!(
            code(explicit_top_ups(&duplicate).expect_err("duplicate")),
            SPEND_TOP_UP_INVALID
        );
        let mut zero = with(&["org=+$1"]);
        zero.top_ups[0].amount = 0;
        assert_eq!(
            code(explicit_top_ups(&zero).expect_err("zero")),
            SPEND_TOP_UP_INVALID
        );
        let mut huge = with(&["org=+$1"]);
        huge.top_ups[0].amount = u64::MAX;
        assert_eq!(
            code(explicit_top_ups(&huge).expect_err("huge")),
            SPEND_TOP_UP_INVALID
        );
        let mut tokens = with(&["org=+2M-tokens"]);
        tokens.top_ups[0].mode = BudgetTopUpMode::Set;
        assert_eq!(
            code(explicit_top_ups(&tokens).expect_err("absolute tokens")),
            SPEND_TOP_UP_INVALID
        );
    }

    /// Round G1's absolute `--top-up` (M5-1 (b)): the ledger transaction
    /// decides per window (`ah_local_db::BudgetTopUpAmount::Set`; the
    /// `sdk_budget` and `ah-spend-gate` tests cover it), and its refusal names
    /// the level, the window and the reason. (This replaces round D2's test of
    /// the pre-transaction `absolute_top_up`, which refused a level with
    /// several windows that would trip again and is gone.)
    #[test]
    fn an_absolute_top_up_refusal_names_the_window_and_why() {
        let key = SpendRollupKey {
            scope_kind: SpendScopeKind::Org,
            scope_id: "org-1".to_string(),
            window_kind: SpendWindowKind::Weekly,
            window_id: String::new(),
            window_start_ms: 0,
        };
        for (new_ceiling, fault, says) in [
            (
                11_000_000,
                AbsoluteTopUpFault::NotAboveCeiling,
                vec![
                    "$11.00 is not above the $12.00 ceiling in force of the org weekly ceiling",
                    "never lowers a ceiling",
                ],
            ),
            (
                10_040_000,
                AbsoluteTopUpFault::NotAboveSpend,
                vec!["not above the $10.04 its window already spent (the org weekly ceiling)"],
            ),
            (
                12_500_000,
                AbsoluteTopUpFault::StillTrips,
                vec!["$10.04 spent leaves a ceiling of $12.50 at or above its 80% hard threshold"],
            ),
        ] {
            let error = absolute_top_up_refusal(
                SpendScopeKind::Org,
                &key,
                SpendApprovalUnit::Usd,
                new_ceiling,
                12_000_000,
                10_040_000,
                80,
                fault,
            );
            let ServerError::SpendApproval { status, body } = error else {
                panic!("not a spend refusal");
            };
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body.error, SPEND_TOP_UP_INVALID);
            for says in says.iter().chain(&["--top-up org=$", "nothing was written"]) {
                assert!(body.detail.contains(says), "{says:?} in {}", body.detail);
            }
        }
    }

    /// The round D review's residual: the tripped ceiling's own amount beyond
    /// the ledger's signed 64-bit integer is an invalid delta (422), as a
    /// `topUps` amount is, not a failure of the ledger's insert (500).
    /// The refusal of a message or a plain resume while a cap blocks the
    /// session names that cap, its ceiling and spend, and how to approve
    /// (`specs/Spend-Circuit-Breakers.md` § "Release when no cap blocks").
    #[test]
    fn a_paused_by_budget_refusal_names_the_cap_that_blocks() {
        let cap = pause("campaign", "per_campaign", "usd", 20_000_000, 30_000_000);
        let detail = |error: ServerError| {
            let ServerError::SpendApproval { status, body } = error else {
                panic!("a spend refusal: {error:?}");
            };
            assert_eq!(
                (status, body.error.as_str()),
                (StatusCode::CONFLICT, SESSION_PAUSED_BY_BUDGET)
            );
            body.detail
        };
        let named = detail(paused_by_budget_refusal("s-1", Some(&cap)));
        assert!(
            named.contains("its campaign per_campaign ceiling of $20.00 is spent ($30.00 spent)"),
            "{named}"
        );
        assert!(
            named.contains("ah session resume s-1 --approve-budget <delta>` (for example +$15.00)"),
            "the suggested top-up is the cap's: {named}"
        );
        let unnamed = detail(paused_by_budget_refusal("s-1", None));
        assert!(
            unnamed.contains("a hard spend ceiling tripped"),
            "{unnamed}"
        );
        assert!(unnamed.contains("--approve-budget"), "{unnamed}");
    }

    #[test]
    fn a_tripped_amount_beyond_the_ledger_integer_is_invalid() {
        let usd = pause("campaign", "per_campaign", "usd", 10_000_000, 10_040_000);
        let largest = u64::try_from(i64::MAX).expect("fits");
        for mode in [BudgetTopUpMode::Add, BudgetTopUpMode::Set] {
            let error = top_up_delta(
                &request(BudgetTopUpUnit::Usd, mode, largest + 1),
                &usd,
                10_000_000,
            )
            .expect_err("too large");
            let ServerError::SpendApproval { status, body } = error else {
                panic!("a spend refusal: {error:?}");
            };
            assert_eq!(
                (status, body.error.as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, SPEND_TOP_UP_INVALID)
            );
        }
        assert_eq!(
            top_up_delta(
                &request(BudgetTopUpUnit::Usd, BudgetTopUpMode::Add, largest),
                &usd,
                10_000_000
            )
            .ok(),
            Some(largest),
            "the largest amount the ledger stores is accepted"
        );
    }

    #[test]
    fn a_minimum_reads_as_a_top_up_that_still_clears_it() {
        assert_eq!(top_up_text(SpendApprovalUnit::Usd, 12_000_000), "+$12.00");
        // Rounded up to the cent: +$2.04 would leave $2.040001 uncleared.
        assert_eq!(top_up_text(SpendApprovalUnit::Usd, 2_040_001), "+$2.05");
        assert_eq!(top_up_text(SpendApprovalUnit::Usd, 1), "+$0.01");
        assert_eq!(top_up_text(SpendApprovalUnit::Tokens, 40_001), "+40001t");
        let gaps = [
            BudgetAncestorGap {
                level: SpendScopeKind::Campaign,
                unit: SpendApprovalUnit::Usd,
                minimum: Some(2_040_001),
            },
            BudgetAncestorGap {
                level: SpendScopeKind::Org,
                unit: SpendApprovalUnit::Tokens,
                minimum: Some(40_001),
            },
        ];
        let paused = pause("branch", "per_branch", "usd", 10_000_000, 10_040_000);
        // Round G1 (M5-2 (a)): a resumed sibling's own ceiling is named with
        // the sibling and its own gap; a ceiling of the session is not.
        let sibling_branch = SpendRollupKey {
            scope_kind: SpendScopeKind::Branch,
            scope_id: "s-2".to_string(),
            window_kind: SpendWindowKind::PerBranch,
            window_id: "s-2".to_string(),
            window_start_ms: 0,
        };
        let session_org = SpendRollupKey {
            scope_kind: SpendScopeKind::Org,
            scope_id: "org-1".to_string(),
            window_kind: SpendWindowKind::Monthly,
            window_id: String::new(),
            window_start_ms: 0,
        };
        let ceilings = [
            BudgetCeilingGap {
                level: SpendScopeKind::Branch,
                key: sibling_branch.clone(),
                unit: SpendApprovalUnit::Usd,
                minimum: Some(40_001),
            },
            BudgetCeilingGap {
                level: SpendScopeKind::Org,
                key: session_org,
                unit: SpendApprovalUnit::Tokens,
                minimum: Some(40_001),
            },
        ];
        let siblings = SiblingCeilings {
            owners: vec![(sibling_branch, SpendApprovalUnit::Usd, "s-2".to_string())],
        };
        let ServerError::SpendApproval { status, body } = ancestor_gaps_refusal(
            &paused,
            SpendApprovalUnit::Usd,
            5_000_000,
            &gaps,
            &ceilings,
            &siblings,
        ) else {
            panic!("a spend refusal");
        };
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body.error, SPEND_ANCESTOR_TOP_UP_REQUIRED);
        assert!(
            body.detail.contains("campaign needs at least +$2.05")
                && body.detail.contains("org needs at least +40001t")
                && body.detail.contains("--top-up campaign=+$2.05 --top-up org=+40001t")
                && body
                    .detail
                    .contains("session s-2's own branch per_branch ceiling needs at least +$0.05")
                && !body.detail.contains("session org-1"),
            "{}",
            body.detail
        );
        assert_eq!(body.top_up_gaps.len(), 2);
        assert_eq!(body.top_up_gaps[0].minimum, 2_040_001);
        // A 0% hard threshold has no minimum: no top-up clears it.
        let stuck = [BudgetAncestorGap {
            minimum: None,
            ..gaps[0]
        }];
        let ServerError::SpendApproval { status, body } = ancestor_gaps_refusal(
            &paused,
            SpendApprovalUnit::Usd,
            1,
            &stuck,
            &[],
            &SiblingCeilings::default(),
        ) else {
            panic!("a spend refusal");
        };
        assert_eq!(
            (status, body.error.as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, SPEND_TOP_UP_INVALID)
        );
    }

    #[test]
    fn the_next_approver_is_the_next_role_of_the_chain() {
        let org = org();
        let after_lee = next_approver(&org, Some("lee")).expect("a next role");
        assert_eq!(after_lee.role, "product-owner");
        assert_eq!(after_lee.people, vec!["maria".to_string()]);
        assert_eq!(
            next_approver(&org, Some("maria")).map(|next| next.role),
            Some("founder".to_string())
        );
        assert_eq!(next_approver(&org, Some("zahary")), None);
        // Someone outside the chain is pointed at its first role.
        assert_eq!(
            next_approver(&org, Some("nobody")).map(|next| next.role),
            Some("team-lead".to_string())
        );
    }
}
