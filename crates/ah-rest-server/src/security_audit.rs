// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Security audit logging for multi-tenant access point.
//!
//! This module provides structured audit logging for security-relevant operations.
//! All audit events are persisted to the database and can be queried for security
//! reviews and incident investigation.
//!
//! # Event Types
//!
//! The following security events are logged:
//!
//! - **Authentication events**: Login attempts (success/failure), JWT validation
//! - **Authorization events**: Access denied to resources, tenant isolation violations
//! - **Rate limiting events**: Rate limit exceeded
//! - **Resource events**: Creation/deletion of security-relevant resources
//! - **Tenant events**: Tenant context switches
//!
//! # Usage
//!
//! ```ignore
//! use ah_rest_server::security_audit::{SecurityAuditLogger, SecurityEvent};
//!
//! let logger = SecurityAuditLogger::new(db.pool(), &tenant_ctx);
//!
//! // Log authentication failure
//! logger.log_auth_failure(
//!     "192.168.1.1",
//!     "Invalid JWT signature",
//!     None,
//! ).await?;
//!
//! // Log successful authentication
//! logger.log_auth_success(
//!     "192.168.1.1",
//!     "user-123",
//!     Some("JWT".to_string()),
//! ).await?;
//! ```
//!
//! # Security Model
//!
//! Audit logs are tenant-scoped to prevent cross-tenant information disclosure.
//! System-level events (like rate limiting before tenant identification) use
//! the default tenant context.

use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, Database, FsOperation, TenantContext,
};
use serde_json::json;

/// Security audit logger for recording security-relevant events.
///
/// This logger persists events to the audit_events table with appropriate
/// tenant scoping. All security events include:
/// - Timestamp
/// - Event type
/// - Client IP (when available)
/// - User/subject (when available)
/// - Details (structured JSON)
pub struct SecurityAuditLogger<'a> {
    store: AuditEventStore<'a>,
    tenant_ctx: &'a TenantContext,
}

impl<'a> SecurityAuditLogger<'a> {
    /// Create a new security audit logger.
    ///
    /// All events logged will be scoped to the provided tenant context.
    pub fn new(db: &'a Database, tenant_ctx: &'a TenantContext) -> Self {
        Self {
            store: AuditEventStore::new(db.pool(), tenant_ctx),
            tenant_ctx,
        }
    }

    /// Log a successful authentication event.
    ///
    /// # Arguments
    /// * `client_ip` - IP address of the client
    /// * `subject` - User ID or subject from the authentication (e.g., JWT sub claim)
    /// * `auth_method` - Authentication method used (e.g., "JWT", "ApiKey")
    pub async fn log_auth_success(
        &self,
        client_ip: &str,
        subject: &str,
        auth_method: Option<String>,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::AuthSuccess,
            path: format!("auth:{}", auth_method.as_deref().unwrap_or("unknown")),
            operation: FsOperation::Other("authenticate".to_string()),
            pid: 0, // Not applicable for auth events
            allowed: true,
            reason: None,
            details: Some(json!({
                "client_ip": client_ip,
                "subject": subject,
                "auth_method": auth_method,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        tracing::info!(
            event = "auth_success",
            client_ip = %client_ip,
            subject = %subject,
            org_id = %self.tenant_ctx.org_id(),
            "Authentication successful"
        );
        Ok(())
    }

    /// Log a failed authentication event.
    ///
    /// # Arguments
    /// * `client_ip` - IP address of the client
    /// * `reason` - Reason for the failure
    /// * `subject` - User ID or subject if available (e.g., from a failed JWT)
    pub async fn log_auth_failure(
        &self,
        client_ip: &str,
        reason: &str,
        subject: Option<&str>,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::AuthFailure,
            path: "auth:failure".to_string(),
            operation: FsOperation::Other("authenticate".to_string()),
            pid: 0,
            allowed: false,
            reason: Some(reason.to_string()),
            details: Some(json!({
                "client_ip": client_ip,
                "subject": subject,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        tracing::warn!(
            event = "auth_failure",
            client_ip = %client_ip,
            reason = %reason,
            subject = ?subject,
            "Authentication failed"
        );
        Ok(())
    }

    /// Log an authorization failure (access denied).
    ///
    /// # Arguments
    /// * `client_ip` - IP address of the client
    /// * `subject` - User ID making the request
    /// * `resource` - Resource that was denied access
    /// * `action` - Action that was attempted
    /// * `reason` - Reason for denial
    pub async fn log_authz_failure(
        &self,
        client_ip: &str,
        subject: &str,
        resource: &str,
        action: &str,
        reason: &str,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::AuthzFailure,
            path: resource.to_string(),
            operation: FsOperation::Other(action.to_string()),
            pid: 0,
            allowed: false,
            reason: Some(reason.to_string()),
            details: Some(json!({
                "client_ip": client_ip,
                "subject": subject,
                "action": action,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        tracing::warn!(
            event = "authz_failure",
            client_ip = %client_ip,
            subject = %subject,
            resource = %resource,
            action = %action,
            reason = %reason,
            "Authorization denied"
        );
        Ok(())
    }

    /// Log a rate limit exceeded event.
    ///
    /// # Arguments
    /// * `client_ip` - IP address of the client
    /// * `rate_limit_key` - The key used for rate limiting (tenant:id or ip:address)
    pub async fn log_rate_limit_exceeded(
        &self,
        client_ip: &str,
        rate_limit_key: &str,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::RateLimitExceeded,
            path: format!("rate_limit:{}", rate_limit_key),
            operation: FsOperation::Other("rate_check".to_string()),
            pid: 0,
            allowed: false,
            reason: Some("Rate limit exceeded".to_string()),
            details: Some(json!({
                "client_ip": client_ip,
                "rate_limit_key": rate_limit_key,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        tracing::warn!(
            event = "rate_limit_exceeded",
            client_ip = %client_ip,
            key = %rate_limit_key,
            "Rate limit exceeded"
        );
        Ok(())
    }

    /// Log a resource creation event.
    ///
    /// # Arguments
    /// * `resource_type` - Type of resource (e.g., "task", "session")
    /// * `resource_id` - ID of the created resource
    /// * `subject` - User who created the resource
    pub async fn log_resource_created(
        &self,
        resource_type: &str,
        resource_id: &str,
        subject: Option<&str>,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ResourceCreated,
            path: format!("{}:{}", resource_type, resource_id),
            operation: FsOperation::Create,
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(json!({
                "resource_type": resource_type,
                "resource_id": resource_id,
                "subject": subject,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        tracing::info!(
            event = "resource_created",
            resource_type = %resource_type,
            resource_id = %resource_id,
            subject = ?subject,
            "Resource created"
        );
        Ok(())
    }

    /// Log a resource deletion event.
    ///
    /// # Arguments
    /// * `resource_type` - Type of resource (e.g., "task", "session")
    /// * `resource_id` - ID of the deleted resource
    /// * `subject` - User who deleted the resource
    pub async fn log_resource_deleted(
        &self,
        resource_type: &str,
        resource_id: &str,
        subject: Option<&str>,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ResourceDeleted,
            path: format!("{}:{}", resource_type, resource_id),
            operation: FsOperation::Delete,
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(json!({
                "resource_type": resource_type,
                "resource_id": resource_id,
                "subject": subject,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        tracing::info!(
            event = "resource_deleted",
            resource_type = %resource_type,
            resource_id = %resource_id,
            subject = ?subject,
            "Resource deleted"
        );
        Ok(())
    }

    /// Log a tenant context switch.
    ///
    /// This is logged when a user's request is processed under a specific tenant.
    ///
    /// # Arguments
    /// * `client_ip` - IP address of the client
    /// * `subject` - User making the request
    /// * `target_tenant` - The tenant context being accessed
    pub async fn log_tenant_access(
        &self,
        client_ip: &str,
        subject: &str,
        target_tenant: &str,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::TenantSwitch,
            path: format!("tenant:{}", target_tenant),
            operation: FsOperation::Other("access".to_string()),
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(json!({
                "client_ip": client_ip,
                "subject": subject,
                "target_tenant": target_tenant,
            })),
        };

        self.store.create(&params).await?;
        Ok(())
    }

    /// Log a generic API access event for sensitive operations.
    ///
    /// # Arguments
    /// * `endpoint` - API endpoint accessed
    /// * `method` - HTTP method
    /// * `client_ip` - IP address of the client
    /// * `subject` - User making the request
    /// * `success` - Whether the operation succeeded
    pub async fn log_api_access(
        &self,
        endpoint: &str,
        method: &str,
        client_ip: &str,
        subject: Option<&str>,
        success: bool,
    ) -> ah_local_db::Result<()> {
        let params = CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ApiAccess,
            path: endpoint.to_string(),
            operation: FsOperation::Other(method.to_string()),
            pid: 0,
            allowed: success,
            reason: if success {
                None
            } else {
                Some("API access failed".to_string())
            },
            details: Some(json!({
                "endpoint": endpoint,
                "method": method,
                "client_ip": client_ip,
                "subject": subject,
                "org_id": self.tenant_ctx.org_id().as_str(),
            })),
        };

        self.store.create(&params).await?;
        Ok(())
    }
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{AuditEventFilter, Database, TenantId};

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_log_auth_success() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let logger = SecurityAuditLogger::new(&db, &tenant_ctx);

        logger
            .log_auth_success("192.168.1.1", "user-123", Some("JWT".to_string()))
            .await
            .unwrap();

        // Verify the event was logged
        let store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let filter = AuditEventFilter {
            event_type: Some(AuditEventType::AuthSuccess),
            ..Default::default()
        };
        let events = store.list(&filter).await.unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].allowed);
        assert!(events[0].path.contains("auth:JWT"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_log_auth_failure() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let logger = SecurityAuditLogger::new(&db, &tenant_ctx);

        logger
            .log_auth_failure("192.168.1.1", "Invalid JWT signature", Some("user-456"))
            .await
            .unwrap();

        // Verify the event was logged
        let store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let filter = AuditEventFilter {
            event_type: Some(AuditEventType::AuthFailure),
            ..Default::default()
        };
        let events = store.list(&filter).await.unwrap();
        assert_eq!(events.len(), 1);
        assert!(!events[0].allowed);
        assert_eq!(events[0].reason.as_deref(), Some("Invalid JWT signature"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_log_completeness() {
        // test_audit_log_completeness: All security operations create audit entries
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx =
            TenantContext::new(TenantId::new("11111111-1111-1111-1111-111111111111").unwrap());
        let logger = SecurityAuditLogger::new(&db, &tenant_ctx);

        // Log various security events
        logger
            .log_auth_success("10.0.0.1", "admin", Some("JWT".to_string()))
            .await
            .unwrap();
        logger.log_auth_failure("10.0.0.2", "Expired token", None).await.unwrap();
        logger
            .log_authz_failure(
                "10.0.0.3",
                "user-1",
                "/api/v1/tasks",
                "DELETE",
                "Not authorized",
            )
            .await
            .unwrap();
        logger.log_rate_limit_exceeded("10.0.0.4", "tenant:123").await.unwrap();
        logger.log_resource_created("task", "task-001", Some("user-1")).await.unwrap();
        logger
            .log_resource_deleted("session", "sess-001", Some("user-1"))
            .await
            .unwrap();

        // Verify all events were logged with tenant context
        let store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let filter = AuditEventFilter::default();
        let events = store.list(&filter).await.unwrap();

        // Should have 6 events
        assert_eq!(events.len(), 6, "All 6 security events should be logged");

        // Verify each event has details with org_id
        for event in &events {
            if let Some(details) = &event.details {
                // All events should have tenant context in details
                assert!(
                    details.get("org_id").is_some() || details.get("target_tenant").is_some(),
                    "Event should have tenant context: {:?}",
                    event.event_type
                );
            }
        }

        // Count by event type to ensure completeness
        let auth_success_count =
            events.iter().filter(|e| e.event_type == AuditEventType::AuthSuccess).count();
        let auth_failure_count =
            events.iter().filter(|e| e.event_type == AuditEventType::AuthFailure).count();
        let authz_failure_count =
            events.iter().filter(|e| e.event_type == AuditEventType::AuthzFailure).count();
        let rate_limit_count = events
            .iter()
            .filter(|e| e.event_type == AuditEventType::RateLimitExceeded)
            .count();
        let resource_created_count = events
            .iter()
            .filter(|e| e.event_type == AuditEventType::ResourceCreated)
            .count();
        let resource_deleted_count = events
            .iter()
            .filter(|e| e.event_type == AuditEventType::ResourceDeleted)
            .count();

        assert_eq!(auth_success_count, 1, "Should have 1 auth success event");
        assert_eq!(auth_failure_count, 1, "Should have 1 auth failure event");
        assert_eq!(authz_failure_count, 1, "Should have 1 authz failure event");
        assert_eq!(rate_limit_count, 1, "Should have 1 rate limit event");
        assert_eq!(
            resource_created_count, 1,
            "Should have 1 resource created event"
        );
        assert_eq!(
            resource_deleted_count, 1,
            "Should have 1 resource deleted event"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_audit_log_tenant_isolation() {
        // Verify audit logs are scoped to their tenant
        let db = Database::open_in_memory().await.unwrap();

        let tenant_a =
            TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
        let tenant_b =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

        // Log event for tenant A
        let logger_a = SecurityAuditLogger::new(&db, &tenant_a);
        logger_a.log_auth_success("10.0.0.1", "user-a", None).await.unwrap();

        // Log event for tenant B
        let logger_b = SecurityAuditLogger::new(&db, &tenant_b);
        logger_b.log_auth_success("10.0.0.2", "user-b", None).await.unwrap();

        // Verify tenant A can only see their events
        let store_a = AuditEventStore::new(db.pool(), &tenant_a);
        let events_a = store_a.list(&AuditEventFilter::default()).await.unwrap();
        assert_eq!(events_a.len(), 1);
        assert!(events_a[0].details.as_ref().unwrap()["subject"] == "user-a");

        // Verify tenant B can only see their events
        let store_b = AuditEventStore::new(db.pool(), &tenant_b);
        let events_b = store_b.list(&AuditEventFilter::default()).await.unwrap();
        assert_eq!(events_b.len(), 1);
        assert!(events_b[0].details.as_ref().unwrap()["subject"] == "user-b");
    }
}
