// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The approval of a tripped workspace circuit breaker's window
//! (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker",
//! item 11; milestone M7 part 2).
//!
//! The operator decided on 2026-11-24 (M6 operator question 2, answer (a))
//! that the trip's escalation item carries an approval of the breaker's
//! window, and that a `spend.approve` holder raises it through M5's override
//! store. A trip pauses no session, so M5's session and task routes do not
//! apply; this module is the route for a breaker window,
//! `POST /api/v1/workspaces/{id}/breaker/approve` ([`approve_workspace_breaker`]),
//! and it reuses every M5 rule that applies:
//!
//! 1. **Which ceiling.** The breaker is measured first, as a dispatch measures
//!    it (`crate::workspace_breaker::measure`): that records any transition
//!    and leaves the window's recorded state current. The named window
//!    (`daily` or `monthly`, the current epoch) must have a ceiling and be
//!    `tripped` (`409 breaker_not_tripped` otherwise).
//! 2. **The top-up** is M5's tripped-ceiling top-up in USD: an addition, or a
//!    new ceiling above the window's spend and above its ceiling in force,
//!    recorded as the difference (`422 spend_top_up_invalid` otherwise). The
//!    raised window must clear: its spend below the new ceiling in force,
//!    which is M5's hard-threshold rule at 100%, the breaker's own trip rule.
//! 3. **The other window.** The breaker's other window, when it has a ceiling
//!    and would still be tripped, is the approval's one "other ceiling": it
//!    keeps the breaker tripped, so the approval is refused
//!    (`409 spend_ancestor_top_up_required`, level `org`) unless the request
//!    tops it up explicitly (`topUps`, `--top-up org=<delta>`), as M5 rounds
//!    D, D2 and G1 (M5-1 (b)) say. The hierarchical `[spend]` caps are not
//!    among them: they are a ceiling of their own (item 5).
//! 4. **Who approves** is M5's authority check
//!    ([`crate::budget_approval::authorize_in`]) against the workspace's own
//!    organization context, the one whose chain the trip pages
//!    (`crate::workspace_breaker::WorkspaceGovernance::org`).
//! 5. **The transaction** is M5's ([`ah_local_db::SpendLedgerStore::approve_budget`]):
//!    one `spend_budget_overrides` row per raised window, keyed by the
//!    organization's window (which is what raises the breaker, item 4), the
//!    concurrent-approval check, the envelope charged the approval's largest
//!    row, and nothing written on any refusal. The concurrent-approval
//!    baseline is read before the breaker is measured ([`approval_baseline`]),
//!    so a top-up committed by another approval at any point after that read,
//!    even before this approval's measurement saw it, is refused as
//!    `spend_pause_already_approved` rather than raising the window twice.
//! 6. **Re-arming.** After the commit the breaker is measured again: the
//!    raised window records `armed` (item 7), so dispatch admits work, the
//!    trip escalator stops (it escalates `tripped` rows only), and a later
//!    trip of the epoch is a new transition with a new page. The open pages
//!    of each raised window's trip are retracted, as M5's approval retracts
//!    the pause's page.
//! 7. **Sessions paused on the same window.** A session paused by budget on
//!    the `[spend]` cap of the same organization window instance stands on a
//!    ceiling this approval raised; its own approval would now be refused as
//!    already approved. It is resumed, as M5 round D item 6 resumes the
//!    sessions paused on a raised ceiling, and its other ceilings are not
//!    checked (today's behaviour, M5 round G1 item 3).

use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
use ah_local_db::{
    BudgetAncestorCeiling, BudgetApproval, BudgetApprovalOutcome, BudgetCeilingBase,
    SpendApprovalUnit, SpendLedgerStore, SpendRollupKey, TenantContext, WorkspaceBreakerReading,
    WorkspaceBreakerState, WorkspaceCatalog,
};
use ah_org_context::BreakerWindow;
use ah_rest_api_contract::budget_approval::{
    BREAKER_NOT_TRIPPED, SPEND_ANCESTOR_TOP_UP_REQUIRED, SPEND_ENVELOPE_EXCEEDED,
    SPEND_PAUSE_ALREADY_APPROVED, SPEND_TOP_UP_NOT_REQUIRED,
};
use ah_rest_api_contract::{
    ApproveWorkspaceBreakerRequest, ApproveWorkspaceBreakerResponse, BudgetRaisedAncestor,
    BudgetResumedSession, BudgetTopUpMode, BudgetTopUpUnit, FilterQuery,
    SessionBudgetOverrideApprovedEvent, SessionStatus, SpendApprovalErrorBody, SpendTopUpGap,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};

use crate::budget_approval::{
    Approver, MAX_REASON_CHARS, absolute_top_up_refusal, display, explicit_top_ups, invalid,
    kind_level, ledger_top_ups, ledger_unit, naming, refusal, top_up_text, wire_unit,
};
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::state::AppState;
use crate::workspace_breaker::{WindowLedger, WorkspaceBreaker, microdollars_of};

/// The breaker's trip rule as M5's hard threshold: a window is tripped when
/// its spend reaches its ceiling in force (`spent >= ceiling`), so it clears
/// when `spent * 100 < ceiling * 100`.
const BREAKER_HARD_LIMIT_PERCENT: u8 = 100;

/// The breaker window a request names, with its ledger window.
fn named_window(window: &str) -> ServerResult<(BreakerWindow, SpendWindowKind)> {
    match window {
        "daily" => Ok((BreakerWindow::Daily, SpendWindowKind::Daily)),
        "monthly" => Ok((BreakerWindow::Monthly, SpendWindowKind::Monthly)),
        other => Err(ServerError::BadRequest(format!(
            "a workspace circuit breaker has a daily and a monthly window, not {other:?}"
        ))),
    }
}

/// The breaker's other window.
fn other_window(window: BreakerWindow) -> (BreakerWindow, SpendWindowKind) {
    match window {
        BreakerWindow::Daily => (BreakerWindow::Monthly, SpendWindowKind::Monthly),
        BreakerWindow::Monthly => (BreakerWindow::Daily, SpendWindowKind::Daily),
    }
}

/// The configured ceiling of `window` (no top-ups), microdollars.
fn configured_ceiling(
    policy: &ah_org_context::CircuitBreakerPolicy,
    window: BreakerWindow,
) -> Option<u64> {
    match window {
        BreakerWindow::Daily => policy.daily_ceiling_usd,
        BreakerWindow::Monthly => policy.monthly_ceiling_usd,
    }
    .map(microdollars_of)
}

/// The ledger reading of `window` in `breaker`.
fn window_ledger(breaker: &WorkspaceBreaker, window: BreakerWindow) -> WindowLedger {
    match window {
        BreakerWindow::Daily => breaker.daily,
        BreakerWindow::Monthly => breaker.monthly,
    }
}

/// The organization's rollup row of a breaker window: the key its spend is
/// read from and its top-ups are recorded under (spec item 4).
fn org_window_key(org_id: &str, kind: SpendWindowKind, window_start_ms: i64) -> SpendRollupKey {
    SpendRollupKey {
        scope_kind: SpendScopeKind::Org,
        scope_id: org_id.to_string(),
        window_kind: kind,
        window_id: String::new(),
        window_start_ms,
    }
}

/// Step 2 of the module docs: the difference the request adds to the
/// window's ceiling in force, `in_force`, while it has spent `spent`. An
/// addition is its amount; a new ceiling must be above the spend and above
/// the ceiling in force, and is recorded as the difference (M5-1 (b): never
/// a lowering, never a ceiling the spend still reaches).
fn top_up_delta(
    mode: BudgetTopUpMode,
    amount: u64,
    window: &str,
    spent: u64,
    in_force: u64,
) -> ServerResult<u64> {
    if i64::try_from(amount).is_err() {
        return Err(invalid(format!(
            "the top-up of the breaker's {window} window is too large: an amount is at most {}",
            i64::MAX
        )));
    }
    let delta = match mode {
        BudgetTopUpMode::Add => amount,
        BudgetTopUpMode::Set => {
            if amount <= spent {
                return Err(invalid(format!(
                    "a new {window} ceiling of {} is not above the {} the organization's {window} \
                     window already spent; nothing was written",
                    display("usd", amount),
                    display("usd", spent)
                )));
            }
            if amount <= in_force {
                return Err(invalid(format!(
                    "a new {window} ceiling of {} is not above the ceiling in force of {}, and an \
                     absolute top-up never lowers a ceiling or leaves it as it is; nothing was \
                     written",
                    display("usd", amount),
                    display("usd", in_force)
                )));
            }
            amount - in_force
        }
    };
    if delta == 0 {
        return Err(invalid(format!(
            "the top-up must raise the breaker's {window} ceiling of {}",
            display("usd", in_force)
        )));
    }
    Ok(delta)
}

/// `POST /api/v1/workspaces/{id}/breaker/approve` (module docs).
pub async fn approve_workspace_breaker(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Extension(claims): Extension<RequestPrincipal>,
    headers: HeaderMap,
    Path(workspace_uid): Path<String>,
    Json(request): Json<ApproveWorkspaceBreakerRequest>,
) -> ServerResult<Json<ApproveWorkspaceBreakerResponse>> {
    crate::handlers::workspaces::validate_uid(&workspace_uid)?;
    let caller = crate::budget_approval::caller(&state, &principal, &claims, &headers).await;
    Box::pin(approve(
        &state,
        tenant_ctx.org_id().as_str(),
        &workspace_uid,
        &caller,
        request,
    ))
    .await
    .map(Json)
}

/// The approval of `request` for workspace `workspace_uid` of `org_id` by
/// `caller` (module docs, steps 1 to 7).
async fn approve(
    state: &AppState,
    org_id: &str,
    workspace_uid: &str,
    caller: &crate::budget_approval::Caller,
    request: ApproveWorkspaceBreakerRequest,
) -> ServerResult<ApproveWorkspaceBreakerResponse> {
    let (window, kind) = named_window(&request.window)?;
    let window_name = kind.as_str();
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
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let known = WorkspaceCatalog::get(tx.as_mut(), org_id, workspace_uid).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    if known.is_none() {
        return Err(ServerError::NotFound(format!(
            "workspace {workspace_uid} not found"
        )));
    }

    // 1. Which ceiling: measured now, as a dispatch measures it.
    let governance = Box::pin(crate::workspace_breaker::workspace_policy(
        state,
        org_id,
        workspace_uid,
    ))
    .await?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    // The organization's window instance the approval raises: the key the
    // measurement below reads (`workspace_breaker::window_ledger`, the same
    // `now_ms`) and the override rows are written under.
    let key = org_window_key(org_id, kind, kind.window_start_ms(now_ms));
    // 5, read first: the concurrent-approval baseline, before the measurement
    // reads the window's top-ups (`approval_baseline`).
    let baseline_ms = Box::pin(approval_baseline(state, org_id, &key)).await?;
    let breaker =
        crate::workspace_breaker::measure_boxed(state, org_id, workspace_uid, now_ms).await?;
    let Some(cap) = configured_ceiling(&governance.policy, window) else {
        return Err(not_tripped(format!(
            "the circuit breaker of workspace {workspace_uid} has no {window_name} ceiling, so \
             there is nothing to raise"
        )));
    };
    if breaker.window_state(window) != WorkspaceBreakerState::Tripped {
        return Err(not_tripped(format!(
            "the {window_name} window of workspace {workspace_uid}'s circuit breaker is {}, not \
             tripped: its ceiling in force is above the organization's {window_name} spend, so \
             it admits work and there is nothing to approve",
            breaker.window_state(window).as_str()
        )));
    }

    // 2. The top-up, in USD.
    let budget = request.budget();
    if budget.unit != BudgetTopUpUnit::Usd {
        return Err(invalid(format!(
            "the breaker's {window_name} ceiling is in usd, not {}: approve a top-up in usd",
            budget.unit.as_str()
        )));
    }
    let requested = explicit_top_ups(&budget)?;
    let units: Vec<SpendApprovalUnit> = std::iter::once(SpendApprovalUnit::Usd)
        .chain(requested.iter().map(|top_up| ledger_unit(top_up.unit)))
        .collect();

    // 4. Who approves: the workspace's own organization context.
    let approver = crate::budget_approval::authorize_in(
        state,
        caller,
        org_id,
        governance.org.as_ref(),
        &units,
    )?;

    let ledger = window_ledger(&breaker, window);
    let in_force = cap.saturating_add(ledger.top_ups_microdollars);
    let delta = top_up_delta(
        budget.mode,
        budget.amount,
        window_name,
        ledger.spent_microdollars,
        in_force,
    )?;
    debug_assert_eq!(key.window_start_ms, ledger.window_start_ms);

    // 3. The other window, the approval's one other ceiling.
    let (other, other_kind) = other_window(window);
    let ancestors: Vec<BudgetAncestorCeiling> = configured_ceiling(&governance.policy, other)
        .map(|policy_cap| BudgetAncestorCeiling {
            level: SpendScopeKind::Org,
            key: org_window_key(
                org_id,
                other_kind,
                window_ledger(&breaker, other).window_start_ms,
            ),
            unit: SpendApprovalUnit::Usd,
            policy_cap,
            hard_limit_percent: BREAKER_HARD_LIMIT_PERCENT,
        })
        .into_iter()
        .collect();

    // 5. The transaction. A top-up of the window made after the baseline
    // read above means another approver raised it meanwhile
    // (`spend_pause_already_approved`).
    let outcome = SpendLedgerStore::new(state.db.pool())
        .approve_budget(&BudgetApproval {
            org_id: org_id.to_string(),
            team_id: governance.team_id.clone(),
            key: key.clone(),
            unit: SpendApprovalUnit::Usd,
            delta,
            ceiling: BudgetCeilingBase::Policy(cap),
            hard_limit_percent: BREAKER_HARD_LIMIT_PERCENT,
            tripped_at_ms: baseline_ms,
            ancestors,
            ancestor_top_ups: ledger_top_ups(&requested),
            approved_by_user_id: approver.user_id.clone(),
            approved_by_person_id: approver.person.clone(),
            envelope_microdollars: approver.envelope_microdollars,
            month_start_ms: SpendWindowKind::Monthly.window_start_ms(now_ms),
            reason: reason.clone(),
            created_at_ms: now_ms,
        })
        .await
        .map_err(|error| {
            ServerError::Internal(format!("recording the breaker approval: {error}"))
        })?;
    let (override_id, new_limit, spent, raised) = match outcome {
        BudgetApprovalOutcome::Approved {
            override_id,
            new_limit,
            spent,
            ancestors,
            ..
        } => (override_id, new_limit, spent, ancestors),
        other => {
            return Err(refused(other, &approver, workspace_uid, window_name, delta));
        }
    };

    // 6. Re-arming: the raised window records `armed`, which stops the trip
    // escalation; the trip's open pages are retracted.
    let state_after = match crate::workspace_breaker::measure_boxed(
        state,
        org_id,
        workspace_uid,
        chrono::Utc::now().timestamp_millis(),
    )
    .await
    {
        Ok(measured) => measured.window_state(window).as_str().to_string(),
        Err(error) => {
            tracing::warn!(
                org_id,
                workspace_uid,
                window = window_name,
                %error,
                "the breaker could not be measured after its approval; the next dispatch into \
                 the workspace measures and re-arms it"
            );
            "unmeasured".to_string()
        }
    };
    // The raised window's trip and, when the request topped it up, the other
    // window's: the approval answered both.
    let raised_windows: Vec<SpendWindowKind> = std::iter::once(kind)
        .chain(raised.iter().map(|ceiling| ceiling.key.window_kind))
        .collect();
    for trip_row in breaker
        .readings(org_id, now_ms)
        .iter()
        .filter(|reading| raised_windows.contains(&reading.window_kind))
    {
        retract_trip_pages(state, trip_row, governance.escalation.people.len()).await;
    }

    // 7. Sessions paused on a raised organization window.
    let mut raised_keys: Vec<(SpendRollupKey, u64, String)> =
        vec![(key.clone(), delta, override_id.clone())];
    raised_keys.extend(raised.iter().map(|ceiling| {
        (
            ceiling.key.clone(),
            ceiling.delta,
            ceiling.override_id.clone(),
        )
    }));
    let resumed = Box::pin(resume_paused_on(
        state,
        org_id,
        &raised_keys,
        &approver,
        reason.as_deref(),
        now_ms,
    ))
    .await;

    let ancestors: Vec<BudgetRaisedAncestor> = raised
        .iter()
        .filter_map(|ceiling| {
            Some(BudgetRaisedAncestor {
                override_id: ceiling.override_id.clone(),
                level: kind_level(ceiling.level)?,
                scope: ah_spend_gate::scope_name(ceiling.level, &ceiling.key.scope_id),
                window: ceiling.key.window_kind.as_str().to_string(),
                unit: wire_unit(ceiling.unit),
                delta: ceiling.delta,
                new_limit: ceiling.new_limit,
                spent: ceiling.spent,
            })
        })
        .collect();
    tracing::info!(
        target: "ah_audit",
        event = "workspace_breaker_approved",
        override_id = %override_id,
        workspace_uid,
        window = window_name,
        delta,
        new_limit,
        ancestors = ancestors.len(),
        approved_by = %approver.label,
        state = %state_after,
        resumed = resumed.len(),
        "a workspace circuit breaker's window was raised"
    );
    Ok(ApproveWorkspaceBreakerResponse {
        workspace_id: workspace_uid.to_string(),
        window: window_name.to_string(),
        override_id,
        delta,
        new_limit,
        spent,
        approved_by: approver.label,
        state: state_after,
        ancestors,
        resumed,
    })
}

/// `409 breaker_not_tripped`.
fn not_tripped(detail: String) -> ServerError {
    refusal(StatusCode::CONFLICT, BREAKER_NOT_TRIPPED, detail, None)
}

/// The time an approval of `key` must be the first top-up since
/// ([`BudgetApproval::tripped_at_ms`]): just after the latest top-up of the
/// window, or any time when the window has none. It is read before the
/// breaker is measured, so every top-up the measurement (and the ceiling in
/// force the request's top-up is weighed against) can include predates it,
/// and any other top-up is one the transaction refuses as concurrent. A
/// top-up that did not clear the window (the breaker stayed `tripped`)
/// therefore does not block the approval, and two racing approvals still
/// meet the `AlreadyApproved` check. A baseline taken after the
/// measurement, or the recorded trip's transition time, would let a top-up
/// committed between the two reads, or recorded with an earlier
/// `created_at_ms` than that transition, through unseen: the window would
/// be raised twice.
async fn approval_baseline(
    state: &AppState,
    org_id: &str,
    key: &SpendRollupKey,
) -> ServerResult<i64> {
    let latest = SpendLedgerStore::new(state.db.pool())
        .latest_override_at(org_id, key)
        .await
        .map_err(|error| ServerError::Internal(format!("reading the spend ledger: {error}")))?;
    Ok(latest.map_or(i64::MIN, |latest| latest.saturating_add(1)))
}

/// The refusal of an approval the transaction did not record.
fn refused(
    outcome: BudgetApprovalOutcome,
    approver: &Approver,
    workspace_uid: &str,
    window: &str,
    delta: u64,
) -> ServerError {
    match outcome {
        BudgetApprovalOutcome::EnvelopeExceeded {
            used_before,
            envelope,
            charge,
        } => refusal(
            StatusCode::FORBIDDEN,
            SPEND_ENVELOPE_EXCEEDED,
            format!(
                "{} approved {} of a {} monthly envelope this month, so an approval charging {} \
                 (its largest single top-up) exceeds it.{}",
                approver.label,
                display("usd", used_before),
                display("usd", envelope),
                display("usd", charge),
                naming(approver.next.as_ref())
            ),
            approver.next.clone(),
        ),
        BudgetApprovalOutcome::AlreadyApproved => refusal(
            StatusCode::CONFLICT,
            SPEND_PAUSE_ALREADY_APPROVED,
            format!(
                "the organization's {window} window was raised by another approval since the \
                 breaker of workspace {workspace_uid} tripped, or since this approval read it; \
                 nothing was written. Approve again if the breaker is still tripped"
            ),
            None,
        ),
        BudgetApprovalOutcome::StillTripped { spent, new_limit } => invalid(format!(
            "{} spent leaves a {window} ceiling of {} reached, so the breaker would stay \
             tripped: approve a larger top-up; nothing was written",
            display("usd", spent),
            display("usd", new_limit)
        )),
        BudgetApprovalOutcome::AncestorTopUpsRequired { gaps, .. } => {
            let mut wire = Vec::with_capacity(gaps.len());
            for gap in &gaps {
                let Some(minimum) = gap.minimum else {
                    return invalid(format!(
                        "the breaker's other window stands at its ceiling and no top-up clears \
                         it; nothing was written (the {} level)",
                        gap.level.as_str()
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
            ServerError::SpendApproval {
                status: StatusCode::CONFLICT,
                body: Box::new(SpendApprovalErrorBody {
                    error: SPEND_ANCESTOR_TOP_UP_REQUIRED.to_string(),
                    detail: format!(
                        "approving {} on the {window} window alone leaves the other window of \
                         workspace {workspace_uid}'s circuit breaker at its ceiling, so the \
                         breaker would stay tripped. Approve again with an explicit top-up of \
                         that window (`{}` with `ah workspace approve-breaker`, or `topUps` in \
                         the request); nothing was written",
                        top_up_text(SpendApprovalUnit::Usd, delta),
                        flags.join(" ")
                    ),
                    next_approver: None,
                    top_up_gaps: wire,
                }),
            }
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
        } => absolute_top_up_refusal(
            level,
            &key,
            unit,
            new_ceiling,
            in_force,
            spent,
            hard_limit_percent,
            fault,
        ),
        BudgetApprovalOutcome::TopUpNotRequired { level, unit, .. } => refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            SPEND_TOP_UP_NOT_REQUIRED,
            format!(
                "the circuit breaker of workspace {workspace_uid} has no other {} window at the \
                 {} level that would stay tripped, so that top-up raises nothing; nothing was \
                 written",
                unit.as_str(),
                crate::budget_approval::level_name(level)
            ),
            None,
        ),
        BudgetApprovalOutcome::Approved { .. } => {
            ServerError::Internal("an approved breaker approval was refused".to_string())
        }
    }
}

/// Retract the trip's pages still open (the first page and its escalation
/// pages share the trip's correlation id): the approval answered them, as
/// M5's approval retracts the pause's page. A page that expects no response
/// is completed once delivered, so only an undelivered one is still open.
async fn retract_trip_pages(state: &AppState, trip: &WorkspaceBreakerReading, people: usize) {
    let Some(store) = state.notification_routes.as_ref() else {
        return;
    };
    let correlation = crate::workspace_breaker_escalation::trip_correlation_id(trip);
    // At most one page per person of the chain, and the first page.
    for _ in 0..=people {
        match store.find_live_by_correlation(&trip.org_id, &correlation).await {
            Ok(Some(page)) => match store.retract_if_open(&trip.org_id, page.id).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(%error, "a page of an approved breaker trip could not be retracted");
                    return;
                }
            },
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "the pages of an approved breaker trip could not be read");
                return;
            }
        }
    }
}

/// Resume every session of `org_id` paused by budget on the `[spend]` USD
/// cap of one of the `raised` organization window instances (module docs,
/// step 7), each told which window was raised and by whom. Never fails the
/// approval, which is recorded: a session that cannot be read or resumed is
/// logged, or reported in the response.
async fn resume_paused_on(
    state: &AppState,
    org_id: &str,
    raised: &[(SpendRollupKey, u64, String)],
    approver: &Approver,
    reason: Option<&str>,
    now_ms: i64,
) -> Vec<BudgetResumedSession> {
    let candidates = match state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: Some(SessionStatus::PausedByBudget.to_string()),
                ..FilterQuery::default()
            },
            org_id,
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
        .await
    {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!(
                org_id,
                %error,
                "the sessions paused on a raised organization window could not be listed"
            );
            return Vec::new();
        }
    };
    let mut resumed = Vec::new();
    for session in candidates
        .iter()
        .filter(|session| session.status == SessionStatus::PausedByBudget)
    {
        let paused = match Box::pin(crate::budget_approval::paused_session(state, session)).await {
            Ok(Some(paused)) => paused,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(session_id = %session.id, %error, "a budget-paused session could not be read");
                continue;
            }
        };
        if paused.pause.unit != "usd" {
            continue;
        }
        let Some(window) =
            crate::budget_approval::window_key(&paused.pause, &paused.target, &paused.session.id)
        else {
            continue;
        };
        let Some((key, delta, override_id)) = raised.iter().find(|(key, _, _)| *key == window)
        else {
            continue;
        };
        // The ceiling it stands on, as the gates weigh it now: the policy's
        // cap plus every approved top-up, this one included.
        let new_limit = match Box::pin(crate::budget_approval::ceiling_now(
            state,
            &paused,
            key,
            SpendApprovalUnit::Usd,
        ))
        .await
        {
            Ok(Some((_, _, in_force))) => in_force,
            // No current cap of the window: the approval still resumes the
            // session below, and its event reports the trip's ceiling raised
            // by this top-up (a session no cap blocks is also released by
            // the next pass, `crate::budget_release`; of the two, one
            // resumes it).
            Ok(None) => paused.pause.limit_value.saturating_add(*delta),
            Err(error) => {
                tracing::warn!(session_id = %session.id, %error, "the raised ceiling of a budget-paused session could not be read");
                paused.pause.limit_value.saturating_add(*delta)
            }
        };
        let scope = ah_spend_gate::scope_name(SpendScopeKind::Org, "");
        let window_name = key.window_kind.as_str();
        let event = SessionBudgetOverrideApprovedEvent {
            override_id: override_id.clone().into_bytes(),
            scope: scope.clone().into_bytes(),
            window: window_name.to_string().into_bytes(),
            unit: b"usd".to_vec(),
            delta: *delta,
            new_limit,
            approved_by: approver.label.clone().into_bytes(),
            reason: reason.unwrap_or_default().to_string().into_bytes(),
            timestamp: u64::try_from(now_ms).unwrap_or_default(),
        };
        let message = crate::budget_approval::resume_message(
            &scope,
            window_name,
            "usd",
            new_limit,
            &approver.label,
            *delta,
        );
        resumed.push(
            Box::pin(crate::budget_approval::resume(
                state,
                &paused.session.id,
                &event,
                &message,
            ))
            .await,
        );
    }
    for (key, _, _) in raised {
        let pause_key = crate::budget_pause::ceiling_key(
            &ah_spend_gate::scope_name(SpendScopeKind::Org, ""),
            key.window_kind.as_str(),
            "",
            None,
        );
        crate::budget_approval::retract_pages(state, org_id, &pause_key).await;
    }
    resumed
}

#[cfg(test)]
mod tests {
    //! The pure halves: the window names and the top-up arithmetic. No mocks.
    use super::*;

    /// A named window maps to its ledger window, and anything else is a bad
    /// request.
    #[test]
    fn a_breaker_has_a_daily_and_a_monthly_window() {
        assert_eq!(
            named_window("daily").ok(),
            Some((BreakerWindow::Daily, SpendWindowKind::Daily))
        );
        assert_eq!(
            named_window("monthly").ok(),
            Some((BreakerWindow::Monthly, SpendWindowKind::Monthly))
        );
        assert!(matches!(
            named_window("weekly"),
            Err(ServerError::BadRequest(_))
        ));
        assert_eq!(other_window(BreakerWindow::Daily).0, BreakerWindow::Monthly);
        assert_eq!(other_window(BreakerWindow::Monthly).0, BreakerWindow::Daily);
    }

    fn refused_code(result: ServerResult<u64>) -> String {
        match result {
            Err(ServerError::SpendApproval { body, .. }) => body.error,
            other => panic!("expected a spend approval refusal, got {other:?}"),
        }
    }

    /// An addition is its amount; an absolute ceiling is recorded as its
    /// difference from the ceiling in force, and is refused when it would
    /// lower the ceiling, leave it as it is, or not clear the spend
    /// (M5-1 (b)); a zero addition and an amount beyond the ledger's integer
    /// are refused.
    #[test]
    fn the_top_up_is_an_addition_or_a_new_ceiling_that_raises_and_clears() {
        let (spent, in_force) = (2_600_000_000, 2_500_000_000);
        assert_eq!(
            top_up_delta(BudgetTopUpMode::Add, 50_000_000, "monthly", spent, in_force).ok(),
            Some(50_000_000)
        );
        assert_eq!(
            top_up_delta(
                BudgetTopUpMode::Set,
                3_000_000_000,
                "monthly",
                spent,
                in_force
            )
            .ok(),
            Some(500_000_000),
            "a new ceiling is recorded as its difference from the ceiling in force"
        );
        for (mode, amount, why) in [
            (BudgetTopUpMode::Set, 2_600_000_000, "not above the spend"),
            (BudgetTopUpMode::Set, 2_400_000_000, "a lowering"),
            (BudgetTopUpMode::Add, 0, "a zero addition"),
            (
                BudgetTopUpMode::Add,
                u64::MAX,
                "beyond the ledger's integer",
            ),
        ] {
            assert_eq!(
                refused_code(top_up_delta(mode, amount, "monthly", spent, in_force)),
                "spend_top_up_invalid",
                "{why}"
            );
        }
        // Spent below the ceiling in force (an armed window raised anyway,
        // a race): a new ceiling between the two still must raise it.
        assert_eq!(
            refused_code(top_up_delta(
                BudgetTopUpMode::Set,
                2_450_000_000,
                "monthly",
                2_400_000_000,
                in_force
            )),
            "spend_top_up_invalid",
            "a new ceiling above the spend but below the ceiling in force lowers it"
        );
    }
}
