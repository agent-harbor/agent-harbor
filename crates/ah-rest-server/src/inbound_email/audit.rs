// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dispatch records in the server's audit log (`audit_events`, the store
//! [`crate::security_audit`] writes to).
//!
//! Each recipient of an inbound message becomes one row:
//!
//! | Column       | Value                                                        |
//! | ------------ | ------------------------------------------------------------ |
//! | `event_type` | [`INBOUND_EMAIL_DISPATCH_EVENT`]                             |
//! | `path`       | `inbound-email:<purpose>` for a mailbox, else `inbound-email:<route>` |
//! | `operation`  | `dispatch`                                                   |
//! | `allowed`    | whether a handler took the message                           |
//! | `reason`     | the outcome code (`delivered`, a drop reason, `handler_failed`) |
//! | `details`    | the [`DispatchRecord`] as JSON                               |
//!
//! Rows are written under the default tenant: inbound mail is addressed to the
//! deployment, and a dropped message has no tenant to attribute it to.

use std::sync::Arc;

use async_trait::async_trait;

use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, Database, FsOperation, TenantContext,
};

use super::dispatch::{DispatchAudit, DispatchOutcome, DispatchRecord};

/// The `event_type` of dispatch records.
pub const INBOUND_EMAIL_DISPATCH_EVENT: &str = "inbound_email_dispatch";

/// Writes dispatch records to the audit log of `db`.
#[derive(Clone)]
pub struct DbDispatchAudit {
    db: Arc<Database>,
    tenant: TenantContext,
}

impl std::fmt::Debug for DbDispatchAudit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbDispatchAudit").finish_non_exhaustive()
    }
}

impl DbDispatchAudit {
    /// An audit sink over `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            tenant: TenantContext::default(),
        }
    }
}

#[async_trait]
impl DispatchAudit for DbDispatchAudit {
    async fn record(&self, record: &DispatchRecord) {
        let details = match serde_json::to_value(record) {
            Ok(details) => details,
            Err(err) => {
                tracing::warn!(error = %err, "inbound email: could not serialize a dispatch record");
                return;
            }
        };
        let subject = record.purpose.as_deref().unwrap_or(record.route);
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::Other(INBOUND_EMAIL_DISPATCH_EVENT.to_string()),
            path: format!("inbound-email:{subject}"),
            operation: FsOperation::Other("dispatch".to_string()),
            pid: 0,
            allowed: record.outcome == DispatchOutcome::Delivered,
            reason: Some(record.outcome.code().to_string()),
            details: Some(details),
        };
        // A lost audit row must not cost the message: dispatch has already
        // happened, and the dispatcher's log line carries the same facts.
        if let Err(err) = AuditEventStore::new(self.db.pool(), &self.tenant).create(&params).await {
            tracing::warn!(error = %err, nonce = %record.nonce, "inbound email: could not write a dispatch audit record");
        }
    }
}
