// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend circuit breaker of a workspace configured by a Workspace
//! Template (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit
//! Breaker", milestone M6).
//!
//! A template's `daily_spend_cap_usd` / `monthly_spend_cap_usd` options and
//! its `[org.spend]` envelope resolve to an
//! [`ah_org_context::CircuitBreakerPolicy`] (Workspace Templates M4). That
//! policy holds no ledger; this module supplies the spent-so-far it is
//! evaluated over, and adds no ledger, rollup or gate of its own:
//!
//! - **The policy** is resolved from the workspace's database configuration
//!   layers (organization, team, workspace), exactly as
//!   `GET /api/v1/workspaces/{id}/org-chart` resolves it, through
//!   [`ah_org_context::OrgContext::from_workspace_config`].
//! - **The spend** is the `daily` and `monthly` rollups of the `org` scope in
//!   `spend_window_rollups` (M2): the ledger keeps no workspace scope, so a
//!   workspace's breaker counts its organization's spend in those windows.
//! - **The ceiling in force** is the configured one plus the top-ups a
//!   `spend.approve` holder approved for the same `org` window
//!   (`spend_budget_overrides`, M5).
//! - **The gate** is the dispatch admission of M4
//!   ([`crate::spend_dispatch::admit_dispatch`]): it measures the breaker of
//!   the workspace the work runs for and asks
//!   [`ah_org_context::CircuitBreakerPolicy::admit_spend_proposal`] before
//!   the hierarchical caps are weighed. A tripped breaker refuses every
//!   dispatch; an armed one refuses work whose reservation, with the
//!   organization's in-flight reservations, would carry a window past its
//!   ceiling.
//! - **The record**: each measurement is offered to
//!   [`ah_local_db::WorkspaceBreakerStore::record`], which writes only a
//!   transition of a window epoch (`workspace_breaker_states`).
//! - **The page** (M7): a window found tripped pages the workspace's
//!   `spend.approve` escalation chain once per recorded trip
//!   ([`crate::workspace_breaker_escalation`]).
//! - **The org chart** (M8): `GET /api/v1/workspaces/{id}/org-chart` draws
//!   the breaker through the same [`measure`], so reading the chart records
//!   and pages exactly as a dispatch does, and adds each role's month
//!   ([`role_month_spend`]).
//!
//! Everything fails closed: a workspace that cannot be found, a configuration
//! that does not resolve and a ledger that cannot be read refuse the dispatch
//! rather than reading as `unlimited`. (The org chart, which admits nothing,
//! draws such a breaker as unread instead.)

use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
use ah_local_db::{
    SpendLedgerStore, SpendRollupKey, WorkspaceBreakerReading, WorkspaceBreakerState,
    WorkspaceBreakerStore, WorkspaceCatalog,
};
use ah_org_context::{
    BreakerWindow, CircuitBreakerPolicy, CircuitBreakerState, CircuitBreakerStatus, OrgContext,
    SpendBlock, SpendProposalDecision, SpentSoFar, WindowReading, usd_of_microdollars,
};
use ah_rest_api_contract::BudgetUnit;

use crate::budget::BudgetRefusal;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use crate::workspace_breaker_escalation::TripEscalation;

/// The two windows a workspace breaker has, in [`BreakerWindow`] order.
const WINDOWS: [(BreakerWindow, SpendWindowKind); 2] = [
    (BreakerWindow::Daily, SpendWindowKind::Daily),
    (BreakerWindow::Monthly, SpendWindowKind::Monthly),
];

/// One window's committed spend and approved top-ups, from the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct WindowLedger {
    /// The `org` scope's committed spend in the window, microdollars.
    pub(crate) spent_microdollars: u64,
    /// The USD top-ups approved for the same window, microdollars.
    pub(crate) top_ups_microdollars: u64,
    /// The window's start, Unix milliseconds (its epoch).
    pub(crate) window_start_ms: i64,
}

/// A workspace breaker measured from the ledger.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WorkspaceBreaker {
    /// The workspace (`ws_<ULID>`).
    pub(crate) workspace_uid: String,
    /// The applied template, when the configuration names one.
    pub(crate) template: Option<String>,
    /// The policy with the approved top-ups added: the ceilings in force.
    pub(crate) policy: CircuitBreakerPolicy,
    /// The `daily` window's ledger reading.
    pub(crate) daily: WindowLedger,
    /// The `monthly` window's ledger reading.
    pub(crate) monthly: WindowLedger,
    /// The committed spend the policy is evaluated over: the two windows'
    /// ledger totals. Admission weighs the same amounts.
    pub(crate) spent: SpentSoFar,
    /// The policy evaluated over [`Self::spent`].
    pub(crate) status: CircuitBreakerStatus,
}

impl WorkspaceBreaker {
    /// Evaluate `policy` (as configured) over the ledger readings: the
    /// ceilings in force are the configured ones plus the windows' top-ups.
    pub(crate) fn evaluate(
        workspace_uid: &str,
        template: Option<String>,
        policy: &CircuitBreakerPolicy,
        daily: WindowLedger,
        monthly: WindowLedger,
    ) -> WorkspaceBreaker {
        let policy = policy.with_top_ups(
            usd_of_microdollars(daily.top_ups_microdollars),
            usd_of_microdollars(monthly.top_ups_microdollars),
        );
        let spent =
            SpentSoFar::from_microdollars(daily.spent_microdollars, monthly.spent_microdollars);
        let status = policy.evaluate(spent);
        WorkspaceBreaker {
            workspace_uid: workspace_uid.to_string(),
            template,
            policy,
            daily,
            monthly,
            spent,
            status,
        }
    }

    fn ledger(&self, window: BreakerWindow) -> WindowLedger {
        match window {
            BreakerWindow::Daily => self.daily,
            BreakerWindow::Monthly => self.monthly,
        }
    }

    fn reading(&self, window: BreakerWindow) -> &WindowReading {
        match window {
            BreakerWindow::Daily => &self.status.daily,
            BreakerWindow::Monthly => &self.status.monthly,
        }
    }

    /// The state of one window, as `workspace_breaker_states` records it.
    pub(crate) fn window_state(&self, window: BreakerWindow) -> WorkspaceBreakerState {
        let reading = self.reading(window);
        if reading.ceiling_usd.is_none() {
            WorkspaceBreakerState::Unlimited
        } else if reading.exhausted || self.status.invalid_observation {
            WorkspaceBreakerState::Tripped
        } else {
            WorkspaceBreakerState::Armed
        }
    }

    /// The recorded readings of both windows at `measured_at_ms`.
    pub(crate) fn readings(
        &self,
        org_id: &str,
        measured_at_ms: i64,
    ) -> Vec<WorkspaceBreakerReading> {
        WINDOWS
            .iter()
            .map(|(window, kind)| {
                let ledger = self.ledger(*window);
                WorkspaceBreakerReading {
                    org_id: org_id.to_string(),
                    workspace_uid: self.workspace_uid.clone(),
                    window_kind: *kind,
                    window_start_ms: ledger.window_start_ms,
                    state: self.window_state(*window),
                    ceiling_microdollars: self.reading(*window).ceiling_usd.map(microdollars_of),
                    spent_microdollars: ledger.spent_microdollars,
                    measured_at_ms,
                }
            })
            .collect()
    }

    /// Admit or refuse a dispatch of `required_microdollars` (its USD
    /// reservation; `None` when its model is unpriced) while the organization's
    /// in-flight reservations hold `reserved_microdollars` of the windows.
    ///
    /// A tripped breaker refuses everything, a zero reservation included. An
    /// armed one asks [`CircuitBreakerPolicy::admit_spend_proposal`] whether
    /// committed spend plus the reservations stays within every ceiling,
    /// counting an unpriced reservation (`None`, an ask or a model the price
    /// table does not price) as zero (the operator's decision of 2026-11-24,
    /// M6-4 (b)). An unlimited breaker admits everything.
    pub(crate) fn admit(
        &self,
        reserved_microdollars: u64,
        required_microdollars: Option<u64>,
    ) -> Result<(), Box<BudgetRefusal>> {
        match self.status.state {
            CircuitBreakerState::Unlimited => return Ok(()),
            CircuitBreakerState::Tripped => {
                let window = self.most_used(&self.status.tripped_windows);
                return Err(self.refusal(
                    window,
                    reserved_microdollars,
                    required_microdollars.unwrap_or(0),
                    "has reached its ceiling, so the breaker is tripped and no work is \
                     dispatched until the window rolls over or a spend.approve holder raises \
                     the ceiling",
                ));
            }
            CircuitBreakerState::Armed => {}
        }
        // Armed, work the price table cannot price counts as zero: it is
        // weighed with what is already committed and in flight, and admitted
        // when that fits. (The hierarchical `[spend]` caps still refuse it
        // under a USD cap, `unpriced_model_policy = "refuse"`.)
        let required = required_microdollars.unwrap_or(0);
        let proposed = usd_of_microdollars(reserved_microdollars.saturating_add(required));
        match self.policy.admit_spend_proposal(self.spent, proposed) {
            SpendProposalDecision::Admitted => Ok(()),
            SpendProposalDecision::Blocked(SpendBlock::WouldExceed { window, .. }) => Err(self
                .refusal(
                    window,
                    reserved_microdollars,
                    required,
                    "would be carried past its ceiling by this work and the work already \
                     admitted, so the breaker refuses it",
                )),
            // Neither can follow from an armed status and a finite amount, but
            // a refusal is the only safe answer if one does.
            SpendProposalDecision::Blocked(SpendBlock::Tripped { windows }) => Err(self.refusal(
                self.most_used(&windows),
                reserved_microdollars,
                required,
                "has reached its ceiling",
            )),
            SpendProposalDecision::Blocked(SpendBlock::InvalidAmount) => Err(self.refusal(
                BreakerWindow::Monthly,
                reserved_microdollars,
                required,
                "cannot weigh this work's amount",
            )),
        }
    }

    /// The most used of `windows` (the first on a tie); `Monthly` when none.
    fn most_used(&self, windows: &[BreakerWindow]) -> BreakerWindow {
        windows
            .iter()
            .copied()
            .fold(None::<(BreakerWindow, f64)>, |best, window| {
                let used = self.reading(window).used_percent.unwrap_or(0.0);
                match best {
                    Some((_, best_used)) if best_used >= used => best,
                    _ => Some((window, used)),
                }
            })
            .map_or(BreakerWindow::Monthly, |(window, _)| window)
    }

    /// The `budget_exhausted` refusal naming the `org` scope's `window`.
    fn refusal(
        &self,
        window: BreakerWindow,
        reserved_microdollars: u64,
        required_microdollars: u64,
        why: &str,
    ) -> Box<BudgetRefusal> {
        let reading = self.reading(window);
        let limit = reading.ceiling_usd.unwrap_or(0.0);
        let spent = reading.spent_usd;
        let reserved = usd_of_microdollars(reserved_microdollars);
        let required = usd_of_microdollars(required_microdollars);
        let remaining = limit - spent;
        let available = (remaining - reserved).max(0.0);
        let window_name = window_kind(window).as_str();
        let template = self
            .template
            .as_deref()
            .map(|name| format!(" (Workspace Template {name})"))
            .unwrap_or_default();
        Box::new(BudgetRefusal {
            error: "budget_exhausted",
            unit: BudgetUnit::Usd,
            remaining,
            reserved,
            available,
            required,
            detail: format!(
                "the circuit breaker of workspace {}{template}: the org {window_name} \
                 window ({spent} usd spent and {reserved} usd reserved of its {limit} usd \
                 ceiling) {why}. This dispatch needs {required} usd and was refused before \
                 it started; work already admitted keeps running.",
                self.workspace_uid
            ),
            scope: Some(ah_spend_gate::scope_name(SpendScopeKind::Org, "")),
            window: Some(window_name.to_string()),
            limit: Some(limit),
            spent: Some(spent),
        })
    }
}

/// The ledger window of a breaker window.
fn window_kind(window: BreakerWindow) -> SpendWindowKind {
    match window {
        BreakerWindow::Daily => SpendWindowKind::Daily,
        BreakerWindow::Monthly => SpendWindowKind::Monthly,
    }
}

/// USD as whole microdollars (a configured ceiling is a whole number of
/// cents at most, so rounding loses nothing).
pub(crate) fn microdollars_of(usd: f64) -> u64 {
    (usd * 1_000_000.0).round() as u64
}

/// What a workspace's configuration says about its breaker: the configured
/// policy, the applied template and who a trip pages.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceGovernance {
    /// The configured policy (no top-ups applied).
    pub(crate) policy: CircuitBreakerPolicy,
    /// The applied template, when the configuration names one.
    pub(crate) template: Option<String>,
    /// The `spend.approve` escalation chain a trip pages (M7).
    pub(crate) escalation: TripEscalation,
    /// The workspace's owning team, which selects the team database layer of
    /// the organization's `[spend]` policy (the trip escalation's timeout,
    /// `[spend] breaker_escalation_after_secs`, is resolved from it).
    pub(crate) team_id: Option<String>,
    /// The workspace's organization context when its configuration has an
    /// `[org]`, `None` for a workspace with none: whose `spend.approve`
    /// authority an approval of the breaker's window is checked against
    /// (`crate::workspace_breaker_approval`), the context whose chain a trip
    /// pages.
    pub(crate) org: Option<OrgContext>,
}

/// The workspace's configured breaker policy, applied template and trip
/// escalation, from its database configuration layers. A workspace this
/// organization does not have, or a configuration that does not resolve
/// (a `zero-human` workspace with no `spend.approve` or `default` chain, and
/// a workspace with a ceiling and nobody reachable on that chain, included),
/// is an error: the dispatch fails closed.
pub(crate) async fn workspace_policy(
    state: &AppState,
    org_id: &str,
    workspace_uid: &str,
) -> ServerResult<WorkspaceGovernance> {
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), org_id, workspace_uid).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let workspace = workspace.ok_or_else(|| {
        ServerError::Internal(format!(
            "workspace {workspace_uid} is not in the catalog, so its spend circuit breaker \
             cannot be read"
        ))
    })?;
    let selectors = crate::config::DbLayerSelectors {
        org_id,
        team_key: workspace.team_id.as_deref(),
        workspace_key: Some(&workspace.uid),
        repo_key: None,
    };
    let injected = crate::config::assemble_db_injected_layers(&state.db, &selectors)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "the configuration layers of workspace {workspace_uid} cannot be read, so its \
                 spend circuit breaker cannot be read: {error}"
            ))
        })?;
    // The merge and the organization's validation are synchronous and recurse
    // through the documents; the dispatch that measures the breaker already
    // runs deep in a request's stack, so they run on a blocking thread of
    // their own (`crate::config::merge_database_layers` is synchronous for
    // this reason).
    let uid = workspace_uid.to_string();
    let team_id = workspace.team_id.clone();
    tokio::task::spawn_blocking(move || {
        let resolved = crate::config::merge_database_layers(&injected).map_err(|error| {
            ServerError::Internal(format!(
                "the configuration of workspace {uid} does not resolve, so its spend circuit \
                 breaker cannot be read: {error}"
            ))
        })?;
        let ctx = OrgContext::from_workspace_config(&resolved.json).map_err(|error| {
            ServerError::Internal(format!(
                "the spend circuit breaker of workspace {uid} is misconfigured: {error}"
            ))
        })?;
        let has_org = resolved.json.get("org").is_some_and(|org| !org.is_null());
        Ok(WorkspaceGovernance {
            policy: ctx.circuit_breaker_policy().cloned().unwrap_or_default(),
            template: ctx.governance().and_then(|governance| governance.template.clone()),
            escalation: TripEscalation::of(&ctx),
            team_id,
            org: has_org.then_some(ctx),
        })
    })
    .await
    .map_err(|error| {
        ServerError::Internal(format!(
            "resolving the spend circuit breaker of workspace {workspace_uid} failed: {error}"
        ))
    })?
}

/// One `org` window's committed spend and approved top-ups at `now_ms`.
async fn window_ledger(
    ledger: &SpendLedgerStore<'_>,
    org_id: &str,
    window: SpendWindowKind,
    now_ms: i64,
) -> ServerResult<WindowLedger> {
    let key = SpendRollupKey {
        scope_kind: SpendScopeKind::Org,
        scope_id: org_id.to_string(),
        window_kind: window,
        window_id: String::new(),
        window_start_ms: window.window_start_ms(now_ms),
    };
    let unreadable = |error: ah_local_db::Error| {
        ServerError::Internal(format!("reading the spend ledger: {error}"))
    };
    let spent = ledger
        .rollup(org_id, &key)
        .await
        .map_err(unreadable)?
        .map_or(0, |rollup| rollup.spent_microdollars);
    let (top_ups, _tokens) = ledger.override_totals(org_id, &key).await.map_err(unreadable)?;
    Ok(WindowLedger {
        spent_microdollars: spent,
        top_ups_microdollars: top_ups,
        window_start_ms: key.window_start_ms,
    })
}

/// Each of `role_ids`' committed spend in the calendar month (UTC) of
/// `now_ms`, microdollars: the `role` scope's `monthly` rollup, read through
/// the ledger's own [`SpendLedgerStore::rollup`]. A role with no row spent
/// nothing and is reported as zero, because the ledger was read. What the
/// Org-Chart projection reports as `roles[].periodSpend`
/// (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker"
/// item 12).
pub(crate) async fn role_month_spend(
    state: &AppState,
    org_id: &str,
    role_ids: &[String],
    now_ms: i64,
) -> ServerResult<std::collections::BTreeMap<String, u64>> {
    let ledger = SpendLedgerStore::new(state.db.pool());
    let mut spent = std::collections::BTreeMap::new();
    for role in role_ids {
        let key = SpendRollupKey {
            scope_kind: SpendScopeKind::Role,
            scope_id: role.clone(),
            window_kind: SpendWindowKind::Monthly,
            window_id: String::new(),
            window_start_ms: SpendWindowKind::Monthly.window_start_ms(now_ms),
        };
        let total = ledger
            .rollup(org_id, &key)
            .await
            .map_err(|error| ServerError::Internal(format!("reading the spend ledger: {error}")))?
            .map_or(0, |rollup| rollup.spent_microdollars);
        spent.insert(role.clone(), total);
    }
    Ok(spent)
}

/// [`measure`], built and boxed by this synchronous call, so the measurement's
/// future lives on the heap rather than on the poll frame of the dispatch that
/// awaits it (a debug build's dispatch runs close to its 2 MiB thread stack,
/// issues/2026-11-19-a-debug-builds-task-creation-request-runs-within-8-kib-of-a-2-mib-stack.org).
pub(crate) fn measure_boxed<'a>(
    state: &'a AppState,
    org_id: &'a str,
    workspace_uid: &'a str,
    now_ms: i64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ServerResult<WorkspaceBreaker>> + Send + 'a>>
{
    Box::pin(measure(state, org_id, workspace_uid, now_ms))
}

/// Measure the breaker of `workspace_uid` from the ledger at `now_ms`, record
/// each window's transition, if this measurement is one, and page the
/// `spend.approve` chain for a tripped window whose recorded trip has no page
/// yet (`crate::workspace_breaker_escalation`, M7).
pub(crate) async fn measure(
    state: &AppState,
    org_id: &str,
    workspace_uid: &str,
    now_ms: i64,
) -> ServerResult<WorkspaceBreaker> {
    let WorkspaceGovernance {
        policy,
        template,
        escalation,
        team_id: _,
        org: _,
    } = workspace_policy(state, org_id, workspace_uid).await?;
    let ledger = SpendLedgerStore::new(state.db.pool());
    let daily = window_ledger(&ledger, org_id, SpendWindowKind::Daily, now_ms).await?;
    let monthly = window_ledger(&ledger, org_id, SpendWindowKind::Monthly, now_ms).await?;
    let breaker = WorkspaceBreaker::evaluate(workspace_uid, template, &policy, daily, monthly);

    let store = WorkspaceBreakerStore::new(state.db.pool());
    for reading in breaker.readings(org_id, now_ms) {
        let transitioned = store.record(&reading).await.map_err(|error| {
            ServerError::Internal(format!("recording the workspace breaker state: {error}"))
        })?;
        if transitioned {
            tracing::info!(
                org_id,
                workspace_uid,
                window = reading.window_kind.as_str(),
                window_start_ms = reading.window_start_ms,
                state = reading.state.as_str(),
                spent_microdollars = reading.spent_microdollars,
                ceiling_microdollars = ?reading.ceiling_microdollars,
                "workspace spend circuit breaker transition recorded"
            );
        }
        // The trip's page is keyed by the recorded transition, so the
        // measurement that recorded it pages, and any later one pages only if
        // that page was never stored (a crash between the two).
        crate::workspace_breaker_escalation::page_if_unpaged(
            state,
            &escalation,
            breaker.template.as_deref(),
            &reading,
            transitioned,
        )
        .await;
    }
    Ok(breaker)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_START: i64 = 1_794_009_600_000;
    const MONTH_START: i64 = 1_793_491_200_000;

    fn monthly_policy(ceiling_usd: f64) -> CircuitBreakerPolicy {
        CircuitBreakerPolicy {
            monthly_ceiling_usd: Some(ceiling_usd),
            ..Default::default()
        }
    }

    fn ledger(spent: u64, top_ups: u64, start: i64) -> WindowLedger {
        WindowLedger {
            spent_microdollars: spent,
            top_ups_microdollars: top_ups,
            window_start_ms: start,
        }
    }

    fn breaker(
        policy: &CircuitBreakerPolicy,
        daily: u64,
        monthly: u64,
        top_up: u64,
    ) -> WorkspaceBreaker {
        WorkspaceBreaker::evaluate(
            "ws_1",
            Some("solo-full-company".to_string()),
            policy,
            ledger(daily, 0, DAY_START),
            ledger(monthly, top_up, MONTH_START),
        )
    }

    /// The committed ledger total, not a constant, decides the state; the
    /// refusal of a tripped breaker names the `org` scope's window with its
    /// ceiling and spend.
    #[test]
    fn the_ledger_total_trips_the_breaker_and_refuses_every_dispatch() {
        let policy = monthly_policy(100.0);
        let armed = breaker(&policy, 0, 99_000_000, 0);
        assert_eq!(armed.status.state, CircuitBreakerState::Armed);
        assert_eq!(
            armed.window_state(BreakerWindow::Monthly),
            WorkspaceBreakerState::Armed
        );
        assert_eq!(
            armed.window_state(BreakerWindow::Daily),
            WorkspaceBreakerState::Unlimited
        );
        assert!(
            armed.admit(0, Some(1_000_000)).is_ok(),
            "exactly to the ceiling fits"
        );

        let tripped = breaker(&policy, 0, 100_000_000, 0);
        assert_eq!(tripped.status.state, CircuitBreakerState::Tripped);
        let refusal = tripped.admit(0, Some(0)).expect_err("a zero reservation is refused too");
        // M6-4 (b): tripped, unpriced work is refused like any other.
        assert!(
            tripped.admit(0, None).is_err(),
            "a tripped breaker refuses unpriced work"
        );
        assert_eq!(refusal.error, "budget_exhausted");
        assert_eq!(refusal.scope.as_deref(), Some("org"));
        assert_eq!(refusal.window.as_deref(), Some("monthly"));
        assert_eq!(refusal.limit, Some(100.0));
        assert_eq!(refusal.spent, Some(100.0));
        assert_eq!(refusal.unit, BudgetUnit::Usd);
        assert!(refusal.detail.contains("ws_1"), "{}", refusal.detail);
        assert!(
            refusal.detail.contains("solo-full-company"),
            "{}",
            refusal.detail
        );

        let readings = tripped.readings("org-1", 42);
        assert_eq!(readings.len(), 2);
        assert_eq!(readings[1].window_kind, SpendWindowKind::Monthly);
        assert_eq!(readings[1].state, WorkspaceBreakerState::Tripped);
        assert_eq!(readings[1].ceiling_microdollars, Some(100_000_000));
        assert_eq!(readings[1].spent_microdollars, 100_000_000);
        assert_eq!(readings[1].window_start_ms, MONTH_START);
        assert_eq!(readings[0].state, WorkspaceBreakerState::Unlimited);
        assert_eq!(readings[0].ceiling_microdollars, None);
    }

    /// While armed, a dispatch is weighed with the organization's in-flight
    /// reservations: one that would cross the ceiling is refused naming the
    /// window, one that fits is admitted. Unpriced work counts as zero
    /// (M6-4 (b), the operator's answer of 2026-11-24): it is admitted while
    /// the in-flight reservations fit, and refused when they alone cross a
    /// ceiling. (Round M6 refused every unpriced dispatch while armed.)
    #[test]
    fn an_armed_breaker_refuses_work_that_would_cross_its_ceiling() {
        let policy = CircuitBreakerPolicy {
            daily_ceiling_usd: Some(10.0),
            monthly_ceiling_usd: Some(100.0),
            ..Default::default()
        };
        let armed = breaker(&policy, 8_000_000, 50_000_000, 0);
        assert_eq!(armed.status.state, CircuitBreakerState::Armed);
        assert!(armed.admit(1_000_000, Some(1_000_000)).is_ok());
        let refusal = armed
            .admit(1_000_000, Some(1_000_001))
            .expect_err("8 + 1 + 1.000001 crosses the daily ceiling");
        assert_eq!(refusal.window.as_deref(), Some("daily"));
        assert_eq!(refusal.reserved, 1.0);
        assert_eq!(refusal.required, 1.000001);
        assert!(
            armed.admit(1_000_000, None).is_ok(),
            "unpriced work counts as zero"
        );
        let unpriced = armed
            .admit(2_000_001, None)
            .expect_err("8 + 2.000001 + 0 crosses the daily ceiling");
        assert_eq!(unpriced.window.as_deref(), Some("daily"));
        assert_eq!(unpriced.required, 0.0);
    }

    /// Negative control: a workspace with no ceiling is unlimited and admits
    /// anything, whatever the ledger holds, unpriced work included.
    #[test]
    fn an_unlimited_breaker_admits_everything() {
        let unlimited = breaker(
            &CircuitBreakerPolicy::default(),
            u64::MAX / 4,
            u64::MAX / 4,
            0,
        );
        assert_eq!(unlimited.status.state, CircuitBreakerState::Unlimited);
        assert!(unlimited.admit(u64::MAX / 4, None).is_ok());
        assert!(unlimited.admit(0, Some(u64::MAX / 4)).is_ok());
        assert!(
            unlimited
                .readings("org-1", 1)
                .iter()
                .all(|reading| reading.state == WorkspaceBreakerState::Unlimited)
        );
    }

    /// A top-up approved for the window raises the ceiling in force, which
    /// re-arms a tripped breaker.
    #[test]
    fn an_approved_top_up_raises_the_ceiling_in_force() {
        let policy = monthly_policy(100.0);
        let raised = breaker(&policy, 0, 100_000_000, 25_000_000);
        assert_eq!(raised.status.state, CircuitBreakerState::Armed);
        assert_eq!(raised.policy.monthly_ceiling_usd, Some(125.0));
        assert_eq!(
            raised.readings("org-1", 1)[1].ceiling_microdollars,
            Some(125_000_000)
        );
        assert!(raised.admit(0, Some(25_000_000)).is_ok());
        assert!(raised.admit(0, Some(25_000_001)).is_err());
    }
}
