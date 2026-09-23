// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authorization shared by integration revocation handlers.

use crate::{error::ServerError, state::AppState};
use ah_bot_manager::ChatOrgInstall;
use ah_local_db::TenantContext;

/// Resolve an installation only within the authenticated tenant and the route's
/// network. Check before using stored credentials or stopping a worker, not just
/// before the database mutation. Missing and inaccessible IDs look identical.
/// Installation tenant and network are immutable in the store.
pub(super) async fn require_install(
    state: &AppState,
    tenant: &TenantContext,
    network: &str,
    id: i64,
) -> Result<ChatOrgInstall, ServerError> {
    state
        .chat_org_installs
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.get_by_id: {e}")))?
        .filter(|install| {
            install.org_id == tenant.org_id().as_str() && install.channel_type == network
        })
        .ok_or_else(|| ServerError::NotFound("chat installation not found".to_string()))
}
