// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase S.4 follow-on: synthetic-inbound REST surface.
//!
//! `POST /api/v1/delegated-agents/{agent_id}/inbound` -- the
//! scheduled-tasks subsystem (Phase S.4) calls this when the
//! scheduled fire's target spec is
//! [`ah_domain_types::scheduled_task::ScheduledTaskSpec::DelegatedAgentInbound`].
//! The endpoint accepts a synthetic inbound payload + the precomputed
//! scope_key (computed by the scheduler at task-creation time so the
//! scheduled wake-ups land on a stable session), drives the F.7
//! [`ah_delegated_agent_session::EngagementGateway`] (allowlist + filter +
//! F.13 rate quotas), and either creates or wakes the matching session.
//!
//! ## Why a dedicated route
//!
//! The regular event-driven inbound path (AMPA -> session) derives
//! scope_key from the inbound metadata.  Scheduled wake-ups don't have
//! that data -- the task author supplied an explicit scope_key when
//! they configured the schedule, so the route accepts it directly.
//! Engagement filters + quotas still run (the agent's allowlist may
//! still reject the synthetic inbound) so the security perimeter is
//! unchanged.
//!
//! ## Wiring
//!
//! - [`crate::server::Server`] mounts this route alongside the F.4
//!   sessions surface.
//! - The scheduled-task runner's in-process dispatcher
//!   ([`crate::scheduled_launch::AdmittingFireDispatcher`]) calls
//!   [`synthesize_inbound_for`] directly when the scheduler fires; an
//!   out-of-process runner's `ah_scheduled_tasks_runtime::RestFireDispatcher`
//!   POSTs here when the scheduler fires.

use std::sync::Arc;

use ah_delegated_agent_session::{
    EngagementDecision, EngagementGateway, EngagementRejectReason, InboundMetadata, QuotaGate,
    SessionLookupKey, StoreBackedAuditWriter, StoreBackedQuotaStore,
};
use ah_local_db::{DelegatedAgentsStore, TenantContext};
use axum::{
    Json,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::IntoResponse,
};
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
    tracing::warn!(error = %err, "delegated-agent-inbound store error");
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

/// Default value for [`SynthesizeInboundRequest::origin`].
fn default_origin() -> String {
    "scheduled_task".to_string()
}

// ---------------------------------------------------------------------
// Request + response bodies
// ---------------------------------------------------------------------

/// POST body for `/api/v1/delegated-agents/{id}/inbound`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SynthesizeInboundRequest {
    /// Stable session scope key supplied by the caller (typically the
    /// scheduled task's stored scope_key).  The handler does NOT
    /// recompute this from the synthetic payload -- the scheduler
    /// author has full control over which session the wake-up lands
    /// on.
    pub scope_key: String,
    /// Free-form inbound payload.  Two well-known top-level fields
    /// are honored when present:
    ///
    /// - `body` (string) -- threaded through the engagement filter's
    ///   keyword + language + classifier checks.
    /// - `author_id` (string) -- threaded through the engagement
    ///   filter's author-allowlist + reputation checks.
    ///
    /// Everything else is opaque to this endpoint.  The scheduler
    /// records the full payload on the
    /// `scheduled_task_runs.metadata_json` column for forensic
    /// inspection.
    pub inbound_payload: serde_json::Value,
    /// Recorded in audit + telemetry so an operator can distinguish
    /// scheduler-driven inbounds from any other future caller.
    /// Defaults to `"scheduled_task"`.
    #[serde(default = "default_origin")]
    pub origin: String,
}

/// Successful-acceptance shape for the inbound endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SynthesizeInboundResponse {
    /// The engagement gateway accepted the synthetic inbound; the
    /// `session_id` is either the newly-created session or the
    /// reused existing one (the caller can tell apart via the
    /// `created` flag).
    Accepted {
        /// The delegated-agent session id the inbound landed on.
        session_id: String,
        /// True when this call provisioned a fresh session row;
        /// false when an existing active session was reused.
        created: bool,
    },
    /// The engagement gateway rejected the inbound -- either the
    /// agent's filter rules blocked it, an allowlist rejected it, or
    /// the F.13 quota gate fired.  The session is NOT touched.
    Rejected {
        /// Stable reason tag (the engagement gateway's reason tag,
        /// e.g. `blocked_author`, `blocked_keyword`,
        /// `quota_exceeded`).
        reason: String,
        /// Optional structured detail for the operator.
        detail: Option<serde_json::Value>,
    },
}

// ---------------------------------------------------------------------
// POST /delegated-agents/{agent_id}/inbound
// ---------------------------------------------------------------------

/// `POST /api/v1/delegated-agents/{agent_id}/inbound`.
///
/// Accepts a synthetic inbound + scope_key and runs it through the
/// F.7 engagement gateway (and F.13 quota gate when wired).  On
/// accept, either creates or wakes the matching session. The body is
/// [`synthesize_inbound_for`], which the scheduled-task runner's
/// in-process dispatcher calls directly.
pub async fn synthesize_inbound(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Json(payload): Json<SynthesizeInboundRequest>,
) -> impl IntoResponse {
    match synthesize_inbound_for(&state, &tenant_ctx, &agent_id, &payload).await {
        Ok(Synthesized { response, created }) => {
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (status, Json(serde_json::to_value(response).unwrap())).into_response()
        }
        Err(SynthesizeInboundError::AgentNotFound) => not_found_for("delegated_agent", &agent_id),
        Err(SynthesizeInboundError::Store(error)) => db_error(error),
        Err(SynthesizeInboundError::RuntimeUnavailable) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "session_runtime_unavailable",
                "detail": "delegated-agent session runtime is not configured on this host",
            })),
        )
            .into_response(),
        Err(SynthesizeInboundError::Session(detail)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "session_error",
                "detail": detail,
            })),
        )
            .into_response(),
    }
}

/// A synthesized inbound's answer: the response body, and whether a
/// session was created (an accepted inbound that provisioned a fresh
/// session; `false` for a reused one and for a rejection).
#[derive(Debug, Clone)]
pub struct Synthesized {
    /// The response body.
    pub response: SynthesizeInboundResponse,
    /// Whether this inbound created its session.
    pub created: bool,
}

/// Why a synthetic inbound could not be handled at all. An engagement
/// rejection is not one of these: it is an answer
/// ([`SynthesizeInboundResponse::Rejected`]).
#[derive(Debug, thiserror::Error)]
pub enum SynthesizeInboundError {
    /// The agent does not exist in the tenant.
    #[error("delegated agent not found")]
    AgentNotFound,
    /// The delegated-agent store failed.
    #[error("delegated-agent store error: {0}")]
    Store(ah_local_db::Error),
    /// This host constructs no delegated-agent session runtime.
    #[error("delegated-agent session runtime is not configured on this host")]
    RuntimeUnavailable,
    /// The session could not be resolved or created.
    #[error("session resolve/create failed: {0}")]
    Session(String),
}

/// The body of `POST /api/v1/delegated-agents/{agent_id}/inbound`: run
/// the synthetic inbound through the engagement gateway and, when it is
/// accepted, resolve or create the agent's session for `scope_key`.
///
/// The scheduled-task runner's in-process dispatcher
/// (`crate::scheduled_launch::AdmittingFireDispatcher`) calls this
/// directly for a `delegated_agent_inbound` target, so a scheduled
/// wake-up reaches the same gateway and session path as the route,
/// without a loopback request.
pub async fn synthesize_inbound_for(
    state: &AppState,
    tenant_ctx: &TenantContext,
    agent_id: &str,
    payload: &SynthesizeInboundRequest,
) -> Result<Synthesized, SynthesizeInboundError> {
    // Verify the agent belongs to the requesting tenant.  Use the
    // returned `DelegatedAgent` snapshot for the engagement filter
    // (avoids a second round-trip through the store).
    let agent = store(state)
        .get_agent(agent_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(SynthesizeInboundError::Store)?
        .ok_or(SynthesizeInboundError::AgentNotFound)?;

    // Pull the well-known fields out of the synthetic payload so the
    // engagement filter can do its work.  Missing fields fall through
    // to empty strings: the filter's per-rule checks already handle
    // "no body / no author" gracefully (most checks are skipped when
    // their data is absent).
    let body_field = payload.inbound_payload.get("body").and_then(|v| v.as_str()).unwrap_or("");
    let author_field =
        payload.inbound_payload.get("author_id").and_then(|v| v.as_str()).unwrap_or("");

    let inbound_meta = InboundMetadata {
        body: body_field,
        author_id: author_field,
        author_reputation: None,
        author_age_days: None,
        author_followers: None,
        detected_language: None,
        spam_classifier_score: None,
    };

    // Engagement gateway: run the filter + quota chain BEFORE the
    // session manager so a rejection short-circuits before any
    // workspace materialization / sandbox provisioning happens.
    let pool_arc = Arc::new(state.db.pool().clone());
    let audit_writer = Arc::new(StoreBackedAuditWriter::new(pool_arc.clone()));
    // Always build a QuotaGate so the F.13 inbound-hour cap fires on
    // scheduled wake-ups too.  The optional cost-budget notifier is
    // wired in from AppState when present (defaults to the
    // durable-flag-only behavior otherwise).
    let quota_store = Arc::new(StoreBackedQuotaStore::new(pool_arc.clone()));
    let mut gate = QuotaGate::new(quota_store);
    if let Some(notifier) = state.cost_budget_notifier.clone() {
        gate = gate.with_cost_budget_notifier(notifier);
    }
    let gateway = EngagementGateway::new(agent.engagement_filter.clone(), audit_writer.clone())
        .with_quota_gate(Arc::new(gate));
    match gateway.accept(&agent, &inbound_meta).await {
        EngagementDecision::Reject(reason) => {
            tracing::info!(
                target: "ah_rest_server::delegated_agent_inbound",
                delegated_agent_id = %agent.id,
                org_id = %tenant_ctx.org_id().as_str(),
                scope_key = %payload.scope_key,
                origin = %payload.origin,
                reason = %reason.tag(),
                "scheduled-task inbound rejected by engagement gateway",
            );
            return Ok(Synthesized {
                response: SynthesizeInboundResponse::Rejected {
                    reason: reason.tag().to_string(),
                    detail: Some(engagement_reject_detail(&reason)),
                },
                created: false,
            });
        }
        EngagementDecision::Accept => {}
    }

    // Engagement accepted -- hand the inbound to the session manager
    // to resolve or create the session row.
    let Some(runtime) = state.delegated_agent_session_runtime.clone() else {
        tracing::warn!(
            target: "ah_rest_server::delegated_agent_inbound",
            delegated_agent_id = %agent.id,
            "delegated-agent session runtime unavailable; cannot synthesize inbound",
        );
        return Err(SynthesizeInboundError::RuntimeUnavailable);
    };
    let lookup = SessionLookupKey {
        delegated_agent_id: &agent.id,
        org_id: tenant_ctx.org_id().as_str(),
        scope_key: &payload.scope_key,
        // No ScopeKeyInputs needed -- the scope_key is supplied
        // directly so the manager doesn't need to recompute it.
        provision_inputs: None,
    };
    let outcome = runtime.get_or_create_session(&agent, lookup).await.map_err(|err| {
        tracing::warn!(
            target: "ah_rest_server::delegated_agent_inbound",
            error = %err,
            delegated_agent_id = %agent.id,
            "session resolve/create failed for scheduled inbound",
        );
        SynthesizeInboundError::Session(err.to_string())
    })?;

    Ok(Synthesized {
        response: SynthesizeInboundResponse::Accepted {
            session_id: outcome.session.id.clone(),
            created: outcome.created,
        },
        created: outcome.created,
    })
}

/// Render a structured detail blob for an engagement-reject reason.
/// Same shape as the audit payload so operators paging the run row's
/// JSON output don't have to translate between the two.
fn engagement_reject_detail(reason: &EngagementRejectReason) -> serde_json::Value {
    reason.audit_payload()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn synthesize_inbound_request_round_trips_through_json() {
        let req = SynthesizeInboundRequest {
            scope_key: "thread:mastodon:install-1:th-99".to_string(),
            inbound_payload: serde_json::json!({
                "body": "hello world",
                "author_id": "@scheduler",
            }),
            origin: "scheduled_task".to_string(),
        };
        let s = serde_json::to_string(&req).unwrap();
        let back: SynthesizeInboundRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(req.scope_key, back.scope_key);
        assert_eq!(req.origin, back.origin);
        assert_eq!(req.inbound_payload, back.inbound_payload);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn synthesize_inbound_request_origin_defaults_to_scheduled_task() {
        let s = r#"{"scope_key":"k","inbound_payload":{}}"#;
        let req: SynthesizeInboundRequest = serde_json::from_str(s).unwrap();
        assert_eq!(req.origin, "scheduled_task");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn synthesize_inbound_response_accepted_shape() {
        let body = SynthesizeInboundResponse::Accepted {
            session_id: "sess-1".to_string(),
            created: true,
        };
        let v = serde_json::to_value(body).unwrap();
        assert_eq!(v["outcome"], "accepted");
        assert_eq!(v["session_id"], "sess-1");
        assert_eq!(v["created"], true);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn synthesize_inbound_response_rejected_shape() {
        let body = SynthesizeInboundResponse::Rejected {
            reason: "blocked_keyword".to_string(),
            detail: Some(serde_json::json!({"reason": "blocked_keyword", "keyword": "x"})),
        };
        let v = serde_json::to_value(body).unwrap();
        assert_eq!(v["outcome"], "rejected");
        assert_eq!(v["reason"], "blocked_keyword");
    }
}
