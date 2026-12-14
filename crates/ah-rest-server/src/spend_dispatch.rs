// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hierarchical spend admission for work dispatch and the spend status of a
//! campaign (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", milestone M4).
//!
//! The task-level ceiling in [`crate::budget`] bounds one task's own spend.
//! This module adds the hierarchy: a `spawnSession`, an `ask`, a graph node or
//! a Manager turn is weighed against every cap that its organization,
//! department, role, campaign and new branch carry, over the calendar and
//! lifecycle windows of each. Committed spend comes from the ledger
//! (`ah_spend_gate`, written by the proxies). The reservations of sub-sessions
//! admitted and still running come from the sessions themselves, because only
//! the server knows which of them have not finished, and they are read across
//! the **whole organization**: a role's daily cap or the organization's
//! monthly cap is shared by every campaign, so another campaign's in-flight
//! work holds part of it ([`InFlight`]).
//!
//! **Limits are resolved from the layers, not guessed.** The org caps are the
//! effective `[spend]` policy of `GET /api/v1/spend/policies`. A department
//! cap is `[spend.departments.<team-slug>]` and a role cap is the `budget` of
//! its `[[org.roles]]` entry, each read from every layer that sets it and
//! tightened to the smallest value (`min`), so no lower layer can widen a
//! higher one. A layer that cannot be read fails the admission closed.
//!
//! **Admission is serialized per organization.** Two dispatches into
//! different campaigns of one organization race on the caps they share, so
//! every hierarchical admission takes the organization's admission lock
//! ([`crate::spend_admission::AdmissionLocks`]), after the task's when it
//! admits into a task, and the caller holds it until the session it admits
//! exists. On PostgreSQL the lock is the database's, so admissions made by
//! different server processes are serialized too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use ah_config_types::org::OrgRole;
use ah_config_types::spend::{SpendCeilings, SpendPolicyConfig, WindowCeiling};
use ah_domain_types::TokenUsage;
use ah_domain_types::spend::{SpendScopeKind, SpendUnit, SpendWindowKind};
use ah_llm_cost::{
    DispatchAdmission, DispatchRefusal, RoleReservation, ScopeSpend, SpendEnforcerPolicy,
    SpendLimit, SpendRefusal, UsageBreakdown,
};
use ah_local_db::{SpendTurnScopes, TaskId, TaskStore, TenantContext};
use ah_org_context::spend_policy::{Resolved, SpendLayer, SpendLayerPolicy, resolve_spend_policy};
use ah_rest_api_contract::{BudgetUnit, FilterQuery, Session, SessionEvent};
use ah_spend_gate::{BudgetWarning, SpendGate, scope_name};

use crate::budget::{self, BudgetRefusal, BudgetSnapshot};
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The label carrying a sub-session's SDK role. A session that has it was
/// admitted by a dispatch and holds a reservation while it runs; one without
/// it (a campaign's root session, an interactive session) spends only what
/// the ledger commits.
const SDK_ROLE_LABEL: &str = "sdk.role";

/// The calendar windows every scope's caps apply over.
const CALENDAR_WINDOWS: [SpendWindowKind; 3] = [
    SpendWindowKind::Daily,
    SpendWindowKind::Weekly,
    SpendWindowKind::Monthly,
];

/// The role that runs a Manager turn (`[[org.roles]]` id `manager`).
pub(crate) const MANAGER_ROLE: &str = "manager";

/// `soft_warn_percent` and `hard_limit_percent` when no layer sets them
/// (`specs/Spend-Circuit-Breakers.md`, built-in defaults).
const DEFAULT_SOFT_PERCENT: u8 = 80;
const DEFAULT_HARD_PERCENT: u8 = 100;

// ---------------------------------------------------------------------------
// Where a dispatch lands

/// The scopes of the spend hierarchy a dispatch falls under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DispatchTarget {
    /// The organization.
    pub(crate) org_id: String,
    /// The owning team's id, which selects the team database layer.
    pub(crate) team_id: Option<String>,
    /// The department key: the owning team's slug, which names its
    /// `[spend.departments.<slug>]` caps and its rows in the ledger.
    pub(crate) department: Option<String>,
    /// The campaign (task); `None` for work of no task.
    pub(crate) campaign: Option<String>,
    /// The catalog workspace (`ws_<ULID>`) the work runs for, whose
    /// Workspace-Template circuit breaker it is weighed against
    /// ([`crate::workspace_breaker`]); `None` for work of no workspace.
    pub(crate) workspace_uid: Option<String>,
    /// The user whose Manager's own budget the work is charged to: a
    /// Manager turn that evaluates no session (`specs/Spend-Circuit-Breakers.md`
    /// § "The Manager's own budget"); `None` for all other work.
    pub(crate) manager_own_user: Option<String>,
}

/// The target of work dispatched into `task_id`.
pub(crate) async fn task_target(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<DispatchTarget> {
    let team = task_team(state, tenant_ctx, task_id)
        .await?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;
    target_of(state, tenant_ctx, task_id, team).await
}

/// The owning team of `task_id`: `None` when the task is not in the tenant,
/// `Some(None)` for an org-level task.
async fn task_team(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<Option<Option<ah_local_db::TeamId>>> {
    TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .team_scope(&TaskId(task_id.to_string()))
        .await
        .map_err(|error| ServerError::Internal(format!("failed to resolve task team: {error}")))
}

/// The target of campaign `task_id`, owned by `team`.
async fn target_of(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    team: Option<ah_local_db::TeamId>,
) -> ServerResult<DispatchTarget> {
    let department = match &team {
        None => None,
        Some(_) => {
            let keys = department_keys(state, tenant_ctx).await?;
            // A team-owned task whose team row is gone cannot be keyed, and a
            // department cap that cannot be found would read as no cap at all.
            Some(keys.get(task_id).cloned().ok_or_else(|| {
                ServerError::Internal(format!(
                    "task {task_id}'s team has no slug, so its department caps cannot be read"
                ))
            })?)
        }
    };
    let workspace_uid = task_workspace(state, tenant_ctx, task_id).await?;
    Ok(DispatchTarget {
        org_id: tenant_ctx.org_id().as_str().to_string(),
        team_id: team.map(|team| team.as_str().to_string()),
        department,
        campaign: Some(task_id.to_string()),
        workspace_uid,
        manager_own_user: None,
    })
}

/// The future of a lookup a dispatch target needs, boxed (see
/// [`task_workspace`]).
type BoxedLookup<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = ServerResult<Option<String>>> + Send + 'a>>;

/// The catalog workspace task `task_id` runs for (`tasks.workspace_uid`).
///
/// Built and boxed by this synchronous call, so the lookup's future lives on
/// the heap rather than on the poll frame of the dispatch that awaits it: a
/// debug build's dispatch already runs close to its 2 MiB thread stack
/// (issues/2026-11-19-a-debug-builds-task-creation-request-runs-within-8-kib-of-a-2-mib-stack.org).
fn task_workspace<'a>(
    state: &'a AppState,
    tenant_ctx: &'a TenantContext,
    task_id: &'a str,
) -> BoxedLookup<'a> {
    Box::pin(async move {
        TaskStore::for_database(state.db.as_ref(), tenant_ctx)
            .workspace_uid(&TaskId(task_id.to_string()))
            .await
            .map_err(|error| ServerError::Internal(format!("reading task workspace: {error}")))
    })
}

/// The catalog workspace session `session_id` of `org_id` runs for, boxed as
/// [`task_workspace`] is.
fn session_workspace<'a>(
    state: &'a AppState,
    org_id: &'a str,
    session_id: &'a str,
) -> BoxedLookup<'a> {
    Box::pin(async move {
        Ok(
            crate::config::session_config_scope(&state.db, org_id, session_id)
                .await
                .map_err(|error| {
                    ServerError::Internal(format!(
                        "reading session {session_id}'s workspace: {error}"
                    ))
                })?
                .and_then(|scope| scope.workspace_uid)
                .filter(|uid| !uid.is_empty()),
        )
    })
}

/// The target of work done for `session`: its task's, or the organization's
/// alone when the session belongs to no task. A Manager turn evaluating
/// `session` is dispatched here.
pub(crate) async fn session_target(
    state: &AppState,
    session: &Session,
) -> ServerResult<DispatchTarget> {
    let tenant_ctx = session_tenant(session)?;
    let record = ah_local_db::SessionStore::for_database(state.db.as_ref(), &tenant_ctx)
        .get(&session.id)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("reading session {}: {error}", session.id))
        })?;
    match record.and_then(|record| record.task_id) {
        // A session bound to a task row this tenant does not hold is still
        // that campaign's work; it has no team to read caps for.
        Some(task_id) => {
            let team = task_team(state, &tenant_ctx, &task_id).await?.flatten();
            target_of(state, &tenant_ctx, &task_id, team).await
        }
        None => {
            // Work of no task still runs for the session's own workspace.
            let org_id = tenant_ctx.org_id().as_str().to_string();
            let workspace_uid = session_workspace(state, &org_id, &session.id).await?;
            Ok(DispatchTarget {
                org_id,
                team_id: None,
                department: None,
                campaign: None,
                workspace_uid,
                manager_own_user: None,
            })
        }
    }
}

/// The tenant a session belongs to; the default organization for a session
/// that names none (a local daemon's).
pub(crate) fn session_tenant(session: &Session) -> ServerResult<TenantContext> {
    match session.org_id.as_deref() {
        Some(org_id) => ah_local_db::TenantId::new(org_id)
            .map(TenantContext::new)
            .map_err(|error| ServerError::Internal(format!("invalid session tenant id: {error}"))),
        None => Ok(TenantContext::default()),
    }
}

/// Every team-owned task's department key.
async fn department_keys(
    state: &AppState,
    tenant_ctx: &TenantContext,
) -> ServerResult<HashMap<String, String>> {
    TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .department_keys()
        .await
        .map_err(|error| ServerError::Internal(format!("reading task departments: {error}")))
}

// ---------------------------------------------------------------------------
// Caps

/// The caps a dispatch is weighed against, and the policy modes they run under.
#[derive(Debug, Clone)]
pub(crate) struct ScopeCaps {
    /// The calendar and campaign caps of the organization, the campaign, the
    /// department and each role asked for.
    pub(crate) limits: Vec<SpendLimit>,
    /// The `per_branch` caps, instantiated for a branch by
    /// [`ScopeCaps::branch_limits`].
    branch: BranchCaps,
    pub(crate) policy: SpendEnforcerPolicy,
    /// The organization's effective `soft_warn_percent`, which the task's own
    /// ceiling warns at ([`task_ceiling_limit`]).
    pub(crate) soft_warn_percent: u8,
    /// `[spend] paused_process_retire_after_secs` as the layers resolve it:
    /// the grace before the idle agent process of a session paused by budget
    /// is retired (`crate::budget_pause::retire_paused_processes`).
    pub(crate) paused_process_retire_after_secs: u64,
    /// `[spend] breaker_escalation_after_secs` as the layers resolve it: how
    /// long a trip page of a workspace breaker waits for an acknowledgement
    /// before the next reachable person of the chain is paged
    /// (`crate::workspace_breaker_escalation::escalate_unacknowledged_pages`).
    pub(crate) breaker_escalation_after_secs: u64,
}

/// The `per_branch` caps of each scope, with the thresholds they run under.
#[derive(Debug, Clone, Default)]
struct BranchCaps {
    org: (WindowCeiling, (u8, u8)),
    department: Option<(String, WindowCeiling, (u8, u8))>,
    roles: BTreeMap<String, (WindowCeiling, (u8, u8))>,
}

impl ScopeCaps {
    /// The `per_branch` limits a branch `branch_id` running as `role` is held
    /// to: the organization's own `per_branch` default on the branch itself,
    /// the department's and the role's. The ledger keys each by the branch.
    pub(crate) fn branch_limits(&self, role: &str, branch_id: &str) -> Vec<SpendLimit> {
        let mut limits = Vec::new();
        let (org_cap, org_thresholds) = self.branch.org;
        push_limit(
            &mut limits,
            (SpendScopeKind::Branch, branch_id),
            SpendWindowKind::PerBranch,
            org_cap,
            org_thresholds,
        );
        if let Some((department, cap, thresholds)) = &self.branch.department {
            push_limit(
                &mut limits,
                (SpendScopeKind::Department, department),
                SpendWindowKind::PerBranch,
                *cap,
                *thresholds,
            );
        }
        if let Some((cap, thresholds)) = self.branch.roles.get(role) {
            push_limit(
                &mut limits,
                (SpendScopeKind::Role, role),
                SpendWindowKind::PerBranch,
                *cap,
                *thresholds,
            );
        }
        limits
    }
}

/// Tighten two optional caps to the smaller one (`min`); an unset cap never
/// tightens another.
fn tighter(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// The window of `ceilings` that `window` names.
fn window_of(ceilings: &SpendCeilings, window: SpendWindowKind) -> WindowCeiling {
    match window {
        SpendWindowKind::Daily => ceilings.daily,
        SpendWindowKind::Weekly => ceilings.weekly,
        SpendWindowKind::Monthly => ceilings.monthly,
        SpendWindowKind::PerCampaign => ceilings.per_campaign,
        SpendWindowKind::PerBranch => ceilings.per_branch,
    }
}

/// The tightest cap of `window` over every layer that sets one.
fn merged_window(layers: &[&SpendCeilings], window: SpendWindowKind) -> WindowCeiling {
    layers.iter().fold(WindowCeiling::default(), |acc, ceilings| {
        let next = window_of(ceilings, window);
        WindowCeiling {
            usd_microdollars: tighter(acc.usd_microdollars, next.usd_microdollars),
            tokens: tighter(acc.tokens, next.tokens),
        }
    })
}

/// The lowest `soft_warn_percent` (or `hard_limit_percent`) any layer sets.
fn merged_percent(values: impl Iterator<Item = Option<u8>>) -> Option<u8> {
    values.flatten().min()
}

/// The organization's own caps, from the resolved effective policy.
fn org_window(
    numeric: &BTreeMap<&'static str, Resolved<u64>>,
    window: SpendWindowKind,
) -> WindowCeiling {
    let value = |key: String| numeric.get(key.as_str()).map(|resolved| resolved.value);
    WindowCeiling {
        usd_microdollars: value(format!("{}_usd", window.as_str())),
        tokens: value(format!("{}_tokens", window.as_str())),
    }
}

/// Append one limit when its window carries any cap.
fn push_limit(
    limits: &mut Vec<SpendLimit>,
    (scope_kind, scope_id): (SpendScopeKind, &str),
    window: SpendWindowKind,
    cap: WindowCeiling,
    (soft_warn_percent, hard_limit_percent): (u8, u8),
) {
    if cap.usd_microdollars.is_none() && cap.tokens.is_none() {
        return;
    }
    limits.push(SpendLimit {
        scope_kind,
        scope_id: scope_id.to_string(),
        window,
        usd_microdollars: cap.usd_microdollars,
        tokens: cap.tokens,
        soft_warn_percent,
        hard_limit_percent,
    });
}

/// Caps keyed by a department's team slug or a role's id.
type CapsByKey = BTreeMap<String, SpendCeilings>;

/// The caps one layer document declares for departments, roles and the
/// Manager's own budget.
///
/// Returns `(departments, roles, manager_own)`: the first two keyed by the
/// department's team slug or the role's id, the last the layer's
/// `[spend.manager_own]`, if it has one. A malformed section is an error,
/// never an absent cap.
fn scope_caps_of(
    document: &serde_json::Value,
) -> Result<(CapsByKey, CapsByKey, Option<SpendCeilings>), String> {
    let mut departments = BTreeMap::new();
    let mut manager_own = None;
    if let Some(spend) = document.get("spend") {
        let policy: SpendPolicyConfig =
            serde_json::from_value(spend.clone()).map_err(|error| format!("[spend]: {error}"))?;
        for (team, department) in &policy.departments {
            let ceilings = department
                .ceilings()
                .map_err(|error| format!("[spend.departments.{team}]: {error}"))?;
            departments.insert(team.clone(), ceilings);
        }
        if let Some(own) = &policy.manager_own {
            manager_own =
                Some(own.ceilings().map_err(|error| format!("[spend.manager_own]: {error}"))?);
        }
    }
    let mut roles = BTreeMap::new();
    if let Some(list) = document.pointer("/org/roles").and_then(serde_json::Value::as_array) {
        for entry in list {
            let role: OrgRole = serde_json::from_value(entry.clone())
                .map_err(|error| format!("[[org.roles]]: {error}"))?;
            if let Some(budget) = &role.budget {
                let ceilings = budget
                    .ceilings()
                    .map_err(|error| format!("[org.roles.{}.budget]: {error}", role.id))?;
                roles.insert(role.id.clone(), ceilings);
            }
        }
    }
    Ok((departments, roles, manager_own))
}

/// The limits of `user`'s Manager's own budget: each calendar window's cap,
/// the tightest any layer of `layers` sets, and where no layer sets a USD
/// cap for the day or the month, the spec's default ($5.00 a day, $50.00 a
/// month; `specs/Spend-Circuit-Breakers.md` § "The Manager's own budget",
/// item 3). Its warning threshold is the tightest `soft_warn_percent` a layer
/// sets, else the organization's; its hard threshold the organization's.
fn manager_own_limits(
    user: &str,
    layers: &[SpendCeilings],
    soft_org: u8,
    hard_org: u8,
) -> Vec<SpendLimit> {
    use ah_config_types::spend::{
        MANAGER_OWN_DEFAULT_DAILY_USD, MANAGER_OWN_DEFAULT_MONTHLY_USD, usd_to_microdollars,
    };
    let declared: Vec<&SpendCeilings> = layers.iter().collect();
    let soft = merged_percent(declared.iter().map(|c| c.soft_warn_percent))
        .unwrap_or(soft_org)
        .min(hard_org);
    let default_usd = |window: SpendWindowKind| match window {
        SpendWindowKind::Daily => {
            usd_to_microdollars("daily_usd", MANAGER_OWN_DEFAULT_DAILY_USD).ok()
        }
        SpendWindowKind::Monthly => {
            usd_to_microdollars("monthly_usd", MANAGER_OWN_DEFAULT_MONTHLY_USD).ok()
        }
        _ => None,
    };
    let mut limits = Vec::new();
    for window in CALENDAR_WINDOWS {
        let mut cap = merged_window(&declared, window);
        if cap.usd_microdollars.is_none() {
            cap.usd_microdollars = default_usd(window);
        }
        push_limit(
            &mut limits,
            (SpendScopeKind::ManagerOwn, user),
            window,
            cap,
            (soft, hard_org),
        );
    }
    limits
}

/// The caps one scope declares across the layers, and its thresholds: the
/// tightest `soft_warn_percent` and `hard_limit_percent` any layer sets, or
/// the organization's when none does.
fn declared_caps<'a>(
    layers: &'a [BTreeMap<String, SpendCeilings>],
    key: &str,
    soft_org: u8,
    hard_org: u8,
) -> (Vec<&'a SpendCeilings>, (u8, u8)) {
    let declared: Vec<&SpendCeilings> = layers.iter().filter_map(|layer| layer.get(key)).collect();
    let soft = merged_percent(declared.iter().map(|c| c.soft_warn_percent)).unwrap_or(soft_org);
    let hard = merged_percent(declared.iter().map(|c| c.hard_limit_percent)).unwrap_or(hard_org);
    (declared, (soft, hard))
}

/// Resolve the caps a dispatch for `roles` into `target` is weighed against.
///
/// Reads the file layers and the organization and team database layers, as
/// `GET /api/v1/spend/policies` does. Limits are emitted for the organization
/// (its calendar windows), the campaign (the organization's `per_campaign`
/// default), the department (calendar and `per_campaign`) and each role in
/// `roles` (calendar and `per_campaign`). The `per_branch` caps of all of them
/// are kept for [`ScopeCaps::branch_limits`].
pub(crate) async fn scope_caps(
    state: &AppState,
    target: &DispatchTarget,
    roles: &[String],
) -> ServerResult<ScopeCaps> {
    let fail =
        |error: String| ServerError::Internal(format!("the spend policy is unreadable: {error}"));

    let paths = config_core::paths::discover_paths(None);
    let (mut documents, _notes) = budget::spend_file_documents(&paths);
    let selectors = crate::config::DbLayerSelectors {
        org_id: &target.org_id,
        team_key: target.team_id.as_deref(),
        workspace_key: None,
        repo_key: None,
    };
    let injected = crate::config::assemble_db_injected_layers(&state.db, &selectors).await?;
    for db_layer in injected {
        let layer = match db_layer.scope {
            config_core::Scope::DbOrg => SpendLayer::OrgDb,
            config_core::Scope::DbTeam => SpendLayer::TeamDb,
            _ => continue,
        };
        documents.push((layer, db_layer.json));
    }

    let mut policies: Vec<SpendLayerPolicy> = Vec::new();
    let mut department_layers: Vec<BTreeMap<String, SpendCeilings>> = Vec::new();
    let mut role_layers: Vec<BTreeMap<String, SpendCeilings>> = Vec::new();
    let mut manager_own_layers: Vec<SpendCeilings> = Vec::new();
    for (layer, document) in &documents {
        if let Some(policy) = budget::spend_layer_from_document(*layer, document).map_err(fail)? {
            policies.push(policy);
        }
        let (departments, roles, manager_own) = scope_caps_of(document).map_err(fail)?;
        department_layers.push(departments);
        role_layers.push(roles);
        manager_own_layers.extend(manager_own);
    }

    let resolved = resolve_spend_policy(&policies);
    let soft_org = resolved.numeric.get("soft_warn_percent").map_or(DEFAULT_SOFT_PERCENT, |r| {
        u8::try_from(r.value).unwrap_or(DEFAULT_SOFT_PERCENT)
    });
    let hard_org = resolved.numeric.get("hard_limit_percent").map_or(DEFAULT_HARD_PERCENT, |r| {
        u8::try_from(r.value).unwrap_or(DEFAULT_HARD_PERCENT)
    });
    let org_thresholds = (soft_org, hard_org);

    let mut limits = Vec::new();
    for window in CALENDAR_WINDOWS {
        push_limit(
            &mut limits,
            (SpendScopeKind::Org, &target.org_id),
            window,
            org_window(&resolved.numeric, window),
            org_thresholds,
        );
    }
    if let Some(campaign) = &target.campaign {
        push_limit(
            &mut limits,
            (SpendScopeKind::Campaign, campaign),
            SpendWindowKind::PerCampaign,
            org_window(&resolved.numeric, SpendWindowKind::PerCampaign),
            org_thresholds,
        );
    }
    let mut branch = BranchCaps {
        org: (
            org_window(&resolved.numeric, SpendWindowKind::PerBranch),
            org_thresholds,
        ),
        ..BranchCaps::default()
    };

    // A scope's calendar windows always apply; its `per_campaign` window only
    // when the work belongs to a campaign, because the ledger keys it by one.
    let scope_windows: Vec<SpendWindowKind> = CALENDAR_WINDOWS
        .into_iter()
        .chain(target.campaign.is_some().then_some(SpendWindowKind::PerCampaign))
        .collect();
    if let Some(department) = &target.department {
        let (declared, thresholds) =
            declared_caps(&department_layers, department, soft_org, hard_org);
        for window in &scope_windows {
            push_limit(
                &mut limits,
                (SpendScopeKind::Department, department),
                *window,
                merged_window(&declared, *window),
                thresholds,
            );
        }
        branch.department = Some((
            department.clone(),
            merged_window(&declared, SpendWindowKind::PerBranch),
            thresholds,
        ));
    }
    for role in roles {
        let (declared, thresholds) = declared_caps(&role_layers, role, soft_org, hard_org);
        for window in &scope_windows {
            push_limit(
                &mut limits,
                (SpendScopeKind::Role, role),
                *window,
                merged_window(&declared, *window),
                thresholds,
            );
        }
        branch.roles.insert(
            role.clone(),
            (
                merged_window(&declared, SpendWindowKind::PerBranch),
                thresholds,
            ),
        );
    }

    // A Manager turn that evaluates no session: its user's own budget.
    if let Some(user) = &target.manager_own_user {
        limits.extend(manager_own_limits(
            user,
            &manager_own_layers,
            soft_org,
            hard_org,
        ));
    }

    let policy = SpendEnforcerPolicy {
        subscription_accounting: resolved
            .subscription_accounting
            .as_ref()
            .map(|resolved| resolved.value)
            .unwrap_or_default(),
        unpriced_model_policy: resolved
            .unpriced_model_policy
            .as_ref()
            .map(|resolved| resolved.value)
            .unwrap_or_default(),
        subscription_window_max_percent: None,
    };
    let paused_process_retire_after_secs =
        resolved.numeric.get("paused_process_retire_after_secs").map_or(
            ah_org_context::spend_policy::DEFAULT_PAUSED_PROCESS_RETIRE_AFTER_SECS,
            |resolved| resolved.value,
        );
    let breaker_escalation_after_secs =
        resolved.numeric.get("breaker_escalation_after_secs").map_or(
            ah_org_context::spend_policy::DEFAULT_BREAKER_ESCALATION_AFTER_SECS,
            |resolved| resolved.value,
        );
    Ok(ScopeCaps {
        limits,
        branch,
        policy,
        soft_warn_percent: soft_org,
        paused_process_retire_after_secs,
        breaker_escalation_after_secs,
    })
}

// ---------------------------------------------------------------------------
// What sessions have done

/// What one session has done, read off its own event log.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionFacts {
    /// The session's id.
    pub(crate) id: String,
    /// The session's `sdk.role`, or `unknown`.
    pub(crate) role: String,
    /// The model the session runs.
    pub(crate) model: String,
    /// Whether it has finished. A finished session holds no reservation.
    pub(crate) terminal: bool,
    /// Tokens it has spent so far.
    pub(crate) tokens_spent: u64,
    /// USD it has spent so far, in microdollars (zero when unpriced).
    pub(crate) usd_spent_micro: u64,
    /// Its prompt-cache token categories, for the cache-efficiency report.
    pub(crate) cache: UsageBreakdown,
}

/// A sub-session admitted by a dispatch and not finished, anywhere in the
/// organization, with the scopes its reservation is held against.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InFlight {
    pub(crate) facts: SessionFacts,
    /// Its campaign, when the server knows it.
    pub(crate) campaign: Option<String>,
    /// Its campaign's department key, when it has one.
    pub(crate) department: Option<String>,
}

/// One read of everything a dispatch or a budget report weighs: the events of
/// a campaign's own sessions and the organization's in-flight sub-sessions.
pub(crate) struct ScopeRead {
    /// Every session read, by id (the campaign's own, then the others).
    pub(crate) events: HashMap<String, Vec<SessionEvent>>,
    /// The organization's sub-sessions still in flight, this campaign's
    /// included.
    pub(crate) in_flight: Vec<InFlight>,
}

/// Read the campaign's own sessions (`own`, of `target.campaign`) and every
/// in-flight sub-session of the organization, with ONE batched event-log
/// read.
///
/// A session of another campaign is a candidate when its stored status is not
/// terminal and it carries an `sdk.role`; its event log then decides whether
/// it is still running, as for the campaign's own. A failed read is an error,
/// not zero spend: an unreadable sibling would otherwise reserve nothing and
/// admit work the organization cannot afford.
pub(crate) async fn read_scope(
    state: &AppState,
    tenant_ctx: &TenantContext,
    target: &DispatchTarget,
    own: &[Session],
) -> ServerResult<ScopeRead> {
    let org_sessions = state
        .session_store
        .list_sessions_for_tenant(&FilterQuery::default(), tenant_ctx.org_id().as_str(), false)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("listing the organization's sessions: {error}"))
        })?;
    let own_ids: HashSet<&str> = own.iter().map(|session| session.id.as_str()).collect();
    let others: Vec<&Session> = org_sessions
        .iter()
        .filter(|session| !own_ids.contains(session.id.as_str()))
        .filter(|session| !session.status.is_terminal())
        .filter(|session| session.task.labels.contains_key(SDK_ROLE_LABEL))
        .collect();

    let task_of: HashMap<String, String> = if others.is_empty() {
        HashMap::new()
    } else {
        TaskStore::for_database(state.db.as_ref(), tenant_ctx)
            .session_ids_by_task()
            .await
            .map_err(|error| ServerError::Internal(format!("reading session tasks: {error}")))?
            .into_iter()
            .flat_map(|(task, sessions)| {
                sessions.into_iter().map(move |session| (session, task.clone()))
            })
            .collect()
    };
    let departments = if others.is_empty() {
        HashMap::new()
    } else {
        department_keys(state, tenant_ctx).await?
    };

    let ids: Vec<String> = own
        .iter()
        .map(|session| session.id.clone())
        .chain(others.iter().map(|session| session.id.clone()))
        .collect();
    let events = state
        .session_store
        .get_session_events_batch(&ids)
        .await
        .map_err(|error| ServerError::Internal(format!("reading session events: {error}")))?;

    let mut in_flight = Vec::new();
    for (session, campaign, department) in own
        .iter()
        .filter(|session| session.task.labels.contains_key(SDK_ROLE_LABEL))
        .map(|session| (session, target.campaign.clone(), target.department.clone()))
        .chain(others.iter().map(|session| {
            let campaign = task_of.get(&session.id).cloned();
            let department = campaign.as_ref().and_then(|task| departments.get(task).cloned());
            (*session, campaign, department)
        }))
    {
        let facts = facts_of(session, events.get(&session.id).map_or(&[], Vec::as_slice));
        if !facts.terminal {
            in_flight.push(InFlight {
                facts,
                campaign,
                department,
            });
        }
    }
    Ok(ScopeRead { events, in_flight })
}

/// Each session's facts, from events already read (no event-log read here).
pub(crate) fn facts_from_events(
    sessions: &[Session],
    events: &HashMap<String, Vec<SessionEvent>>,
) -> Vec<SessionFacts> {
    sessions
        .iter()
        .map(|session| facts_of(session, events.get(&session.id).map_or(&[], Vec::as_slice)))
        .collect()
}

/// One session's facts from its events.
fn facts_of(session: &Session, events: &[SessionEvent]) -> SessionFacts {
    let status = crate::handlers::tasks::latest_session_status(events)
        .unwrap_or_else(|| session.status.clone());
    let role = session
        .task
        .labels
        .get(SDK_ROLE_LABEL)
        .cloned()
        .unwrap_or_else(|| String::from("unknown"));
    let model = session.agent.model.clone();
    let tokens_spent = budget::session_tokens(events);
    let usd_spent_micro =
        micro_of_dollars(budget::session_spend(BudgetUnit::Usd, events, &model).actual);
    SessionFacts {
        id: session.id.clone(),
        terminal: budget::is_terminal(status),
        tokens_spent,
        usd_spent_micro,
        cache: cache_of(events),
        role,
        model,
    }
}

/// The cache categories of every request in `events`, as one breakdown.
fn cache_of(events: &[SessionEvent]) -> UsageBreakdown {
    let mut total = UsageBreakdown::default();
    for event in events {
        let SessionEvent::LlmRequest(request) = event else {
            continue;
        };
        let Some(usage) = request.usage.as_ref() else {
            continue;
        };
        let tokens = UsageBreakdown::from_usage(&TokenUsage::from(usage.as_ref()));
        total.uncached_input += tokens.uncached_input;
        total.cache_read += tokens.cache_read;
        total.cache_write_5m += tokens.cache_write_5m;
        total.cache_write_1h += tokens.cache_write_1h;
        total.cache_write_default += tokens.cache_write_default;
        total.output += tokens.output;
    }
    total
}

/// USD as whole microdollars, rounded up so a reservation is never understated.
fn micro_of_dollars(dollars: f64) -> u64 {
    if !dollars.is_finite() || dollars <= 0.0 {
        return 0;
    }
    (dollars * 1_000_000.0).ceil() as u64
}

/// What an in-flight session still holds: `estimate - spent` in each unit,
/// floored at zero, exactly as the task-level ceiling reserves it.
fn held_by(facts: &SessionFacts) -> (u64, u64) {
    let tokens =
        (budget::role_estimate_tokens(&facts.role) as u64).saturating_sub(facts.tokens_spent);
    let usd = budget::role_estimate(BudgetUnit::Usd, &facts.role, &facts.model)
        .map(micro_of_dollars)
        .unwrap_or(0)
        .saturating_sub(facts.usd_spent_micro);
    (usd, tokens)
}

/// The reservations the organization's in-flight sub-sessions hold against
/// the scopes of `target`, as rows of [`ScopeSpend`].
///
/// Every in-flight sub-session holds its reservation against the
/// organization's calendar windows, its role's and its department's. A
/// `per_campaign` window belongs to one campaign, so only the sub-sessions of
/// `target`'s campaign hold against the campaign's cap and against the
/// `per_campaign` caps of their role and department. `per_branch` windows hold
/// nothing: a dispatch starts a new branch, which no one has reserved.
pub(crate) fn reservation_rows(target: &DispatchTarget, in_flight: &[InFlight]) -> Vec<ScopeSpend> {
    let mut held: BTreeMap<(SpendScopeKind, String, SpendWindowKind), (u64, u64)> = BTreeMap::new();
    let mut hold =
        |kind: SpendScopeKind, id: &str, window: SpendWindowKind, usd: u64, tokens: u64| {
            let entry = held.entry((kind, id.to_string(), window)).or_insert((0, 0));
            entry.0 += usd;
            entry.1 += tokens;
        };
    for session in in_flight {
        let (usd, tokens) = held_by(&session.facts);
        if usd == 0 && tokens == 0 {
            continue;
        }
        let same_campaign = target.campaign.is_some() && session.campaign == target.campaign;
        let windows: Vec<SpendWindowKind> = CALENDAR_WINDOWS
            .into_iter()
            .chain(same_campaign.then_some(SpendWindowKind::PerCampaign))
            .collect();
        for window in &windows {
            hold(
                SpendScopeKind::Role,
                &session.facts.role,
                *window,
                usd,
                tokens,
            );
            if let Some(department) = &session.department {
                hold(SpendScopeKind::Department, department, *window, usd, tokens);
            }
        }
        for window in CALENDAR_WINDOWS {
            hold(SpendScopeKind::Org, &target.org_id, window, usd, tokens);
        }
        if let (true, Some(campaign)) = (same_campaign, &target.campaign) {
            hold(
                SpendScopeKind::Campaign,
                campaign,
                SpendWindowKind::PerCampaign,
                usd,
                tokens,
            );
        }
    }
    held.into_iter()
        .map(|((kind, id, window), (usd, tokens))| ScopeSpend {
            scope_kind: kind,
            scope_id: id,
            window,
            // On a reservation row `spent_*` holds the reserved amounts.
            spent_microdollars: usd,
            spent_tokens: tokens,
        })
        .collect()
}

/// A ledger gate over `limits` for work in `target` on branch `branch_id`.
///
/// The ledger keys the department by its slug and a `per_branch` window by
/// the branch, so those are the scopes the gate reads rows for.
fn gate_for(
    caps: &ScopeCaps,
    limits: Vec<SpendLimit>,
    state: &AppState,
    target: &DispatchTarget,
    role: &str,
    branch_id: &str,
) -> ServerResult<SpendGate> {
    let prices = budget::price_table().map_err(ServerError::Internal)?;
    let scopes = SpendTurnScopes {
        org_id: target.org_id.clone(),
        team_id: target.department.clone(),
        campaign_id: target.campaign.clone(),
        session_id: branch_id.to_string(),
        role: role.to_string(),
    };
    Ok(SpendGate::new(
        state.db.pool().clone(),
        Arc::new(prices.clone()),
        caps.policy,
        limits,
        scopes,
    ))
}

/// A branch id no session has: a dispatch starts a new branch, so its
/// `per_branch` rows are empty by construction.
fn new_branch_id() -> String {
    format!("dispatch-{}", uuid::Uuid::now_v7())
}

// ---------------------------------------------------------------------------
// Admission

/// The refusal a dispatch returns, with the scope and numbers it names.
fn refusal_body(refusal: &DispatchRefusal) -> BudgetRefusal {
    match &refusal.refusal {
        SpendRefusal::BudgetExhausted(utilization) => {
            let unit = match utilization.unit {
                SpendUnit::Usd => BudgetUnit::Usd,
                _ => BudgetUnit::Tokens,
            };
            let scale = |value: f64| match unit {
                BudgetUnit::Usd => value / 1_000_000.0,
                BudgetUnit::Tokens => value,
            };
            let limit = scale(utilization.limit as f64);
            let spent = scale(utilization.spent as f64);
            let reserved = scale(refusal.reserved as f64);
            let required = scale(refusal.required as f64);
            let remaining = limit - spent;
            let available = (remaining - reserved).max(0.0);
            let scope = scope_name(utilization.scope_kind, &utilization.scope_id);
            let window = utilization.window.as_str().to_string();
            BudgetRefusal {
                error: "budget_exhausted",
                unit,
                remaining,
                reserved,
                available,
                required,
                detail: format!(
                    "{scope} {window} cap of {limit} {unit}: {spent} spent and {reserved} reserved \
                     for admitted work leave {available} available, but this dispatch needs \
                     {required}. Refused before it started; work already admitted keeps running."
                ),
                scope: Some(scope),
                window: Some(window),
                limit: Some(limit),
                spent: Some(spent),
            }
        }
        SpendRefusal::UnpricedModelUnderUsdBudget {
            model,
            scope_kind,
            scope_id,
        } => BudgetRefusal {
            error: "budget_exhausted",
            unit: BudgetUnit::Usd,
            remaining: 0.0,
            reserved: 0.0,
            available: 0.0,
            required: 0.0,
            detail: budget::unpriced_model_refusal(model, "a dispatch"),
            scope: Some(scope_name(*scope_kind, scope_id)),
            window: None,
            limit: None,
            spent: None,
        },
        other => BudgetRefusal {
            error: "budget_exhausted",
            unit: BudgetUnit::Tokens,
            remaining: 0.0,
            reserved: 0.0,
            available: 0.0,
            required: 0.0,
            detail: format!("a dispatch was refused: {other:?}"),
            scope: None,
            window: None,
            limit: None,
            spent: None,
        },
    }
}

/// What one dispatch asks the budget to hold.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DispatchRequest<'a> {
    /// The role the work runs as.
    pub(crate) role: &'a str,
    /// The reservation in USD microdollars; `None` when the work's model is
    /// not priced, which a usd cap refuses rather than guesses (EP14).
    pub(crate) usd_microdollars: Option<u64>,
    /// The model, named in the unpriced refusal.
    pub(crate) model: &'a str,
    /// The reservation in tokens.
    pub(crate) tokens: u64,
}

impl<'a> DispatchRequest<'a> {
    /// A session of `role` on `model`: the role's estimate, priced at the
    /// model (`specs/Task-Orchestration-SDK.md` §"Spend budget").
    pub(crate) fn session(role: &'a str, model: &'a str) -> Self {
        Self {
            role,
            usd_microdollars: budget::role_estimate(BudgetUnit::Usd, role, model)
                .ok()
                .map(micro_of_dollars),
            model,
            tokens: budget::role_estimate_tokens(role) as u64,
        }
    }
}

/// Admit `request` into `target` against every hierarchical cap, counting the
/// organization's in-flight reservations (`in_flight`), and against the
/// circuit breaker of the workspace the work runs for, when it runs for one
/// (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker").
/// The breaker is measured, and its transition recorded, first: a tripped
/// breaker refuses whatever the hierarchy would say.
///
/// `Err(BudgetExhausted)` when it does not fit. The caller holds the
/// organization's admission lock ([`crate::spend_admission::AdmissionLocks`])
/// across this check and the creation of what it admits, so two racing
/// dispatches, in one server process or in two, see each other's reservation.
pub(crate) async fn admit_dispatch(
    state: &AppState,
    target: &DispatchTarget,
    in_flight: &[InFlight],
    request: &DispatchRequest<'_>,
) -> ServerResult<()> {
    let caps = scope_caps(state, target, &[request.role.to_string()]).await?;
    let branch_id = new_branch_id();
    let mut limits = caps.limits.clone();
    limits.extend(caps.branch_limits(request.role, &branch_id));
    let reservation = RoleReservation {
        role: request.role.to_string(),
        model: request.model.to_string(),
        usd_microdollars: request.usd_microdollars,
        tokens: request.tokens,
    };
    let reserved = reservation_rows(target, in_flight);
    let now_ms = chrono::Utc::now().timestamp_millis();
    if let Some(workspace_uid) = &target.workspace_uid {
        let breaker =
            crate::workspace_breaker::measure_boxed(state, &target.org_id, workspace_uid, now_ms)
                .await?;
        breaker
            .admit(
                org_calendar_reservation(&reserved),
                request.usd_microdollars,
            )
            .map_err(ServerError::BudgetExhausted)?;
    }
    let gate = gate_for(&caps, limits, state, target, request.role, &branch_id)?;
    let admission = gate
        .admit_dispatch(&reserved, &reservation, now_ms)
        .await
        .map_err(|error| ServerError::Internal(format!("reading the spend ledger: {error}")))?;
    match admission {
        DispatchAdmission::Admitted => Ok(()),
        DispatchAdmission::Refused(refusal) => Err(ServerError::BudgetExhausted(Box::new(
            refusal_body(&refusal),
        ))),
    }
}

/// The USD the organization's in-flight reservations hold against its
/// `daily` and `monthly` windows: the larger of the two (every reservation
/// holds against all of the organization's calendar windows, so they agree).
fn org_calendar_reservation(reserved: &[ScopeSpend]) -> u64 {
    reserved
        .iter()
        .filter(|row| {
            row.scope_kind == SpendScopeKind::Org
                && matches!(
                    row.window,
                    SpendWindowKind::Daily | SpendWindowKind::Monthly
                )
        })
        .map(|row| row.spent_microdollars)
        .max()
        .unwrap_or(0)
}

/// The policy's cap of one ledger window as the layers resolve it now, with
/// its hard threshold: the `base_policy_ceiling` a budget approval adds the
/// window's approved top-ups to (`specs/Spend-Circuit-Breakers.md`
/// § "Authority Check and Audit Trail", step 3).
///
/// `key` is the tripped window, `branch_role` the role whose `per_branch`
/// caps a branch runs under (the role of a `role:<id>` scope, else the
/// session's). `usd` picks the cap's unit: microdollars, else tokens.
/// `None` when the policy no longer caps that window in that unit.
pub(crate) async fn policy_ceiling(
    state: &AppState,
    target: &DispatchTarget,
    branch_role: &str,
    key: &ah_local_db::SpendRollupKey,
    usd: bool,
) -> ServerResult<Option<(u64, u8)>> {
    let mut roles = vec![branch_role.to_string()];
    if key.scope_kind == SpendScopeKind::Role {
        roles.push(key.scope_id.clone());
    }
    roles.sort();
    roles.dedup();
    let caps = scope_caps(state, target, &roles).await?;
    // A `per_branch` window is keyed by the branch (the session id).
    let branch_id = if key.window_kind == SpendWindowKind::PerBranch {
        key.window_id.as_str()
    } else {
        ""
    };
    let mut limits = caps.limits.clone();
    limits.extend(caps.branch_limits(branch_role, branch_id));
    Ok(limits
        .iter()
        .find(|limit| {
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
        }))
}

/// Every policy cap a turn of session `session_id`, running as `role` in
/// `target`, is weighed against, as the layers resolve them now (before
/// approved top-ups): the organization's, the campaign's, the department's
/// and the role's calendar and campaign caps, and the `per_branch` caps of
/// the branch, the department and the role keyed by the session. These are
/// the ceilings a budget approval checks for one that would trip again
/// (`specs/Spend-Circuit-Breakers.md` § "CLI: `ah session resume <id>
/// --approve-budget <delta>`").
pub(crate) async fn session_limits(
    state: &AppState,
    target: &DispatchTarget,
    role: &str,
    session_id: &str,
) -> ServerResult<Vec<SpendLimit>> {
    let caps = scope_caps(state, target, &[role.to_string()]).await?;
    let mut limits = caps.limits.clone();
    limits.extend(caps.branch_limits(role, session_id));
    Ok(limits)
}

/// The limit the task's own ceiling, the `budget` it was created with
/// (`specs/Task-Orchestration-SDK.md` § "Spend budget"), sets at the proxies'
/// turn gate (`specs/Spend-Circuit-Breakers.md` § "Boundary 1", item 1).
///
/// The ledger already keys a task's spend: it is the `campaign` scope's
/// `per_campaign` row of the task, which every settled turn of the task's
/// sessions updates. So the ceiling is a cap on that row, in the ceiling's
/// unit, and the gate reads it with the same rollup read as every other cap.
/// A refusal names `campaign` and `per_campaign`.
///
/// The breaker trips once the committed spend reaches `total`: the hard
/// threshold is 100%, and a token ceiling is the smallest whole number of
/// tokens at or above `total`, so `spent >= cap` is `spent >= total`. A USD
/// ceiling is stored as microdollars rounded to the nearest one, as an
/// authored USD cap is (`specs/Spend-Circuit-Breakers.md` § "Layered
/// Precedence and Monotonic Tightening", "Normalisation"). It warns at the
/// organization's `soft_warn_percent`, like a cap that sets none of its own.
/// `None` for an uncapped task.
pub(crate) fn task_ceiling_limit(
    task_id: &str,
    ceiling: &budget::BudgetCeiling,
    soft_warn_percent: u8,
) -> Option<SpendLimit> {
    let total = ceiling.total?;
    // `from_request` and `from_labels` admit only finite, non-negative
    // totals; `as` saturates a total beyond the ledger's integers, which no
    // committed spend reaches.
    let (usd_microdollars, tokens) = match ceiling.unit {
        BudgetUnit::Tokens => (None, Some(total.ceil() as u64)),
        BudgetUnit::Usd => (Some((total * 1_000_000.0).round() as u64), None),
    };
    Some(SpendLimit {
        scope_kind: SpendScopeKind::Campaign,
        scope_id: task_id.to_string(),
        window: SpendWindowKind::PerCampaign,
        usd_microdollars,
        tokens,
        soft_warn_percent: soft_warn_percent.min(DEFAULT_HARD_PERCENT),
        hard_limit_percent: DEFAULT_HARD_PERCENT,
    })
}

/// The proxies' turn gate of `session` (`specs/Spend-Circuit-Breakers.md`
/// § "Boundary 1", item 1): the session's scopes, every policy cap a turn of
/// it is weighed against ([`session_limits`]) and its task's own ceiling
/// ([`task_ceiling_limit`]), over the server's ledger.
///
/// The task's ceiling is read off the task's sessions, where task creation
/// stamped it (`handlers::sdk::task_budget_ceiling`); an unreadable ceiling
/// fails the gate's construction rather than leaving the task uncapped.
///
/// The release of a budget pause weighs a paused session's current caps
/// with it (`crate::budget_release`). No proxy installs this gate for a
/// production session yet
/// (issues/2026-12-07-no-production-session-has-a-spend-gate-installed-in-its-proxy.org);
/// the test-support harness hands it to tests that run a real proxy.
pub(crate) async fn session_turn_gate(
    state: &AppState,
    session: &Session,
) -> ServerResult<SpendGate> {
    let target = session_target(state, session).await?;
    let role = session_role(session);
    let caps = scope_caps(state, &target, std::slice::from_ref(&role)).await?;
    let mut limits = caps.limits.clone();
    limits.extend(caps.branch_limits(&role, &session.id));
    limits.extend(task_ceiling_of(state, session, &target, caps.soft_warn_percent).await?);
    gate_for(&caps, limits, state, &target, &role, &session.id)
}

/// The limit the own ceiling of `session`'s task sets ([`task_ceiling_limit`]),
/// read off the task's sessions; `None` for a session of no task or of an
/// uncapped task.
async fn task_ceiling_of(
    state: &AppState,
    session: &Session,
    target: &DispatchTarget,
    soft_warn_percent: u8,
) -> ServerResult<Option<SpendLimit>> {
    let Some(task_id) = &target.campaign else {
        return Ok(None);
    };
    let tenant_ctx = session_tenant(session)?;
    let sessions = crate::handlers::sdk::task_sessions(state, &tenant_ctx, task_id).await?;
    let ceiling = crate::handlers::sdk::task_budget_ceiling(&sessions)?;
    Ok(task_ceiling_limit(task_id, &ceiling, soft_warn_percent))
}

/// The cap the own ceiling of `session`'s task sets on the task's `campaign`
/// `per_campaign` window, as the session's turn gate weighs it
/// ([`session_turn_gate`]); `None` for a session of no task or of an
/// uncapped task. A budget approval of that window reads it when the policy
/// does not cap the window (`crate::budget_approval::ceiling_now`).
pub(crate) async fn task_ceiling_cap(
    state: &AppState,
    session: &Session,
    target: &DispatchTarget,
) -> ServerResult<Option<SpendLimit>> {
    // The soft threshold is not part of the cap.
    task_ceiling_of(state, session, target, DEFAULT_HARD_PERCENT).await
}

/// The role a session runs as (its SDK role label), `unknown` without one,
/// as the ledger and the dispatch gate name it.
pub(crate) fn session_role(session: &Session) -> String {
    session
        .task
        .labels
        .get(SDK_ROLE_LABEL)
        .cloned()
        .unwrap_or_else(|| String::from("unknown"))
}

/// The soft warning in effect for work in `target` running as `roles`: the
/// most used scope-window of the hierarchy at or above its
/// `soft_warn_percent` and below its hard threshold
/// (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 2).
pub(crate) async fn warning_for(
    state: &AppState,
    target: &DispatchTarget,
    roles: &[String],
) -> ServerResult<Option<BudgetWarning>> {
    let caps = scope_caps(state, target, roles).await?;
    let gate = gate_for(
        &caps,
        caps.limits.clone(),
        state,
        target,
        "",
        &new_branch_id(),
    )?;
    gate.warning(chrono::Utc::now().timestamp_millis())
        .await
        .map_err(|error| ServerError::Internal(format!("reading the spend ledger: {error}")))
}

// ---------------------------------------------------------------------------
// The Manager's turn

/// The Manager-turn gate the server installs (`specs/Spend-Circuit-Breakers.md`
/// §"Boundary 2", item 1: "before executing a Manager LLM turn"): every
/// evaluation the Manager makes for a session is admitted here first, as a
/// dispatch of the `manager` role into that session's campaign.
///
/// A Manager turn reserves the `manager` role's token estimate. Its USD
/// reservation is zero: the turn runs on the Manager agent's model, which the
/// server does not price here, and each of its LLM requests is held to the USD
/// caps by the proxy's turn gate (Boundary 1), which refuses an unpriced model
/// under one. So a usd cap refuses the turn once committed spend and in-flight
/// reservations exceed it.
pub(crate) struct ManagerTurnAdmitter {
    state: AppState,
    session: Session,
}

impl ManagerTurnAdmitter {
    /// The gate for Manager turns that evaluate `session`.
    pub(crate) fn new(state: AppState, session: Session) -> Self {
        Self { state, session }
    }

    /// Admit one Manager turn, returning the soft warning to put in its
    /// context, or refuse it with the budget refusal.
    pub(crate) async fn admit_turn(&self) -> ServerResult<Option<BudgetWarning>> {
        let target = session_target(&self.state, &self.session).await?;
        let tenant_ctx = session_tenant(&self.session)?;
        // The organization's lock only: a Manager turn records no
        // sub-session, and it never holds the organization's lock while
        // waiting for a task's (`crate::spend_admission`).
        let _locks =
            crate::spend_admission::AdmissionLocks::take(&self.state, &target.org_id, None).await?;
        let read = read_scope(&self.state, &tenant_ctx, &target, &[]).await?;
        let request = DispatchRequest {
            role: MANAGER_ROLE,
            usd_microdollars: Some(0),
            model: "",
            tokens: budget::role_estimate_tokens(MANAGER_ROLE) as u64,
        };
        admit_dispatch(&self.state, &target, &read.in_flight, &request).await?;
        // The campaign's warning: the scopes its sub-sessions and its Manager
        // run under.
        let mut roles: Vec<String> = read
            .in_flight
            .iter()
            .filter(|session| session.campaign == target.campaign)
            .map(|session| session.facts.role.clone())
            .chain(std::iter::once(MANAGER_ROLE.to_string()))
            .collect();
        if let Some(role) = self.session.task.labels.get(SDK_ROLE_LABEL) {
            roles.push(role.clone());
        }
        roles.sort();
        roles.dedup();
        warning_for(&self.state, &target, &roles).await
    }
}

#[async_trait::async_trait]
impl ah_manager_agent::spend::DispatchAdmitter for ManagerTurnAdmitter {
    async fn admit(
        &self,
        tool_name: &str,
    ) -> Result<Option<BudgetWarning>, ah_manager_agent::ToolError> {
        match self.admit_turn().await {
            Ok(warning) => Ok(warning),
            Err(ServerError::BudgetExhausted(refusal)) => {
                Err(ah_manager_agent::ToolError::BudgetExhausted {
                    detail: format!("{tool_name}: {}", refusal.detail),
                })
            }
            Err(other) => Err(ah_manager_agent::ToolError::Internal {
                detail: other.to_string(),
            }),
        }
    }
}

/// The gate for a Manager turn that evaluates no session, such as one
/// answering a feedback request with no session under its task creator's
/// default auto-answer set (`specs/Spend-Circuit-Breakers.md` § "The
/// Manager's own budget"). The turn is charged to the Manager's own budget of
/// `user`, separate from every campaign. It is weighed against that budget,
/// the organization's calendar caps and the `manager` role's, under the
/// organization's admission lock, as "A Manager turn" is (§ "Boundary 2",
/// item 1). Fail-closed: a ledger or policy it cannot read is an error, and
/// the evaluation does not decide.
// Only its tests use it until the evaluation scheduler admits a sessionless
// Manager turn through it (B2c S4), which removes this allowance.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct ManagerOwnTurnAdmitter {
    state: AppState,
    tenant: TenantContext,
    user: String,
}

// Only its tests use it until the evaluation scheduler admits a sessionless
// Manager turn through it (B2c S4), which removes this allowance.
#[cfg_attr(not(test), allow(dead_code))]
impl ManagerOwnTurnAdmitter {
    /// The gate for Manager turns charged to `user`'s own budget in `tenant`.
    pub(crate) fn new(state: AppState, tenant: TenantContext, user: String) -> Self {
        Self {
            state,
            tenant,
            user,
        }
    }

    /// The scopes the turn falls under: the organization, the user's own
    /// budget, and no campaign, department or workspace.
    fn target(&self) -> DispatchTarget {
        DispatchTarget {
            org_id: self.tenant.org_id().as_str().to_string(),
            team_id: None,
            department: None,
            campaign: None,
            workspace_uid: None,
            manager_own_user: Some(self.user.clone()),
        }
    }

    /// Admit one Manager turn, returning the soft warning to put in its
    /// context, or refuse it with the budget refusal.
    pub(crate) async fn admit_turn(&self) -> ServerResult<Option<BudgetWarning>> {
        let target = self.target();
        let _locks =
            crate::spend_admission::AdmissionLocks::take(&self.state, &target.org_id, None).await?;
        let read = read_scope(&self.state, &self.tenant, &target, &[]).await?;
        let request = DispatchRequest {
            role: MANAGER_ROLE,
            usd_microdollars: Some(0),
            model: "",
            tokens: budget::role_estimate_tokens(MANAGER_ROLE) as u64,
        };
        admit_dispatch(&self.state, &target, &read.in_flight, &request).await?;
        warning_for(&self.state, &target, &[MANAGER_ROLE.to_string()]).await
    }
}

#[async_trait::async_trait]
impl ah_manager_agent::spend::DispatchAdmitter for ManagerOwnTurnAdmitter {
    async fn admit(
        &self,
        tool_name: &str,
    ) -> Result<Option<BudgetWarning>, ah_manager_agent::ToolError> {
        match self.admit_turn().await {
            Ok(warning) => Ok(warning),
            Err(ServerError::BudgetExhausted(refusal)) => {
                Err(ah_manager_agent::ToolError::BudgetExhausted {
                    detail: format!("{tool_name}: {}", refusal.detail),
                })
            }
            Err(other) => Err(ah_manager_agent::ToolError::Internal {
                detail: other.to_string(),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// The budget report

/// One scope-window-unit of a campaign's spend status, as
/// `GET /api/v1/tasks/{taskId}/budget` reports it beyond the task-level
/// snapshot.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScopeStatus {
    /// The scope in its wire spelling (`role:<id>`, `org`, ...).
    pub(crate) scope: String,
    /// The window.
    pub(crate) window: String,
    /// The branch (session) a `per_branch` row is about; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_id: Option<String>,
    /// `usd` or `tokens`.
    pub(crate) unit: BudgetUnit,
    /// The cap, in the unit (dollars for `usd`).
    pub(crate) limit: f64,
    /// Committed spend, in the unit.
    pub(crate) spent: f64,
    /// Reservations of in-flight sub-sessions, in the unit.
    pub(crate) reserved: f64,
    /// `spent / limit` as a percentage.
    pub(crate) used_percent: f64,
    /// `ok`, `warning` (at or above `soft_warn_percent`) or `tripped` (at or
    /// above `hard_limit_percent`).
    pub(crate) status: &'static str,
}

/// Prompt-cache efficiency across a campaign's requests.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheEfficiency {
    /// Input read from the prompt cache.
    pub(crate) cache_read_tokens: u64,
    /// Input written to the prompt cache.
    pub(crate) cache_write_tokens: u64,
    /// Input billed at the base rate.
    pub(crate) uncached_input_tokens: u64,
    /// `cache_read / (cache_read + cache_write + uncached_input)`; `None` when
    /// the campaign has no input yet.
    pub(crate) hit_ratio: Option<f64>,
}

/// The body of `GET /api/v1/tasks/{taskId}/budget`: the task-level snapshot
/// plus the hierarchical scope status, the active soft warning and cache
/// efficiency.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskBudgetReport {
    #[serde(flatten)]
    pub(crate) budget: BudgetSnapshot,
    pub(crate) scopes: Vec<ScopeStatus>,
    /// The soft warning in effect, or `null`.
    pub(crate) warning: Option<BudgetWarning>,
    pub(crate) cache: CacheEfficiency,
}

/// One status row per configured unit of `limit`, from its committed row and
/// the amounts reserved against it.
fn status_rows(
    limit: &SpendLimit,
    committed: Option<&ScopeSpend>,
    (reserved_usd, reserved_tokens): (u64, u64),
    session_id: Option<&str>,
) -> Vec<ScopeStatus> {
    let spent_usd = committed.map_or(0, |row| row.spent_microdollars);
    let spent_tokens = committed.map_or(0, |row| row.spent_tokens);
    let mut rows = Vec::new();
    for (unit, cap, spent, reserved, scale) in [
        (
            BudgetUnit::Usd,
            limit.usd_microdollars,
            spent_usd,
            reserved_usd,
            1_000_000.0_f64,
        ),
        (
            BudgetUnit::Tokens,
            limit.tokens,
            spent_tokens,
            reserved_tokens,
            1.0,
        ),
    ] {
        let Some(cap) = cap else { continue };
        let used = if cap == 0 {
            f64::INFINITY
        } else {
            spent as f64 * 100.0 / cap as f64
        };
        let status = if u128::from(spent) * 100
            >= u128::from(cap) * u128::from(limit.hard_limit_percent)
        {
            "tripped"
        } else if u128::from(spent) * 100 >= u128::from(cap) * u128::from(limit.soft_warn_percent) {
            "warning"
        } else {
            "ok"
        };
        rows.push(ScopeStatus {
            scope: scope_name(limit.scope_kind, &limit.scope_id),
            window: limit.window.as_str().to_string(),
            session_id: session_id.map(str::to_string),
            unit,
            limit: cap as f64 / scale,
            spent: spent as f64 / scale,
            reserved: reserved as f64 / scale,
            used_percent: used,
            status,
        });
    }
    rows
}

/// Build the report for the campaign `target` from its own sessions' facts
/// (`facts`), the organization's in-flight work and the ledger.
///
/// The scope rows cover the organization, the campaign, the department and
/// every role the campaign's sessions run as, and a `per_branch` row for each
/// of the campaign's in-flight sub-sessions. The warning is the most used
/// scope-window in its soft band, branches included.
pub(crate) async fn task_budget_report(
    state: &AppState,
    target: &DispatchTarget,
    facts: Vec<SessionFacts>,
    in_flight: &[InFlight],
    snapshot: BudgetSnapshot,
) -> ServerResult<TaskBudgetReport> {
    let mut roles: Vec<String> = facts.iter().map(|fact| fact.role.clone()).collect();
    roles.sort();
    roles.dedup();
    let caps = scope_caps(state, target, &roles).await?;
    let reserved = reservation_rows(target, in_flight);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let read_failed = |error: ah_local_db::Error| {
        ServerError::Internal(format!("reading the spend ledger: {error}"))
    };

    let gate = gate_for(
        &caps,
        caps.limits.clone(),
        state,
        target,
        "",
        &new_branch_id(),
    )?;
    let committed = gate.committed_by_limit(now_ms).await.map_err(read_failed)?;
    // The ceilings as they stand: each raised by its window's approved
    // top-ups (M5), as the gates weigh them.
    let effective = gate.effective_limits(now_ms).await.map_err(read_failed)?;
    let row_of = |rows: &[ScopeSpend], limit: &SpendLimit| -> Option<ScopeSpend> {
        rows.iter()
            .find(|row| {
                row.scope_kind == limit.scope_kind
                    && row.scope_id == limit.scope_id
                    && row.window == limit.window
            })
            .cloned()
    };
    let mut scopes = Vec::new();
    for limit in &effective {
        let held = row_of(&reserved, limit)
            .map_or((0, 0), |row| (row.spent_microdollars, row.spent_tokens));
        scopes.extend(status_rows(
            limit,
            row_of(&committed, limit).as_ref(),
            held,
            None,
        ));
    }

    // The warning is the most used scope-window in its soft band: of the
    // campaign's and higher scopes, and of each in-flight branch below.
    let mut warnings: Vec<BudgetWarning> =
        ah_spend_gate::active_warning(&effective, &committed).into_iter().collect();

    // Every in-flight branch of the campaign against its `per_branch` caps:
    // what it has committed, and what it still holds of its reservation.
    for session in in_flight.iter().filter(|session| session.campaign == target.campaign) {
        let limits = caps.branch_limits(&session.facts.role, &session.facts.id);
        if limits.is_empty() {
            continue;
        }
        let branch_gate = gate_for(
            &caps,
            limits.clone(),
            state,
            target,
            &session.facts.role,
            &session.facts.id,
        )?;
        let branch_committed = branch_gate.committed_by_limit(now_ms).await.map_err(read_failed)?;
        let limits = branch_gate.effective_limits(now_ms).await.map_err(read_failed)?;
        let held = held_by(&session.facts);
        for limit in &limits {
            scopes.extend(status_rows(
                limit,
                row_of(&branch_committed, limit).as_ref(),
                held,
                Some(&session.facts.id),
            ));
        }
        // A role's or department's `per_branch` row names the scope, not the
        // branch, so each branch's rows are read against its own limits only.
        warnings.extend(ah_spend_gate::active_warning(&limits, &branch_committed));
    }

    let warning = warnings.into_iter().max_by(|a, b| a.used_percent.total_cmp(&b.used_percent));
    let cache = {
        let total = facts.iter().fold(UsageBreakdown::default(), |mut acc, fact| {
            acc.uncached_input += fact.cache.uncached_input;
            acc.cache_read += fact.cache.cache_read;
            acc.cache_write_5m += fact.cache.cache_write_5m;
            acc.cache_write_1h += fact.cache.cache_write_1h;
            acc.cache_write_default += fact.cache.cache_write_default;
            acc
        });
        let cache_write = total.cache_write_5m + total.cache_write_1h + total.cache_write_default;
        let denominator = total.cache_read + cache_write + total.uncached_input;
        CacheEfficiency {
            cache_read_tokens: total.cache_read,
            cache_write_tokens: cache_write,
            uncached_input_tokens: total.uncached_input,
            hit_ratio: (denominator > 0).then(|| total.cache_read as f64 / denominator as f64),
        }
    };

    Ok(TaskBudgetReport {
        budget: snapshot,
        scopes,
        warning,
        cache,
    })
}

#[cfg(test)]
mod tests {
    //! Reservation and limit arithmetic over hand-built facts, and the
    //! Manager's own budget admitted against the server's real store (a
    //! SQLite file under a temporary `AH_HOME`). Nothing is mocked.

    use super::*;

    fn in_flight(id: &str, role: &str, campaign: &str, department: Option<&str>) -> InFlight {
        InFlight {
            facts: SessionFacts {
                id: id.to_string(),
                role: role.to_string(),
                model: "claude-sonnet-5-5".to_string(),
                terminal: false,
                tokens_spent: 20_000,
                usd_spent_micro: 0,
                cache: UsageBreakdown::default(),
            },
            campaign: Some(campaign.to_string()),
            department: department.map(str::to_string),
        }
    }

    fn tokens_of(
        rows: &[ScopeSpend],
        kind: SpendScopeKind,
        id: &str,
        window: SpendWindowKind,
    ) -> u64 {
        rows.iter()
            .filter(|row| row.scope_kind == kind && row.scope_id == id && row.window == window)
            .map(|row| row.spent_tokens)
            .sum()
    }

    /// The task's own ceiling caps its `campaign` row: a token ceiling trips
    /// once the spend reaches `total` (the smallest whole number of tokens at
    /// or above it), a USD ceiling at its rounded microdollars, both at a
    /// 100% hard threshold, warning at the organization's threshold. An
    /// uncapped task sets no limit.
    #[test]
    fn the_task_ceiling_caps_the_campaign_row_at_its_total() {
        let ceiling = |unit, total| budget::BudgetCeiling { unit, total };
        let tokens =
            task_ceiling_limit("task-a", &ceiling(BudgetUnit::Tokens, Some(600_000.5)), 75)
                .expect("a token ceiling is a limit");
        assert_eq!(
            (
                tokens.scope_kind,
                tokens.scope_id.as_str(),
                tokens.window,
                tokens.tokens,
                tokens.usd_microdollars,
                tokens.soft_warn_percent,
                tokens.hard_limit_percent,
            ),
            (
                SpendScopeKind::Campaign,
                "task-a",
                SpendWindowKind::PerCampaign,
                Some(600_001),
                None,
                75,
                100,
            )
        );
        let exact = task_ceiling_limit("task-a", &ceiling(BudgetUnit::Tokens, Some(600_000.0)), 80)
            .expect("a token ceiling is a limit");
        assert_eq!(exact.tokens, Some(600_000));
        let usd = task_ceiling_limit("task-a", &ceiling(BudgetUnit::Usd, Some(0.1)), 80)
            .expect("a usd ceiling is a limit");
        assert_eq!((usd.usd_microdollars, usd.tokens), (Some(100_000), None));
        assert!(task_ceiling_limit("task-a", &ceiling(BudgetUnit::Tokens, None), 80).is_none());
    }

    fn ceilings(
        daily_usd: Option<u64>,
        monthly_usd: Option<u64>,
        soft: Option<u8>,
    ) -> SpendCeilings {
        SpendCeilings {
            daily: WindowCeiling {
                usd_microdollars: daily_usd,
                tokens: None,
            },
            monthly: WindowCeiling {
                usd_microdollars: monthly_usd,
                tokens: None,
            },
            soft_warn_percent: soft,
            ..SpendCeilings::default()
        }
    }

    fn usd_of(limits: &[SpendLimit], window: SpendWindowKind) -> Option<u64> {
        limits
            .iter()
            .find(|limit| limit.window == window)
            .and_then(|limit| limit.usd_microdollars)
    }

    /// q9: with no `[spend.manager_own]` the user's budget is $5.00 a day and
    /// $50.00 a month, with no weekly or token cap, no campaign or branch
    /// window, keyed by the user, at the organization's thresholds.
    ///
    /// Fails if the defaults are not applied (the budget is then uncapped),
    /// or are keyed by anything but the user.
    #[test]
    fn the_managers_own_budget_defaults_to_five_dollars_a_day_and_fifty_a_month() {
        let limits = manager_own_limits("user-1", &[], 80, 100);
        assert_eq!(usd_of(&limits, SpendWindowKind::Daily), Some(5_000_000));
        assert_eq!(usd_of(&limits, SpendWindowKind::Monthly), Some(50_000_000));
        assert_eq!(usd_of(&limits, SpendWindowKind::Weekly), None);
        assert_eq!(limits.len(), 2, "{limits:?}");
        for limit in &limits {
            assert_eq!(limit.scope_kind, SpendScopeKind::ManagerOwn);
            assert_eq!(limit.scope_id, "user-1");
            assert_eq!(limit.tokens, None);
            assert_eq!(
                (limit.soft_warn_percent, limit.hard_limit_percent),
                (80, 100)
            );
        }
    }

    /// A layer that sets a cap replaces the default, looser or tighter; across
    /// layers the tightest cap and warning threshold win, and a window no
    /// layer sets keeps its default.
    #[test]
    fn a_configured_cap_replaces_the_default_and_the_tightest_layer_wins() {
        let looser =
            manager_own_limits("user-1", &[ceilings(Some(20_000_000), None, None)], 80, 100);
        assert_eq!(usd_of(&looser, SpendWindowKind::Daily), Some(20_000_000));
        assert_eq!(usd_of(&looser, SpendWindowKind::Monthly), Some(50_000_000));

        let layered = manager_own_limits(
            "user-1",
            &[
                ceilings(Some(8_000_000), Some(60_000_000), Some(90)),
                ceilings(Some(3_000_000), None, Some(70)),
            ],
            80,
            100,
        );
        assert_eq!(usd_of(&layered, SpendWindowKind::Daily), Some(3_000_000));
        assert_eq!(usd_of(&layered, SpendWindowKind::Monthly), Some(60_000_000));
        assert!(layered.iter().all(|limit| limit.soft_warn_percent == 70));
    }

    /// The start of the current UTC day, Unix milliseconds: the daily
    /// window a turn admitted now is weighed in.
    fn today_start_ms() -> i64 {
        chrono::Utc::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc()
            .timestamp_millis()
    }

    /// q9: a Manager turn that evaluates no session is admitted while its
    /// user's own budget has room and refused, `budget_exhausted` naming
    /// `manager-own:<user>`, once the day's spend is past the cap. That is
    /// the dispatch gate's rule for every Manager turn, which reserves no USD:
    /// a USD cap refuses it once committed spend has filled the cap
    /// (`specs/Spend-Circuit-Breakers.md` § "Boundary 2", item 1). Each user
    /// has their own budget: one user's spend does not refuse another's turn.
    ///
    /// Real store: the server's own database (a SQLite file under a temporary
    /// `AH_HOME`), its ledger seeded with the day's spend. Nothing is mocked.
    ///
    /// Fails if the admitter weighs no `manager-own` scope (the turn past the
    /// cap is admitted), or keys it by anything but the user (the other user
    /// is refused).
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_manager_turn_with_no_session_is_refused_past_its_users_cap() {
        let home = tempfile::tempdir().expect("a temporary AH_HOME");
        // Nextest runs each test in its own process, and this test is
        // `serial(env)`, so the variable reaches no other test.
        std::env::set_var("AH_HOME", home.path());
        let state = crate::dependencies::DefaultServerDependencies::new(
            crate::config::ServerConfig::default(),
        )
        .await
        .expect("the server's dependencies")
        .into_state();
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        let day = today_start_ms();
        let seed = |user: &str, spent: u64| {
            format!(
                "INSERT INTO spend_window_rollups \
                 (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms, \
                  spent_microdollars, spent_tokens) \
                 VALUES ('{org}', 'manager-own', '{user}', 'daily', '', {day}, {spent}, 0)"
            )
        };
        for (user, spent) in [("user-under", 4_000_000), ("user-past", 5_000_001)] {
            sqlx::query(&seed(user, spent))
                .execute(state.db.pool())
                .await
                .expect("seed the day's spend");
        }
        let admit = |user: &str| {
            ManagerOwnTurnAdmitter::new(state.clone(), tenant.clone(), user.to_string())
        };

        admit("user-under")
            .admit_turn()
            .await
            .expect("a turn under the user's cap is admitted");
        admit("user-fresh")
            .admit_turn()
            .await
            .expect("another user's spend does not refuse this user");
        match admit("user-past").admit_turn().await {
            Err(ServerError::BudgetExhausted(refusal)) => {
                let named = format!("{:?} {}", refusal.scope, refusal.detail);
                assert!(named.contains("manager-own:user-past"), "{named}");
            }
            other => panic!("a turn past the user's cap is refused budget_exhausted: {other:?}"),
        }
    }

    #[test]
    fn another_campaigns_work_holds_shared_windows_but_not_this_campaigns_own() {
        let target = DispatchTarget {
            org_id: "org".to_string(),
            team_id: None,
            department: Some("platform".to_string()),
            campaign: Some("task-a".to_string()),
            workspace_uid: None,
            manager_own_user: None,
        };
        let rows = reservation_rows(
            &target,
            &[
                in_flight("a1", "implementation", "task-a", Some("platform")),
                in_flight("b1", "implementation", "task-b", Some("platform")),
            ],
        );
        // 120,000 estimate less 20,000 spent, per session.
        let each = 100_000;
        assert_eq!(
            tokens_of(&rows, SpendScopeKind::Org, "org", SpendWindowKind::Daily),
            2 * each
        );
        assert_eq!(
            tokens_of(
                &rows,
                SpendScopeKind::Role,
                "implementation",
                SpendWindowKind::Daily
            ),
            2 * each
        );
        assert_eq!(
            tokens_of(
                &rows,
                SpendScopeKind::Department,
                "platform",
                SpendWindowKind::Monthly
            ),
            2 * each
        );
        // `per_campaign` windows belong to one campaign.
        assert_eq!(
            tokens_of(
                &rows,
                SpendScopeKind::Campaign,
                "task-a",
                SpendWindowKind::PerCampaign
            ),
            each
        );
        assert_eq!(
            tokens_of(
                &rows,
                SpendScopeKind::Role,
                "implementation",
                SpendWindowKind::PerCampaign
            ),
            each
        );
        // Nothing is reserved against a branch.
        assert!(rows.iter().all(|row| row.window != SpendWindowKind::PerBranch));
    }
}
