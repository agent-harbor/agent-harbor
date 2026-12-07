// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics rollup endpoint (Session-Analytics **M5**).
//!
//! Serves the rolled-up metric records the Analytics screen renders, at the
//! `session` / `project` / `global` aggregation tiers defined by
//! `specs/Session-Analytics.md`. The recorded per-session event streams
//! are replayed through the `ah_analytics` metric processor + activity model
//! (the M0/M1 foundation), rolled up via `ah_analytics::rollup`, then filtered
//! to the requested scope. The TUI and WebUI Analytics view-models derive the
//! rendered sections (halts, wait-time, context heatmap, models, tokens, …) from
//! these records, so both frontends compute the same series/heatmap buckets from
//! one wire shape.

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::handlers::sessions::session_snapshot_footprint;
use crate::state::AppState;
use ah_analytics::{
    AnalyticsStore, DeepResearchDerivation, GitThroughputDerivation, MetricProcessor,
    PreventedHaltsDerivation, ProjectMembership, Scope, SessionContext, ingest_session, roll_up,
};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    AnalyticsCounter, AnalyticsQuery, AnalyticsRollup, AnalyticsSample, AnalyticsScopeTier,
    FilterQuery, PreventedHaltLeafGroup, PreventedHaltLeafName, PreventedHaltLeafTable, Session,
    SessionSnapshotFootprint,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
};

fn tenant_id_string(tenant_ctx: &TenantContext) -> String {
    tenant_ctx.org_id().as_ref().to_string()
}

fn allow_unscoped_sessions(state: &AppState) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::SingleUser)
}

/// Build a [`SessionContext`] for the analytics processor from a stored session:
/// the (indexed) project id and the loop-driver role (persisted as a task label).
fn session_context(session: &Session) -> SessionContext {
    SessionContext {
        session_id: session.id.clone(),
        role: session.task.labels.get("role").cloned(),
        project_id: session.project_id.clone(),
        context_window_tokens: None,
    }
}

/// The set of sessions an analytics query rolls up, plus the target scope.
struct ScopeSelection {
    scope: Scope,
    sessions: Vec<Session>,
}

async fn select_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    query: &AnalyticsQuery,
) -> ServerResult<ScopeSelection> {
    let tenant = tenant_id_string(tenant_ctx);
    let allow_unscoped = allow_unscoped_sessions(state);
    match query.scope {
        AnalyticsScopeTier::Session => {
            let session_id = query.id.clone().ok_or_else(|| {
                ServerError::BadRequest("analytics session scope requires an id".to_string())
            })?;
            let session = state
                .session_store
                .get_session_for_tenant(&session_id, &tenant, allow_unscoped)
                .await?
                .ok_or_else(|| ServerError::SessionNotFound(session_id.clone()))?
                .session;
            Ok(ScopeSelection {
                scope: Scope::Session(session_id),
                sessions: vec![session],
            })
        }
        AnalyticsScopeTier::Project => {
            let project_id = query.id.clone().ok_or_else(|| {
                ServerError::BadRequest("analytics project scope requires an id".to_string())
            })?;
            let filters = FilterQuery {
                project_id: Some(project_id.clone()),
                ..FilterQuery::default()
            };
            let sessions = state
                .session_store
                .list_sessions_for_tenant(&filters, &tenant, allow_unscoped)
                .await?;
            Ok(ScopeSelection {
                scope: Scope::Project(project_id),
                sessions,
            })
        }
        AnalyticsScopeTier::Global => {
            let sessions = state
                .session_store
                .list_sessions_for_tenant(&FilterQuery::default(), &tenant, allow_unscoped)
                .await?;
            Ok(ScopeSelection {
                scope: Scope::Global,
                sessions,
            })
        }
    }
}

/// `GET /api/v1/analytics` — rolled-up metric records at the requested scope.
pub async fn get_analytics(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<AnalyticsQuery>,
) -> ServerResult<Json<AnalyticsRollup>> {
    let selection = select_sessions(&state, &tenant_ctx, &query).await?;

    // Replay every in-scope session's recorded events into a session-tier store,
    // recording project membership so the rollup can group by project. The
    // badge derivations (Public-Telemetry-Badges.md § "Analytics Store & Rollup
    // Extensions") count each session's attributed commits, lines, requests,
    // inventory and deep-research briefs at the session tier. This endpoint is
    // authenticated and tenant-scoped; the repository fingerprints in those
    // buckets are private data and never reach a public badge output.
    let processor = {
        let mut p = MetricProcessor::with_default_generic_derivations();
        p.register(Box::new(PreventedHaltsDerivation::new()));
        p.register(Box::new(GitThroughputDerivation::new()));
        p.register(Box::new(DeepResearchDerivation::new()));
        p
    };
    let mut session_store = AnalyticsStore::new();
    let mut membership = ProjectMembership::new();
    let mut footprint = SessionSnapshotFootprint::default();

    for session in &selection.sessions {
        let ctx = session_context(session);
        membership.insert(session.id.clone(), session.project_id.clone());
        let events = state.session_store.get_session_events(&session.id).await.unwrap_or_default();
        ingest_session(&processor, &ctx, &events, &mut session_store);

        // Aggregate the M2 snapshot footprint across the in-scope sessions.
        if let Ok(f) = session_snapshot_footprint(&state, &tenant_ctx, &session.id).await {
            footprint.snapshot_count += f.snapshot_count;
            footprint.total_nominal_bytes += f.total_nominal_bytes;
            footprint.total_reclaimable_bytes += f.total_reclaimable_bytes;
            footprint.reclaimable_reportable =
                footprint.reclaimable_reportable && f.reclaimable_reportable;
        }
    }
    // A footprint over zero sessions is trivially fully-reportable.
    if selection.sessions.is_empty() {
        footprint.reclaimable_reportable = true;
    }

    let rolled = roll_up(&session_store, &membership);

    // Project the records at the requested scope onto the wire shape.
    let counters: Vec<AnalyticsCounter> = rolled
        .counters()
        .filter(|c| c.scope == selection.scope)
        .map(|c| AnalyticsCounter {
            metric: c.metric.sql_key().to_string(),
            bucket: c.bucket.clone(),
            value: c.value,
        })
        .collect();
    let samples: Vec<AnalyticsSample> = rolled
        .samples()
        .filter(|s| s.scope == selection.scope)
        .map(|s| AnalyticsSample {
            metric: s.metric.sql_key().to_string(),
            bucket: s.bucket.clone(),
            timestamp: s.timestamp,
            value: s.value,
        })
        .collect();

    Ok(Json(AnalyticsRollup {
        scope: query.scope,
        scope_id: selection.scope.identifier().to_string(),
        counters,
        samples,
        snapshot_footprint: footprint,
    }))
}

/// The prevented-halt leaf table as `GET
/// /api/v1/analytics/prevented-halt-leaves` serves it: every leaf of
/// [`ah_analytics::prevented_halts::leaf::LEAVES`] in its order, and every
/// group of [`ah_analytics::prevented_halts::leaf::GROUPS`] with its note
/// (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their names").
///
/// This copies the one table in code onto the wire and adds nothing: the
/// WebUI renders a leaf's name only from this answer, so it shows what the TUI
/// shows. Public so the cross-surface fixture the WebUI tests read is written
/// from exactly what the server serves.
pub fn prevented_halt_leaf_table() -> PreventedHaltLeafTable {
    use ah_analytics::prevented_halts::leaf;
    PreventedHaltLeafTable {
        leaves: leaf::LEAVES
            .iter()
            .map(|l| PreventedHaltLeafName {
                key: l.key.to_string(),
                name: l.name.to_string(),
                group: l.group.to_string(),
            })
            .collect(),
        groups: leaf::GROUPS
            .iter()
            .map(|g| PreventedHaltLeafGroup {
                key: g.key.to_string(),
                name: g.name.to_string(),
                note: g.note.map(str::to_string),
            })
            .collect(),
    }
}

/// `GET /api/v1/analytics/prevented-halt-leaves` — the leaf names, from the
/// one table in code ([`prevented_halt_leaf_table`]). The same for every
/// caller: it names causes, and carries no session's data.
pub async fn get_prevented_halt_leaves() -> Json<PreventedHaltLeafTable> {
    Json(prevented_halt_leaf_table())
}
