// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit trail for tenant-initiated portal mutations.
//!
//! This is the portal twin of [`crate::audit::record_admin_audit_event`], with
//! two deliberate differences:
//!
//! * The org comes from [`PortalActor::org_id`], so an event can only ever be
//!   written against the caller's own org.
//! * The resource path is namespaced `portal:…` rather than `admin:…`. That
//!   distinction is load-bearing: [`crate::usage::compute_usage_stats`] counts
//!   `api_access` events whose path is *not* `admin:%` as requests made **by**
//!   the tenant. A tenant creating a key through the portal really is a request
//!   by that tenant and should count against `max_requests_per_day`, whereas an
//!   operator creating one on their behalf should not.
//!
//! Only mutations are recorded. Recording reads too would make `requests_today`
//! tick up merely from opening the dashboard, which polls, and would drown the
//! security-relevant events.

use crate::audit::insert_audit_event_on;
use crate::portal::auth::PortalActor;
use crate::tenants::{AdminApiError, AdminApiState};
use ah_local_db::{AuditEventType, CreateAuditEventParams, FsOperation, TenantId};

/// Persist a redacted audit event for a portal mutation.
///
/// `extra_details` should carry only identifiers owned by the caller's own org.
/// Never pass secrets, hashes, or customer free-form text (ticket subjects and
/// descriptions in particular stay in `support_tickets`, not in the audit log).
pub async fn record_portal_audit_event(
    state: &AdminApiState,
    actor: &PortalActor,
    operation: &str,
    resource_path: String,
    extra_details: serde_json::Value,
) -> Result<(), AdminApiError> {
    let mut tx = state.begin_tenant_operation(actor.org_id()).await?;
    record_portal_audit_event_on(
        state,
        tx.as_mut(),
        actor,
        operation,
        resource_path,
        extra_details,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Transaction-aware portal audit writer used by mutation handlers.
pub(crate) async fn record_portal_audit_event_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    actor: &PortalActor,
    operation: &str,
    resource_path: String,
    extra_details: serde_json::Value,
) -> Result<(), AdminApiError> {
    TenantId::new(actor.org_id())?;

    let mut details = serde_json::Map::new();
    details.insert(
        "actor_credential_id".to_string(),
        serde_json::Value::String(actor.credential_id().to_string()),
    );
    details.insert(
        "operation".to_string(),
        serde_json::Value::String(operation.to_string()),
    );
    details.insert(
        "actor".to_string(),
        serde_json::Value::String("portal".to_string()),
    );

    if let serde_json::Value::Object(extra) = extra_details {
        details.extend(extra);
    }

    insert_audit_event_on(
        state,
        conn,
        actor.org_id(),
        &CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ApiAccess,
            path: resource_path,
            operation: FsOperation::Other(operation.to_string()),
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(serde_json::Value::Object(details)),
        },
    )
    .await?;

    Ok(())
}
