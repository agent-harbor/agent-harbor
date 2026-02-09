// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! QUIC control connection message types for executor<->access point communication.
//!
//! These messages are exchanged over a dedicated control stream within the QUIC
//! connection. They establish executor identity, propagate tenant context, and
//! handle connection lifecycle events.
//!
//! # Security
//!
//! The tenant_id in these messages MUST match the tenant_id from the executor's
//! SPIFFE certificate or enrollment token. The access point validates this binding
//! before accepting any control messages.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Authorization context carried in control messages.
///
/// This context is validated by the access point during enrollment and
/// cryptographically bound to the QUIC connection via SPIFFE certificates.
/// It ensures that executors can only execute tasks for their assigned tenant.
///
/// # Security Properties
///
/// - tenant_id is immutable after connection establishment
/// - MUST match the tenant_id in the executor's SPIFFE certificate SAN URI
/// - MUST match the tenant_id in the executor's enrollment token (JWT)
/// - Validated on every control message to prevent tenant spoofing
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthzContext {
    /// The tenant this executor is bound to (UUID string).
    ///
    /// This MUST be the same tenant_id that was specified during executor
    /// enrollment. Cross-tenant task assignment is prohibited.
    pub tenant_id: String,

    /// Optional project scope within the tenant.
    ///
    /// If specified, the executor will only accept tasks for this project.
    pub project_id: Option<String>,

    /// Optional RBAC role for fine-grained authorization.
    ///
    /// The access point may use this to enforce additional access controls.
    pub role: Option<String>,
}

impl AuthzContext {
    /// Create a new authorization context for a tenant-bound executor.
    ///
    /// # Arguments
    ///
    /// * `tenant_id` - The tenant UUID this executor belongs to
    ///
    /// # Security
    ///
    /// The tenant_id MUST come from a validated source (enrollment token JWT
    /// or SPIFFE certificate SAN). Do not allow arbitrary tenant IDs.
    pub fn new(tenant_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            project_id: None,
            role: None,
        }
    }

    /// Add project scope to the authorization context.
    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    /// Add RBAC role to the authorization context.
    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.role = Some(role.into());
        self
    }

    /// Validate that this context matches the expected tenant.
    ///
    /// Returns true if the tenant_id matches, false otherwise.
    ///
    /// # Security
    ///
    /// This is used by the access point to verify that control messages
    /// come from the expected tenant and prevent cross-tenant spoofing.
    pub fn matches_tenant(&self, expected_tenant_id: &str) -> bool {
        self.tenant_id == expected_tenant_id
    }
}

/// Hello message sent by executor when establishing control connection.
///
/// This is the first message sent after the QUIC connection is established.
/// It identifies the executor and binds it to a specific tenant.
///
/// # Protocol Flow
///
/// 1. Executor establishes QUIC connection (mTLS with SPIFFE)
/// 2. Executor opens control stream and sends Hello
/// 3. Access point validates:
///    - SPIFFE certificate matches executor_id
///    - authz_context.tenant_id matches SPIFFE SAN or JWT claim
///    - Executor is enrolled and authorized
/// 4. Access point responds with HelloAck or rejects connection
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    /// Unique identifier for this executor (e.g., hostname or SPIFFE ID).
    pub executor_id: String,

    /// Protocol version for compatibility checking.
    pub version: String,

    /// Authorization context binding this executor to a tenant.
    ///
    /// This MUST match the tenant_id from the executor's enrollment token
    /// and SPIFFE certificate. The access point validates this binding.
    pub authz_context: AuthzContext,

    /// Executor capabilities (CPU cores, memory, labels, etc.).
    pub resources: HashMap<String, String>,

    /// Labels for task placement (OS, region, tags, etc.).
    pub labels: HashMap<String, String>,

    /// Timestamp when this connection was initiated.
    pub connected_at: DateTime<Utc>,
}

impl Hello {
    /// Create a new Hello message for executor connection.
    ///
    /// # Arguments
    ///
    /// * `executor_id` - Unique identifier for this executor
    /// * `authz_context` - Authorization context with validated tenant_id
    ///
    /// # Security
    ///
    /// The authz_context MUST be constructed from a validated enrollment
    /// token or SPIFFE certificate. Do not allow arbitrary tenant IDs.
    pub fn new(executor_id: impl Into<String>, authz_context: AuthzContext) -> Self {
        Self {
            executor_id: executor_id.into(),
            version: "1.0.0".to_string(),
            authz_context,
            resources: HashMap::new(),
            labels: HashMap::new(),
            connected_at: Utc::now(),
        }
    }

    /// Add a resource capability to the hello message.
    pub fn with_resource(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.resources.insert(key.into(), value.into());
        self
    }

    /// Add a label for task placement.
    pub fn with_label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// Validate that this Hello matches the expected tenant.
    ///
    /// # Security
    ///
    /// The access point MUST call this to validate that the Hello message's
    /// tenant_id matches the tenant_id from the SPIFFE certificate or JWT.
    pub fn validate_tenant(&self, expected_tenant_id: &str) -> Result<(), TenantValidationError> {
        if !self.authz_context.matches_tenant(expected_tenant_id) {
            return Err(TenantValidationError::Mismatch {
                expected: expected_tenant_id.to_string(),
                actual: self.authz_context.tenant_id.clone(),
            });
        }
        Ok(())
    }
}

/// Error returned when tenant validation fails.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum TenantValidationError {
    /// The tenant_id in the control message doesn't match the expected value.
    #[error("tenant mismatch: expected {expected}, got {actual}")]
    Mismatch { expected: String, actual: String },

    /// The tenant_id is missing from the control message.
    #[error("tenant_id missing from control message")]
    Missing,
}

/// Acknowledgment of Hello from access point to executor.
///
/// Sent by the access point after validating the executor's Hello message.
/// Confirms that the executor is enrolled and authorized.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelloAck {
    /// The validated tenant_id that this connection is bound to.
    ///
    /// This MUST match the tenant_id from the Hello message.
    pub tenant_id: String,

    /// Whether the executor is authorized to connect.
    pub authorized: bool,

    /// Optional message explaining authorization status.
    pub message: Option<String>,

    /// Server timestamp when authorization was granted.
    pub authorized_at: DateTime<Utc>,
}

/// Periodic heartbeat sent by executor to maintain connection liveness.
///
/// The authz_context is included to continuously validate tenant binding
/// throughout the connection lifetime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Heartbeat {
    /// Authorization context (must match initial Hello).
    pub authz_context: AuthzContext,

    /// Number of currently running tasks on this executor.
    pub running_tasks: usize,

    /// System load average (if available).
    pub load: Option<f64>,

    /// Number of available task slots.
    pub free_slots: usize,

    /// Timestamp of this heartbeat.
    pub timestamp: DateTime<Utc>,
}

impl Heartbeat {
    /// Create a new heartbeat with the given authorization context.
    ///
    /// # Security
    ///
    /// The authz_context MUST be the same as the one used in the Hello
    /// message. The access point will reject heartbeats with mismatched
    /// tenant_ids.
    pub fn new(authz_context: AuthzContext, running_tasks: usize, free_slots: usize) -> Self {
        Self {
            authz_context,
            running_tasks,
            load: None,
            free_slots,
            timestamp: Utc::now(),
        }
    }

    /// Add load information to the heartbeat.
    pub fn with_load(mut self, load: f64) -> Self {
        self.load = Some(load);
        self
    }

    /// Validate that this heartbeat matches the expected tenant.
    pub fn validate_tenant(&self, expected_tenant_id: &str) -> Result<(), TenantValidationError> {
        if !self.authz_context.matches_tenant(expected_tenant_id) {
            return Err(TenantValidationError::Mismatch {
                expected: expected_tenant_id.to_string(),
                actual: self.authz_context.tenant_id.clone(),
            });
        }
        Ok(())
    }
}

/// Goodbye message sent when closing connection gracefully.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Goodbye {
    /// Authorization context for final validation.
    pub authz_context: AuthzContext,

    /// Reason for closing the connection.
    pub reason: String,

    /// Timestamp when shutdown initiated.
    pub timestamp: DateTime<Utc>,
}

impl Goodbye {
    /// Create a new goodbye message with the given reason.
    pub fn new(authz_context: AuthzContext, reason: impl Into<String>) -> Self {
        Self {
            authz_context,
            reason: reason.into(),
            timestamp: Utc::now(),
        }
    }
}

/// Envelope for control messages over QUIC streams.
///
/// All control messages are wrapped in this envelope for protocol versioning
/// and type discrimination.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ControlMessage {
    /// Initial handshake from executor.
    Hello(Hello),

    /// Acknowledgment from access point.
    HelloAck(HelloAck),

    /// Periodic liveness signal from executor.
    Heartbeat(Heartbeat),

    /// Graceful connection termination.
    Goodbye(Goodbye),
}

impl ControlMessage {
    /// Extract the tenant_id from this control message, if present.
    ///
    /// Used by the access point to validate tenant binding.
    pub fn tenant_id(&self) -> Option<&str> {
        match self {
            ControlMessage::Hello(h) => Some(&h.authz_context.tenant_id),
            ControlMessage::HelloAck(ack) => Some(&ack.tenant_id),
            ControlMessage::Heartbeat(hb) => Some(&hb.authz_context.tenant_id),
            ControlMessage::Goodbye(g) => Some(&g.authz_context.tenant_id),
        }
    }

    /// Validate that this message matches the expected tenant.
    ///
    /// # Security
    ///
    /// The access point MUST call this on every received control message
    /// to prevent tenant spoofing attacks.
    pub fn validate_tenant(&self, expected_tenant_id: &str) -> Result<(), TenantValidationError> {
        match self {
            ControlMessage::Hello(h) => h.validate_tenant(expected_tenant_id),
            ControlMessage::HelloAck(ack) => {
                if ack.tenant_id != expected_tenant_id {
                    return Err(TenantValidationError::Mismatch {
                        expected: expected_tenant_id.to_string(),
                        actual: ack.tenant_id.clone(),
                    });
                }
                Ok(())
            }
            ControlMessage::Heartbeat(hb) => hb.validate_tenant(expected_tenant_id),
            ControlMessage::Goodbye(g) => {
                if !g.authz_context.matches_tenant(expected_tenant_id) {
                    return Err(TenantValidationError::Mismatch {
                        expected: expected_tenant_id.to_string(),
                        actual: g.authz_context.tenant_id.clone(),
                    });
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_authz_context_creation() {
        let ctx = AuthzContext::new("tenant-123")
            .with_project("project-456")
            .with_role("executor");

        assert_eq!(ctx.tenant_id, "tenant-123");
        assert_eq!(ctx.project_id, Some("project-456".to_string()));
        assert_eq!(ctx.role, Some("executor".to_string()));
    }

    #[test]
    fn test_authz_context_tenant_validation() {
        let ctx = AuthzContext::new("tenant-123");
        assert!(ctx.matches_tenant("tenant-123"));
        assert!(!ctx.matches_tenant("tenant-456"));
    }

    #[test]
    fn test_hello_message_creation() {
        let authz = AuthzContext::new("tenant-123");
        let hello = Hello::new("executor-1", authz.clone())
            .with_resource("cpu", "4")
            .with_label("os", "linux");

        assert_eq!(hello.executor_id, "executor-1");
        assert_eq!(hello.authz_context.tenant_id, "tenant-123");
        assert_eq!(hello.resources.get("cpu"), Some(&"4".to_string()));
        assert_eq!(hello.labels.get("os"), Some(&"linux".to_string()));
    }

    #[test]
    fn test_hello_tenant_validation() {
        let authz = AuthzContext::new("tenant-123");
        let hello = Hello::new("executor-1", authz);

        assert!(hello.validate_tenant("tenant-123").is_ok());
        assert!(hello.validate_tenant("tenant-456").is_err());
    }

    #[test]
    fn test_heartbeat_tenant_validation() {
        let authz = AuthzContext::new("tenant-123");
        let heartbeat = Heartbeat::new(authz, 2, 8).with_load(0.5);

        assert_eq!(heartbeat.running_tasks, 2);
        assert_eq!(heartbeat.free_slots, 8);
        assert_eq!(heartbeat.load, Some(0.5));
        assert!(heartbeat.validate_tenant("tenant-123").is_ok());
        assert!(heartbeat.validate_tenant("tenant-456").is_err());
    }

    #[test]
    fn test_control_message_tenant_id_extraction() {
        let authz = AuthzContext::new("tenant-123");
        let hello = ControlMessage::Hello(Hello::new("executor-1", authz.clone()));
        let heartbeat = ControlMessage::Heartbeat(Heartbeat::new(authz.clone(), 0, 10));
        let goodbye = ControlMessage::Goodbye(Goodbye::new(authz, "shutdown"));

        assert_eq!(hello.tenant_id(), Some("tenant-123"));
        assert_eq!(heartbeat.tenant_id(), Some("tenant-123"));
        assert_eq!(goodbye.tenant_id(), Some("tenant-123"));
    }

    #[test]
    fn test_control_message_validation() {
        let authz = AuthzContext::new("tenant-123");
        let hello = ControlMessage::Hello(Hello::new("executor-1", authz.clone()));

        assert!(hello.validate_tenant("tenant-123").is_ok());

        let err = hello.validate_tenant("tenant-456").unwrap_err();
        assert!(matches!(err, TenantValidationError::Mismatch { .. }));
    }

    #[test]
    fn test_control_message_serialization() {
        let authz = AuthzContext::new("tenant-123");
        let hello = ControlMessage::Hello(Hello::new("executor-1", authz));

        // Serialize to JSON
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.contains("tenant-123"));
        assert!(json.contains("executor-1"));

        // Deserialize back
        let deserialized: ControlMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, hello);
    }
}
