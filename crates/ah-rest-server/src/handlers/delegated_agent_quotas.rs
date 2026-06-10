// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated Agent Layer F.13 REST surface: rate quotas + cost budget.
//!
//! Six sub-endpoints surface the per-agent quota + cost state to the
//! operator:
//!
//! - `PUT  /api/v1/delegated-agents/{id}/rate-quotas`
//! - `PUT  /api/v1/delegated-agents/{id}/cost-budget`
//! - `GET  /api/v1/delegated-agents/{id}/quota-status`
//! - `GET  /api/v1/delegated-agents/{id}/cost-status`
//! - `GET  /api/v1/delegated-agents/{id}/health`
//! - `GET  /api/v1/delegated-agents/{id}/audit-log` (already wired in
//!   F.4 via the sessions handler; F.13 documents it as part of the
//!   quota observability surface).
//!
//! Tenant scoping mirrors the F.7/F.9 pattern: every handler verifies
//! the agent belongs to the requesting tenant via
//! [`DelegatedAgentsStore::get_agent`].  Cross-tenant ids surface as
//! `404 Not Found`.

use ah_delegated_agent_session::{BucketKind, day_bucket_key, hour_bucket_key, month_bucket_key};
use ah_local_db::{DelegatedAgentPatch, DelegatedAgentsStore, TenantContext};
use axum::{
    Json,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::AppState;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

fn store(state: &AppState) -> DelegatedAgentsStore<'_> {
    DelegatedAgentsStore::new(state.db.pool())
}

fn db_error(err: ah_local_db::Error) -> axum::response::Response {
    tracing::warn!(error = %err, "delegated-agent-quotas store error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "store_error",
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

fn not_found_for(kind: &str, id: &str) -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": format!("{kind}_not_found"),
            "id": id,
        })),
    )
        .into_response()
}

async fn require_agent_in_tenant(
    state: &AppState,
    tenant_ctx: &TenantContext,
    agent_id: &str,
) -> Result<ah_domain_types::delegated_agent::DelegatedAgent, axum::response::Response> {
    match store(state).get_agent(agent_id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(a)) => Ok(a),
        Ok(None) => Err(not_found_for("delegated_agent", agent_id)),
        Err(e) => Err(db_error(e)),
    }
}

// ---------------------------------------------------------------------
// PUT /delegated-agents/{id}/rate-quotas
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateRateQuotasBody {
    /// Hourly outbound cap.
    pub rate_outbound_per_hour: u32,
    /// Daily outbound cap.
    pub rate_outbound_per_day: u32,
    /// Per-target daily cap.
    pub rate_outbound_per_target_per_day: u32,
    /// Hourly inbound cap (the engagement gateway consults this).
    pub rate_inbound_per_hour: u32,
}

/// `PUT /api/v1/delegated-agents/{id}/rate-quotas`
pub async fn update_rate_quotas(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(body): Json<UpdateRateQuotasBody>,
) -> impl IntoResponse {
    if let Err(resp) = require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        return resp;
    }
    let patch = DelegatedAgentPatch {
        rate_outbound_per_hour: Some(body.rate_outbound_per_hour),
        rate_outbound_per_day: Some(body.rate_outbound_per_day),
        rate_outbound_per_target_per_day: Some(body.rate_outbound_per_target_per_day),
        rate_inbound_per_hour: Some(body.rate_inbound_per_hour),
        ..Default::default()
    };
    match store(&state)
        .update_agent(&agent_id, tenant_ctx.tenant_id().as_str(), &patch)
        .await
    {
        Ok(updated) => {
            (StatusCode::OK, Json(serde_json::to_value(updated).unwrap())).into_response()
        }
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// PUT /delegated-agents/{id}/cost-budget
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateCostBudgetBody {
    /// Monthly budget in USD.
    pub cost_budget_per_month_usd: f64,
    /// Optionally clear the persistent
    /// `paused_due_to_cost_budget` flag in the same call.  Default
    /// false leaves the existing value untouched.
    #[serde(default)]
    pub clear_paused_due_to_cost_budget: bool,
}

/// `PUT /api/v1/delegated-agents/{id}/cost-budget`
pub async fn update_cost_budget(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(body): Json<UpdateCostBudgetBody>,
) -> impl IntoResponse {
    if let Err(resp) = require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        return resp;
    }
    let patch = DelegatedAgentPatch {
        cost_budget_per_month_usd: Some(body.cost_budget_per_month_usd),
        ..Default::default()
    };
    let store = store(&state);
    if let Err(e) = store.update_agent(&agent_id, tenant_ctx.tenant_id().as_str(), &patch).await {
        return db_error(e);
    }
    if body.clear_paused_due_to_cost_budget {
        if let Err(e) = store
            .set_paused_due_to_cost_budget(&agent_id, tenant_ctx.tenant_id().as_str(), false)
            .await
        {
            return db_error(e);
        }
    }
    // Re-fetch so the response carries the latest pause flag.
    match store.get_agent(&agent_id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(a)) => (StatusCode::OK, Json(serde_json::to_value(a).unwrap())).into_response(),
        Ok(None) => not_found_for("delegated_agent", &agent_id),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{id}/quota-status
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct QuotaStatusBody {
    pub agent_id: String,
    pub tenant_id: String,
    /// Outbound hourly counter (current bucket).
    pub outbound_hour: QuotaBucket,
    /// Outbound daily counter (current bucket).
    pub outbound_day: QuotaBucket,
    /// Inbound hourly counter (current bucket).
    pub inbound_hour: QuotaBucket,
    /// Bucket-key sample for the current hour (so the operator can
    /// confirm the dispatcher is consulting the right grain).
    pub current_hour_bucket_key: String,
    /// Bucket-key sample for the current day.
    pub current_day_bucket_key: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaBucket {
    pub limit: u32,
    pub current: u64,
    pub headroom: u64,
}

/// `GET /api/v1/delegated-agents/{id}/quota-status`
pub async fn quota_status(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let agent = match require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let now = Utc::now();
    let hour_key = hour_bucket_key(now);
    let day_key = day_bucket_key(now);
    let store = store(&state);
    let tenant = tenant_ctx.tenant_id().as_str().to_string();
    let outbound_hour_current = match store
        .read_outbound_counter(&tenant, &agent_id, BucketKind::Hour.as_db_str(), &hour_key)
        .await
    {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let outbound_day_current = match store
        .read_outbound_counter(&tenant, &agent_id, BucketKind::Day.as_db_str(), &day_key)
        .await
    {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let inbound_hour_current = match store
        .read_outbound_counter(
            &tenant,
            &agent_id,
            BucketKind::InboundHour.as_db_str(),
            &hour_key,
        )
        .await
    {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let body = QuotaStatusBody {
        agent_id: agent_id.clone(),
        tenant_id: tenant.clone(),
        outbound_hour: QuotaBucket {
            limit: agent.rate_outbound_per_hour,
            current: outbound_hour_current,
            headroom: u64::from(agent.rate_outbound_per_hour).saturating_sub(outbound_hour_current),
        },
        outbound_day: QuotaBucket {
            limit: agent.rate_outbound_per_day,
            current: outbound_day_current,
            headroom: u64::from(agent.rate_outbound_per_day).saturating_sub(outbound_day_current),
        },
        inbound_hour: QuotaBucket {
            limit: agent.rate_inbound_per_hour,
            current: inbound_hour_current,
            headroom: u64::from(agent.rate_inbound_per_hour).saturating_sub(inbound_hour_current),
        },
        current_hour_bucket_key: hour_key,
        current_day_bucket_key: day_key,
    };
    (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{id}/cost-status
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct CostStatusBody {
    pub agent_id: String,
    pub tenant_id: String,
    pub period_month: String,
    pub budget_cents: i64,
    pub current_cents: i64,
    pub headroom_cents: i64,
    pub paused_due_to_cost_budget: bool,
}

/// `GET /api/v1/delegated-agents/{id}/cost-status`
pub async fn cost_status(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let agent = match require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let now = Utc::now();
    let period = month_bucket_key(now);
    let store = store(&state);
    let tenant = tenant_ctx.tenant_id().as_str();
    let current_cents = match store.read_cost_total_cents(tenant, &agent_id, &period).await {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let budget_cents = (agent.cost_budget_per_month_usd * 100.0).round() as i64;
    let body = CostStatusBody {
        agent_id: agent_id.clone(),
        tenant_id: tenant.to_string(),
        period_month: period,
        budget_cents,
        current_cents,
        headroom_cents: (budget_cents - current_cents).max(0),
        paused_due_to_cost_budget: agent.paused_due_to_cost_budget,
    };
    (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{id}/health
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct HealthBody {
    pub agent_id: String,
    pub status: String,
    pub paused_due_to_cost_budget: bool,
    pub quota: QuotaStatusBody,
    pub cost: CostStatusBody,
    /// Lightweight failure-rate signal: the count of rows in the
    /// last hour for the kinds we care about.  Surfaced as a
    /// breakdown so the operator can see e.g. quota_exceeded vs
    /// policy_violation at a glance.
    pub recent_failures: RecentFailures,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RecentFailures {
    pub policy_violation_last_hour: u64,
    pub quota_exceeded_last_hour: u64,
    pub engagement_reject_last_hour: u64,
}

/// `GET /api/v1/delegated-agents/{id}/health`
pub async fn health(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let agent = match require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let now = Utc::now();
    let hour_key = hour_bucket_key(now);
    let day_key = day_bucket_key(now);
    let period = month_bucket_key(now);
    let store = store(&state);
    let tenant = tenant_ctx.tenant_id().as_str();

    // Quota + cost reads.  Single-shot per counter; the dashboard
    // can poll for more granular grains via the dedicated endpoints.
    let outbound_hour_current = match store
        .read_outbound_counter(tenant, &agent_id, BucketKind::Hour.as_db_str(), &hour_key)
        .await
    {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let outbound_day_current = match store
        .read_outbound_counter(tenant, &agent_id, BucketKind::Day.as_db_str(), &day_key)
        .await
    {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let inbound_hour_current = match store
        .read_outbound_counter(
            tenant,
            &agent_id,
            BucketKind::InboundHour.as_db_str(),
            &hour_key,
        )
        .await
    {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let current_cents = match store.read_cost_total_cents(tenant, &agent_id, &period).await {
        Ok(c) => c,
        Err(e) => return db_error(e),
    };
    let budget_cents = (agent.cost_budget_per_month_usd * 100.0).round() as i64;

    // Recent failure-rate breakdown from the last hour.
    let since = now - chrono::Duration::hours(1);
    let mut recent = RecentFailures::default();
    for (kind, slot) in &mut [
        ("policy_violation", &mut recent.policy_violation_last_hour),
        ("quota_exceeded", &mut recent.quota_exceeded_last_hour),
        ("engagement_reject", &mut recent.engagement_reject_last_hour),
    ] {
        let filter = ah_local_db::AuditLogFilter {
            delegated_agent_id: agent_id.clone(),
            session_id: None,
            since: Some(since),
            until: None,
            kind: Some(kind.to_string()),
            limit: ah_local_db::AUDIT_LOG_MAX_LIMIT,
            page_cursor: None,
        };
        match store.list_audit_log(&filter).await {
            Ok(page) => **slot = page.entries.len() as u64,
            Err(e) => return db_error(e),
        }
    }

    let body = HealthBody {
        agent_id: agent_id.clone(),
        status: agent.status.as_db_str().to_string(),
        paused_due_to_cost_budget: agent.paused_due_to_cost_budget,
        quota: QuotaStatusBody {
            agent_id: agent_id.clone(),
            tenant_id: tenant.to_string(),
            outbound_hour: QuotaBucket {
                limit: agent.rate_outbound_per_hour,
                current: outbound_hour_current,
                headroom: u64::from(agent.rate_outbound_per_hour)
                    .saturating_sub(outbound_hour_current),
            },
            outbound_day: QuotaBucket {
                limit: agent.rate_outbound_per_day,
                current: outbound_day_current,
                headroom: u64::from(agent.rate_outbound_per_day)
                    .saturating_sub(outbound_day_current),
            },
            inbound_hour: QuotaBucket {
                limit: agent.rate_inbound_per_hour,
                current: inbound_hour_current,
                headroom: u64::from(agent.rate_inbound_per_hour)
                    .saturating_sub(inbound_hour_current),
            },
            current_hour_bucket_key: hour_key.clone(),
            current_day_bucket_key: day_key.clone(),
        },
        cost: CostStatusBody {
            agent_id: agent_id.clone(),
            tenant_id: tenant.to_string(),
            period_month: period,
            budget_cents,
            current_cents,
            headroom_cents: (budget_cents - current_cents).max(0),
            paused_due_to_cost_budget: agent.paused_due_to_cost_budget,
        },
        recent_failures: recent,
    };
    (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
}
