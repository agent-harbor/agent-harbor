// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AMPA v1.1 E.2: `GET /api/v1/chat-installs/{install_id}/placement-info`
//!
//! Returns the [`InstallPlacement`] result for the given install id:
//! resolves the bound adapter manifest's
//! `capabilities.required_executor_features`, runs the
//! [`ExecutorPlacementMatcher`] against the live `executor_features`
//! table, and returns the typed result.
//!
//! Response codes:
//!
//! * `200 OK` — placement is satisfiable.  Body: full
//!   [`InstallPlacement`] with `candidates` populated.  The
//!   `unmet_report` is still included so the operator UI can show
//!   "near-miss" executors (the ones that failed one specific
//!   constraint).
//! * `200 OK` — install exists but has no required features (the
//!   v1 default for in-tree adapters that ship no AMPA manifest).
//!   `manifest_registered: false`, `required_features: []`,
//!   `candidates` reflects the identity-filter pass through the
//!   matcher.
//! * `404 Not Found` — install id does not resolve to a row in
//!   `chat_org_installs`.  Body: `{ "error":
//!   "install_not_found", "install_id": <id> }`.
//! * `422 Unprocessable Entity` — install exists AND has required
//!   features AND no executor satisfies them.  Body: full
//!   [`InstallPlacement`] with `candidates: []` plus a populated
//!   `unmet_report` so the operator can see why.  We return 422
//!   (not 404) because the install resource itself is fine — the
//!   problem is unsatisfiable constraints, which is semantically a
//!   "request is well-formed but cannot be processed".  See the
//!   module docs in [`crate::handlers::executor_features`] for the
//!   parallel `placement-dryrun` mapping (which uses 404 because
//!   that endpoint has no install context).
//! * `500 Internal Server Error` — DB-level failure.

use std::sync::Arc;

use ah_ampa_placement::{
    InstallChannelLookup, InstallPlacement, InstallPlacementError, InstallPlacementService,
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::IntoResponse,
};

use crate::state::AppState;

/// Adapter from the existing [`ChatOrgInstallStore`] (from
/// `ah-bot-manager`) onto the
/// [`InstallChannelLookup`] trait that `ah-ampa-placement` consumes.
/// Kept inside the REST server because it imports the heavy
/// `ah-bot-manager` dep graph (Mailpit, IMAP, OAuth, DKIM); pulling
/// it into `ah-ampa-placement` would force every downstream crate
/// that wants the placement service to inherit those deps.
struct ChatOrgInstallChannelLookup {
    store: Arc<ah_bot_manager::ChatOrgInstallStore>,
    tenant_id: String,
}

#[async_trait::async_trait]
impl InstallChannelLookup for ChatOrgInstallChannelLookup {
    async fn lookup_channel_type(
        &self,
        install_id: i64,
    ) -> Result<Option<String>, InstallPlacementError> {
        match self.store.get_by_id(install_id).await {
            Ok(Some(install)) if install.tenant_id == self.tenant_id => {
                Ok(Some(install.channel_type))
            }
            Ok(Some(_)) => Ok(None),
            Ok(None) => Ok(None),
            Err(e) => Err(InstallPlacementError::ManifestLoad(format!(
                "chat_org_installs.get_by_id({}): {}",
                install_id, e
            ))),
        }
    }
}

/// `GET /api/v1/chat-installs/{install_id}/placement-info`
pub async fn get_install_placement_info(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(install_id): Path<i64>,
) -> impl IntoResponse {
    let lookup: Arc<dyn InstallChannelLookup> = Arc::new(ChatOrgInstallChannelLookup {
        store: Arc::clone(&state.chat_org_installs),
        tenant_id: tenant_ctx.tenant_id().as_str().to_string(),
    });
    let service =
        InstallPlacementService::new(state.ampa_manifest_store.clone(), lookup, state.db.pool());

    match service.evaluate(install_id).await {
        Ok(placement) => render_placement(placement),
        Err(InstallPlacementError::InstallNotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": "install_not_found",
                "install_id": install_id,
            })),
        )
            .into_response(),
        Err(e) => {
            tracing::warn!(error = %e, install_id, "placement-info evaluation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "placement_evaluation_failed",
                    "detail": e.to_string(),
                })),
            )
                .into_response()
        }
    }
}

fn render_placement(placement: InstallPlacement) -> axum::response::Response {
    // 200 OK when the placement is satisfiable OR when there are no
    // required features (manifest not registered → v1 default).
    // 422 Unprocessable Entity when the install has required
    // features but no executor satisfies them — the request is
    // well-formed but cannot be processed, which is the canonical
    // 422 meaning.
    let status = if placement.is_satisfiable() || placement.required_features.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (
        status,
        Json(serde_json::to_value(placement).expect("InstallPlacement serializes")),
    )
        .into_response()
}
