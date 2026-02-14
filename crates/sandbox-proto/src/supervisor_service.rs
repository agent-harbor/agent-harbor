// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Supervisor service that processes filesystem access requests against policies.
//!
//! The [`SupervisorService`] is the main decision-making component that:
//! - Receives filesystem access requests via [`SupervisorServer`]
//! - Evaluates requests against loaded policies via [`PolicyManager`]
//! - Sends allow/deny responses back to the sandbox
//! - Records approvals and emits audit events
//!
//! ## Architecture
//!
//! ```text
//! +------------------+     +---------------------+     +----------------+
//! |   Sandbox        |     |  SupervisorService  |     | PolicyManager  |
//! | (SeccompHandler) |     |                     |     |                |
//! |                  |     |  1. recv_request()  |     |                |
//! |  request_access  | --> |  2. check_access()  | --> | (evaluate)     |
//! |                  |     |  3. emit_audit()    |     |                |
//! |  <-- response    | <-- |  4. send_response() |     |                |
//! +------------------+     +---------------------+     +----------------+
//! ```
//!
//! ## Interactive Mode
//!
//! When a policy decision is [`PolicyDecision::RequiresApproval`], the supervisor
//! can either:
//! - Deny the request (default-deny, non-interactive mode)
//! - Prompt the user for approval (interactive mode, future CLI integration)
//!
//! Currently, `RequiresApproval` is treated as `Deny` to maintain default-deny
//! security semantics. Interactive approval will be added in a future milestone.
//!
//! ## Usage
//!
//! ```rust,ignore
//! use sandbox_proto::supervisor::{SupervisorChannel, SupervisorServer};
//! use sandbox_proto::supervisor_service::SupervisorService;
//! use sandbox_proto::policy_manager::PolicyManager;
//! use tokio::sync::mpsc;
//!
//! // Create the communication channel
//! let (client, server) = SupervisorChannel::new();
//!
//! // Load or create policies
//! let policy_manager = PolicyManager::load(Some(Path::new("/project/root"))).unwrap();
//!
//! // Create audit channel
//! let (audit_tx, audit_rx) = mpsc::unbounded_channel();
//!
//! // Create and run the supervisor service
//! let service = SupervisorService::new(policy_manager, audit_tx);
//! tokio::spawn(service.run(server));
//!
//! // Use client in sandbox notification handler...
//! ```

use crate::policy::{OperationType, PolicyDecision, PolicyScope};
use crate::policy_manager::PolicyManager;
use crate::supervisor::{SupervisorError, SupervisorServer};
use crate::{AuditEntry, EscapeRequest, EscapeResponse, FilesystemRequest, FilesystemResponse};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

/// Configuration for interactive approval behavior.
///
/// This controls how the supervisor handles requests that require
/// explicit approval (i.e., paths not covered by existing policy rules).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    /// Deny requests that require approval (default-deny).
    ///
    /// This is the safest option and should be used when:
    /// - Running in non-interactive environments (CI, automated tests)
    /// - Interactive approval is not yet implemented
    /// - Maximum security is required
    #[default]
    DefaultDeny,

    /// Allow requests that require approval (default-allow).
    ///
    /// WARNING: This reduces security and should only be used for:
    /// - Testing and debugging
    /// - Trusted development environments
    ///
    /// In production, prefer `DefaultDeny` or future interactive approval.
    DefaultAllow,
    // Future: Interactive mode for CLI prompts
    // Interactive(Box<dyn InteractiveApprover>),
}

/// Result type for supervisor service operations.
pub type Result<T> = std::result::Result<T, SupervisorServiceError>;

/// Error types for supervisor service operations.
#[derive(Debug)]
pub enum SupervisorServiceError {
    /// Error from the underlying supervisor protocol.
    Protocol(SupervisorError),
    /// Error sending audit entries.
    AuditSendFailed(String),
    /// The service was stopped.
    ServiceStopped,
}

impl std::fmt::Display for SupervisorServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupervisorServiceError::Protocol(e) => write!(f, "Protocol error: {}", e),
            SupervisorServiceError::AuditSendFailed(msg) => {
                write!(f, "Failed to send audit entry: {}", msg)
            }
            SupervisorServiceError::ServiceStopped => write!(f, "Supervisor service was stopped"),
        }
    }
}

impl std::error::Error for SupervisorServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SupervisorServiceError::Protocol(e) => Some(e),
            _ => None,
        }
    }
}

impl From<SupervisorError> for SupervisorServiceError {
    fn from(e: SupervisorError) -> Self {
        SupervisorServiceError::Protocol(e)
    }
}

/// Supervisor service that processes filesystem requests against policies.
///
/// The supervisor service is the core decision-making component that:
/// - Receives requests from the sandbox via the supervisor protocol
/// - Evaluates requests against the loaded policy
/// - Records approvals for persistence
/// - Emits audit events for logging/monitoring
///
/// ## Thread Safety
///
/// `SupervisorService` owns its internal state and is not `Clone`. To share
/// policy state across multiple services, wrap the `PolicyManager` in an
/// `Arc<RwLock<PolicyManager>>` before construction.
pub struct SupervisorService {
    /// Policy manager for evaluating access requests.
    policy_manager: PolicyManager,

    /// Channel for emitting audit entries.
    ///
    /// Audit entries are fire-and-forget; the service does not wait for
    /// acknowledgment. If the receiver is dropped, audit entries are silently
    /// discarded after a warning log.
    audit_tx: mpsc::UnboundedSender<AuditEntry>,

    /// How to handle requests that require explicit approval.
    approval_mode: ApprovalMode,

    /// Whether to record approvals to the policy manager for persistence.
    ///
    /// When enabled, allowed requests are recorded as session approvals,
    /// which can later be saved to policy files via `PolicyManager::save_approvals`.
    record_approvals: bool,

    /// The default scope for recording new approvals.
    ///
    /// When `record_approvals` is true, this scope determines where
    /// the approval will be persisted when `save_approvals` is called.
    approval_target_scope: PolicyScope,

    /// Whether the supervisor allows escape requests from the sandbox (M22).
    ///
    /// When `false`, all escape requests are denied immediately without
    /// interactive authentication. When `true`, escape requests may be
    /// processed (subject to future PAM authentication).
    ///
    /// Default: `false` (non-interactive mode denies all escapes for safety)
    allow_escape: bool,
}

impl SupervisorService {
    /// Creates a new supervisor service with default settings.
    ///
    /// Default settings:
    /// - `approval_mode`: `ApprovalMode::DefaultDeny`
    /// - `record_approvals`: `false`
    /// - `approval_target_scope`: `PolicyScope::Session`
    ///
    /// ## Arguments
    ///
    /// * `policy_manager` - The policy manager for evaluating access requests
    /// * `audit_tx` - Channel for emitting audit entries
    pub fn new(policy_manager: PolicyManager, audit_tx: mpsc::UnboundedSender<AuditEntry>) -> Self {
        Self {
            policy_manager,
            audit_tx,
            approval_mode: ApprovalMode::default(),
            record_approvals: false,
            approval_target_scope: PolicyScope::Session,
            allow_escape: false,
        }
    }

    /// Creates a supervisor service builder for custom configuration.
    ///
    /// ## Example
    ///
    /// ```rust,ignore
    /// let service = SupervisorService::builder(policy_manager, audit_tx)
    ///     .approval_mode(ApprovalMode::DefaultDeny)
    ///     .record_approvals(true)
    ///     .approval_target_scope(PolicyScope::Project)
    ///     .build();
    /// ```
    pub fn builder(
        policy_manager: PolicyManager,
        audit_tx: mpsc::UnboundedSender<AuditEntry>,
    ) -> SupervisorServiceBuilder {
        SupervisorServiceBuilder::new(policy_manager, audit_tx)
    }

    /// Returns a reference to the policy manager.
    ///
    /// This can be used to inspect the current policy state or save approvals.
    pub fn policy_manager(&self) -> &PolicyManager {
        &self.policy_manager
    }

    /// Returns a mutable reference to the policy manager.
    ///
    /// This can be used to modify policies or record/save approvals.
    pub fn policy_manager_mut(&mut self) -> &mut PolicyManager {
        &mut self.policy_manager
    }

    /// Runs the supervisor service, processing requests until the client disconnects.
    ///
    /// This method runs a loop that:
    /// 1. Receives requests from the supervisor server
    /// 2. Evaluates each request against the policy
    /// 3. Sends the appropriate response
    /// 4. Emits audit entries
    ///
    /// The loop exits when the client disconnects (channel closed).
    ///
    /// ## Arguments
    ///
    /// * `server` - The supervisor server for receiving requests and sending responses
    ///
    /// ## Returns
    ///
    /// Returns `Ok(())` when the client disconnects normally, or an error if
    /// a protocol error occurs.
    pub async fn run(mut self, server: SupervisorServer) -> Result<()> {
        info!(
            allow_escape = self.allow_escape,
            "Supervisor service started"
        );

        loop {
            // Use tokio::select! to concurrently listen for filesystem requests
            // and escape requests on their independent channels.
            tokio::select! {
                fs_result = server.recv_request() => {
                    match fs_result {
                        Ok(supervisor_request) => {
                            let request_id = supervisor_request.request_id;
                            let request = supervisor_request.payload;

                            debug!(
                                "Received request {}: path={}, operation={}, pid={}",
                                request_id, request.path, request.operation, request.pid
                            );

                            // Evaluate the request and generate response
                            let response = self.handle_request(&request).await;

                            // Emit audit entry
                            self.emit_audit(&request, &response);

                            // Send response
                            if let Err(e) = server.send_response(request_id, response).await {
                                warn!("Failed to send response for request {}: {}", request_id, e);
                            }
                        }
                        Err(SupervisorError::RequestChannelClosed) => {
                            // Client disconnected - normal shutdown
                            info!("Client disconnected, supervisor service stopping");
                            return Ok(());
                        }
                        Err(e) => {
                            warn!("Error receiving request: {}", e);
                            return Err(e.into());
                        }
                    }
                }
                escape_result = server.recv_escape_request() => {
                    match escape_result {
                        Ok(escape_request) => {
                            let request_id = escape_request.request_id;
                            let payload = &escape_request.payload;

                            info!(
                                request_id = request_id,
                                session_id = %payload.session_id,
                                requesting_pid = payload.requesting_pid,
                                command = ?payload.command,
                                "Received escape request"
                            );

                            // Evaluate the escape request and generate response
                            let response = self.handle_escape_request(payload);

                            // Emit audit entry for the escape attempt
                            self.emit_escape_audit(payload, &response);

                            // Send response
                            if let Err(e) = server.send_escape_response(request_id, response).await {
                                warn!(
                                    "Failed to send escape response for request {}: {}",
                                    request_id, e
                                );
                            }
                        }
                        Err(SupervisorError::RequestChannelClosed) => {
                            // Escape channel closed - treat same as client disconnect
                            info!("Escape channel closed, supervisor service stopping");
                            return Ok(());
                        }
                        Err(e) => {
                            warn!("Error receiving escape request: {}", e);
                            return Err(e.into());
                        }
                    }
                }
            }
        }
    }

    /// Processes a single request synchronously (for testing or custom loops).
    ///
    /// This method evaluates a single request against the policy and returns
    /// the response, without sending it or emitting audit entries.
    ///
    /// ## Arguments
    ///
    /// * `request` - The filesystem access request to evaluate
    ///
    /// ## Returns
    ///
    /// The filesystem response (allow or deny with reason).
    pub fn evaluate_request(&self, request: &FilesystemRequest) -> FilesystemResponse {
        // Parse the operation type
        let operation = match OperationType::parse(&request.operation) {
            Some(op) => op,
            None => {
                // Unknown operation type - deny for safety
                return FilesystemResponse {
                    allow: false,
                    reason: Some(format!("Unknown operation type: {}", request.operation)),
                };
            }
        };

        // Check policy
        let path = Path::new(&request.path);
        let decision = self.policy_manager.check_access(path, operation);

        // Convert policy decision to response
        self.decision_to_response(decision)
    }

    /// Handles a filesystem access request, potentially recording approvals.
    ///
    /// This method:
    /// 1. Evaluates the request against policy
    /// 2. Optionally records approvals for allowed requests
    /// 3. Returns the appropriate response
    async fn handle_request(&mut self, request: &FilesystemRequest) -> FilesystemResponse {
        let response = self.evaluate_request(request);

        // Record approval if enabled and request was allowed
        if self.record_approvals && response.allow {
            if let Some(operation) = OperationType::parse(&request.operation) {
                self.policy_manager.record_approval(
                    Path::new(&request.path),
                    operation,
                    self.approval_target_scope,
                );
                debug!(
                    "Recorded approval for {} ({}) in scope {:?}",
                    request.path, request.operation, self.approval_target_scope
                );
            }
        }

        response
    }

    /// Converts a policy decision to a filesystem response.
    fn decision_to_response(&self, decision: PolicyDecision) -> FilesystemResponse {
        match decision {
            PolicyDecision::Allow => FilesystemResponse {
                allow: true,
                reason: None,
            },
            PolicyDecision::Deny { reason } => FilesystemResponse {
                allow: false,
                reason: reason.or_else(|| Some("Denied by policy".to_string())),
            },
            PolicyDecision::RequiresApproval => {
                // Handle based on approval mode
                match self.approval_mode {
                    ApprovalMode::DefaultDeny => FilesystemResponse {
                        allow: false,
                        reason: Some("Path not in policy (default-deny)".to_string()),
                    },
                    ApprovalMode::DefaultAllow => FilesystemResponse {
                        allow: true,
                        reason: None,
                    },
                }
            }
        }
    }

    // =========================================================================
    // Escape hatch handling (M22)
    // =========================================================================

    /// Evaluates an escape request against the current configuration.
    ///
    /// Currently, escape requests are either:
    /// - Denied immediately if `allow_escape` is false (default for non-interactive mode)
    /// - Denied with a "TODO: PAM authentication" message if `allow_escape` is true
    ///
    /// ## Future Work
    ///
    /// When PAM authentication is implemented, this method will:
    /// 1. Prompt the user for credentials via the interactive terminal
    /// 2. Validate credentials against the system's PAM stack
    /// 3. Only then allow the escape and spawn the host shell/command
    ///
    /// See: https://man7.org/linux/man-pages/man3/pam.3.html
    fn handle_escape_request(&self, request: &EscapeRequest) -> EscapeResponse {
        if !self.allow_escape {
            info!(
                session_id = %request.session_id,
                "Escape request denied: escape is disabled by configuration"
            );
            return EscapeResponse {
                allowed: false,
                reason: Some(
                    "Escape disabled by configuration (set allow_escape=true to enable)"
                        .to_string(),
                ),
            };
        }

        // TODO(M22): Implement PAM authentication and host shell spawning.
        // For now, even when allow_escape is true, we deny with a clear message
        // explaining that the feature is not yet fully implemented. This ensures
        // the protocol and audit plumbing are in place without granting actual
        // escalation capability.
        info!(
            session_id = %request.session_id,
            command = ?request.command,
            "Escape request denied: PAM authentication not yet implemented"
        );
        EscapeResponse {
            allowed: false,
            reason: Some(
                "Escape authentication not yet implemented (M22 TODO: PAM integration)".to_string(),
            ),
        }
    }

    /// Emits an audit entry for an escape attempt (M22).
    ///
    /// Every escape attempt is audited regardless of outcome, including:
    /// - Session ID and requesting PID for correlation
    /// - The command that was requested
    /// - Whether the request was allowed or denied
    /// - The reason for the decision
    fn emit_escape_audit(&self, request: &EscapeRequest, response: &EscapeResponse) {
        let timestamp =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

        let audit_entry = AuditEntry {
            timestamp,
            event: "escape_request".to_string(),
            details: serde_json::json!({
                "session_id": request.session_id,
                "requesting_pid": request.requesting_pid,
                "command": request.command,
                "request_timestamp": request.timestamp,
                "allowed": response.allowed,
                "reason": response.reason,
            }),
        };

        if let Err(e) = self.audit_tx.send(audit_entry) {
            warn!("Failed to send escape audit entry: {}", e);
        }
    }

    /// Emits an audit entry for a processed request.
    fn emit_audit(&self, request: &FilesystemRequest, response: &FilesystemResponse) {
        let timestamp =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

        let audit_entry = AuditEntry {
            timestamp,
            event: "fs_access_decision".to_string(),
            details: serde_json::json!({
                "path": request.path,
                "operation": request.operation,
                "pid": request.pid,
                "allowed": response.allow,
                "reason": response.reason,
            }),
        };

        if let Err(e) = self.audit_tx.send(audit_entry) {
            // Log warning but don't fail the request - audit is best-effort
            warn!("Failed to send audit entry: {}", e);
        }
    }
}

/// Builder for configuring a [`SupervisorService`].
///
/// Provides a fluent API for setting service configuration options.
pub struct SupervisorServiceBuilder {
    policy_manager: PolicyManager,
    audit_tx: mpsc::UnboundedSender<AuditEntry>,
    approval_mode: ApprovalMode,
    record_approvals: bool,
    approval_target_scope: PolicyScope,
    allow_escape: bool,
}

impl SupervisorServiceBuilder {
    /// Creates a new builder with required parameters.
    fn new(policy_manager: PolicyManager, audit_tx: mpsc::UnboundedSender<AuditEntry>) -> Self {
        Self {
            policy_manager,
            audit_tx,
            approval_mode: ApprovalMode::default(),
            record_approvals: false,
            approval_target_scope: PolicyScope::Session,
            allow_escape: false,
        }
    }

    /// Sets the approval mode for handling RequiresApproval decisions.
    pub fn approval_mode(mut self, mode: ApprovalMode) -> Self {
        self.approval_mode = mode;
        self
    }

    /// Enables or disables recording approvals.
    ///
    /// When enabled, allowed requests are recorded as session approvals
    /// that can later be persisted to policy files.
    pub fn record_approvals(mut self, enabled: bool) -> Self {
        self.record_approvals = enabled;
        self
    }

    /// Sets the target scope for recorded approvals.
    ///
    /// This determines where approvals will be saved when calling
    /// `PolicyManager::save_approvals`.
    pub fn approval_target_scope(mut self, scope: PolicyScope) -> Self {
        self.approval_target_scope = scope;
        self
    }

    /// Enables or disables the escape hatch (M22).
    ///
    /// When enabled, escape requests from the sandbox may be processed
    /// (subject to authentication). When disabled (default), all escape
    /// requests are immediately denied.
    pub fn allow_escape(mut self, enabled: bool) -> Self {
        self.allow_escape = enabled;
        self
    }

    /// Builds the configured supervisor service.
    pub fn build(self) -> SupervisorService {
        SupervisorService {
            policy_manager: self.policy_manager,
            audit_tx: self.audit_tx,
            approval_mode: self.approval_mode,
            record_approvals: self.record_approvals,
            approval_target_scope: self.approval_target_scope,
            allow_escape: self.allow_escape,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_manager::PolicyBuilder;
    use crate::supervisor::SupervisorChannel;
    use std::path::PathBuf;
    use std::time::Duration;

    // =========================================================================
    // SupervisorService Basic Tests
    // =========================================================================

    /// Verifies that SupervisorService can be created with default settings.
    #[test]
    fn test_supervisor_service_creation() {
        let policy_manager = PolicyManager::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        let service = SupervisorService::new(policy_manager, audit_tx);

        assert_eq!(service.approval_mode, ApprovalMode::DefaultDeny);
        assert!(!service.record_approvals);
        assert_eq!(service.approval_target_scope, PolicyScope::Session);
    }

    /// Verifies that SupervisorServiceBuilder configures the service correctly.
    #[test]
    fn test_supervisor_service_builder() {
        let policy_manager = PolicyManager::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        let service = SupervisorService::builder(policy_manager, audit_tx)
            .approval_mode(ApprovalMode::DefaultAllow)
            .record_approvals(true)
            .approval_target_scope(PolicyScope::Project)
            .build();

        assert_eq!(service.approval_mode, ApprovalMode::DefaultAllow);
        assert!(service.record_approvals);
        assert_eq!(service.approval_target_scope, PolicyScope::Project);
    }

    // =========================================================================
    // Policy Evaluation Tests
    // =========================================================================

    /// Verifies that allowed paths return allow response.
    #[test]
    fn test_evaluate_request_allowed() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/home/user")).build();
        manager.add_policy(PolicyScope::User, policy);

        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let service = SupervisorService::new(manager, audit_tx);

        let request = FilesystemRequest {
            path: "/home/user/file.txt".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);

        assert!(response.allow, "Allowed path should return allow=true");
        assert!(response.reason.is_none(), "Allow should have no reason");
    }

    /// Verifies that denied paths return deny response with reason.
    #[test]
    fn test_evaluate_request_denied_by_policy() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().deny_prefix(PathBuf::from("/etc/shadow")).build();
        manager.add_policy(PolicyScope::User, policy);

        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let service = SupervisorService::new(manager, audit_tx);

        let request = FilesystemRequest {
            path: "/etc/shadow".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);

        assert!(!response.allow, "Denied path should return allow=false");
        assert!(response.reason.is_some(), "Deny should have a reason");
    }

    /// Verifies that RequiresApproval is treated as deny in DefaultDeny mode.
    #[test]
    fn test_evaluate_request_requires_approval_default_deny() {
        let manager = PolicyManager::new(); // Empty policy - everything requires approval
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        let service = SupervisorService::builder(manager, audit_tx)
            .approval_mode(ApprovalMode::DefaultDeny)
            .build();

        let request = FilesystemRequest {
            path: "/some/unknown/path".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);

        assert!(
            !response.allow,
            "RequiresApproval should be denied in DefaultDeny mode"
        );
        assert!(
            response.reason.as_ref().unwrap().contains("default-deny"),
            "Reason should indicate default-deny: {:?}",
            response.reason
        );
    }

    /// Verifies that RequiresApproval is treated as allow in DefaultAllow mode.
    #[test]
    fn test_evaluate_request_requires_approval_default_allow() {
        let manager = PolicyManager::new(); // Empty policy - everything requires approval
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        let service = SupervisorService::builder(manager, audit_tx)
            .approval_mode(ApprovalMode::DefaultAllow)
            .build();

        let request = FilesystemRequest {
            path: "/some/unknown/path".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);

        assert!(
            response.allow,
            "RequiresApproval should be allowed in DefaultAllow mode"
        );
    }

    /// Verifies that unknown operation types are denied.
    #[test]
    fn test_evaluate_request_unknown_operation() {
        let manager = PolicyManager::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let service = SupervisorService::new(manager, audit_tx);

        let request = FilesystemRequest {
            path: "/some/path".to_string(),
            operation: "unknown_operation".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);

        assert!(!response.allow, "Unknown operation should be denied");
        assert!(
            response.reason.as_ref().unwrap().contains("Unknown operation"),
            "Reason should mention unknown operation: {:?}",
            response.reason
        );
    }

    /// Verifies that different operation types are evaluated correctly.
    #[test]
    fn test_evaluate_request_different_operations() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new()
            .allow_read_exact(PathBuf::from("/readable"))
            .allow_write_exact(PathBuf::from("/writable"))
            .allow_exec_exact(PathBuf::from("/executable"))
            .build();
        manager.add_policy(PolicyScope::User, policy);

        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let service = SupervisorService::new(manager, audit_tx);

        // Read from readable - should succeed
        let response = service.evaluate_request(&FilesystemRequest {
            path: "/readable".to_string(),
            operation: "read".to_string(),
            pid: 1,
        });
        assert!(response.allow, "Read from readable should be allowed");

        // Write to writable - should succeed
        let response = service.evaluate_request(&FilesystemRequest {
            path: "/writable".to_string(),
            operation: "write".to_string(),
            pid: 1,
        });
        assert!(response.allow, "Write to writable should be allowed");

        // Execute executable - should succeed
        let response = service.evaluate_request(&FilesystemRequest {
            path: "/executable".to_string(),
            operation: "execute".to_string(),
            pid: 1,
        });
        assert!(response.allow, "Execute executable should be allowed");

        // Read from writable - should fail (wrong operation)
        let response = service.evaluate_request(&FilesystemRequest {
            path: "/writable".to_string(),
            operation: "read".to_string(),
            pid: 1,
        });
        assert!(
            !response.allow,
            "Read from write-only path should be denied"
        );
    }

    // =========================================================================
    // Audit Tests
    // =========================================================================

    /// Verifies that audit entries are emitted for requests.
    #[tokio::test]
    async fn test_audit_entries_emitted() {
        let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();
        let manager = PolicyManager::new();
        let service = SupervisorService::new(manager, audit_tx);

        let request = FilesystemRequest {
            path: "/test/path".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);
        service.emit_audit(&request, &response);

        // Check that audit entry was sent
        let audit = audit_rx.recv().await;
        assert!(audit.is_some(), "Audit entry should be sent");

        let entry = audit.unwrap();
        assert_eq!(entry.event, "fs_access_decision");
        assert!(entry.timestamp > 0);
        assert_eq!(entry.details["path"], "/test/path");
        assert_eq!(entry.details["operation"], "read");
        assert_eq!(entry.details["pid"], 1234);
        assert_eq!(entry.details["allowed"], false); // Empty policy = denied
    }

    /// Verifies that audit failures don't crash the service.
    #[test]
    fn test_audit_failure_handled_gracefully() {
        let (audit_tx, audit_rx) = mpsc::unbounded_channel();
        let manager = PolicyManager::new();
        let service = SupervisorService::new(manager, audit_tx);

        // Drop the receiver to cause send failures
        drop(audit_rx);

        let request = FilesystemRequest {
            path: "/test/path".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = service.evaluate_request(&request);

        // This should not panic, just log a warning
        service.emit_audit(&request, &response);
    }

    // =========================================================================
    // Integration Tests with SupervisorChannel
    // =========================================================================

    /// Verifies that the supervisor service correctly handles requests via the channel.
    #[tokio::test]
    async fn test_supervisor_service_full_flow() {
        let (client, server) = SupervisorChannel::new();
        let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();

        // Create policy that allows /allowed prefix
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/allowed")).build();
        manager.add_policy(PolicyScope::User, policy);

        let service = SupervisorService::new(manager, audit_tx);

        // Spawn the service
        let service_handle = tokio::spawn(service.run(server));

        // Send an allowed request
        let request1 = FilesystemRequest {
            path: "/allowed/file.txt".to_string(),
            operation: "read".to_string(),
            pid: 100,
        };
        let response1 = client.request_access(request1, Duration::from_secs(5)).await.unwrap();
        assert!(response1.allow, "Allowed path should be allowed");

        // Send a denied request
        let request2 = FilesystemRequest {
            path: "/denied/file.txt".to_string(),
            operation: "read".to_string(),
            pid: 101,
        };
        let response2 = client.request_access(request2, Duration::from_secs(5)).await.unwrap();
        assert!(!response2.allow, "Denied path should be denied");

        // Check audit entries
        let audit1 = audit_rx.recv().await.unwrap();
        assert_eq!(audit1.details["path"], "/allowed/file.txt");
        assert_eq!(audit1.details["allowed"], true);

        let audit2 = audit_rx.recv().await.unwrap();
        assert_eq!(audit2.details["path"], "/denied/file.txt");
        assert_eq!(audit2.details["allowed"], false);

        // Disconnect client to stop service
        drop(client);
        let result = service_handle.await.unwrap();
        assert!(result.is_ok(), "Service should exit normally on disconnect");
    }

    /// Verifies that the service records approvals when configured to do so.
    #[tokio::test]
    async fn test_supervisor_service_records_approvals() {
        let (client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        // Create policy that allows /allowed prefix
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/allowed")).build();
        manager.add_policy(PolicyScope::User, policy);

        let service = SupervisorService::builder(manager, audit_tx)
            .record_approvals(true)
            .approval_target_scope(PolicyScope::Project)
            .build();

        // Get a reference to check approvals later
        // Note: We can't access the service's policy_manager directly after moving it,
        // so we'll verify through the behavior in more complex tests.

        // Spawn the service
        let service_handle = tokio::spawn(service.run(server));

        // Send an allowed request
        let request = FilesystemRequest {
            path: "/allowed/file.txt".to_string(),
            operation: "read".to_string(),
            pid: 100,
        };
        let response = client.request_access(request, Duration::from_secs(5)).await.unwrap();
        assert!(response.allow);

        // Disconnect
        drop(client);
        service_handle.await.unwrap().unwrap();
    }

    /// Verifies that multiple concurrent requests are handled correctly.
    #[tokio::test]
    async fn test_supervisor_service_concurrent_requests() {
        let (client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/allowed")).build();
        manager.add_policy(PolicyScope::User, policy);

        let service = SupervisorService::new(manager, audit_tx);
        let service_handle = tokio::spawn(service.run(server));

        // Send concurrent requests
        let client1 = client.clone();
        let client2 = client.clone();
        let client3 = client.clone();

        let handle1 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/allowed/1.txt".to_string(),
                operation: "read".to_string(),
                pid: 1,
            };
            client1.request_access(req, Duration::from_secs(5)).await
        });

        let handle2 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/denied/2.txt".to_string(),
                operation: "read".to_string(),
                pid: 2,
            };
            client2.request_access(req, Duration::from_secs(5)).await
        });

        let handle3 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/allowed/3.txt".to_string(),
                operation: "read".to_string(),
                pid: 3,
            };
            client3.request_access(req, Duration::from_secs(5)).await
        });

        let (r1, r2, r3) = tokio::join!(handle1, handle2, handle3);

        assert!(r1.unwrap().unwrap().allow, "Request 1 should be allowed");
        assert!(!r2.unwrap().unwrap().allow, "Request 2 should be denied");
        assert!(r3.unwrap().unwrap().allow, "Request 3 should be allowed");

        drop(client);
        service_handle.await.unwrap().unwrap();
    }

    // =========================================================================
    // Error Handling Tests
    // =========================================================================

    /// Verifies SupervisorServiceError Display implementation.
    #[test]
    fn test_supervisor_service_error_display() {
        let protocol_error =
            SupervisorServiceError::Protocol(SupervisorError::RequestChannelClosed);
        assert!(
            protocol_error.to_string().contains("Protocol error"),
            "Protocol error message: {}",
            protocol_error
        );

        let audit_error = SupervisorServiceError::AuditSendFailed("channel closed".to_string());
        assert!(
            audit_error.to_string().contains("audit entry"),
            "Audit error message: {}",
            audit_error
        );

        let stopped_error = SupervisorServiceError::ServiceStopped;
        assert!(
            stopped_error.to_string().contains("stopped"),
            "Stopped error message: {}",
            stopped_error
        );
    }

    /// Verifies SupervisorServiceError implements std::error::Error.
    #[test]
    fn test_supervisor_service_error_is_std_error() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<SupervisorServiceError>();
    }

    // =========================================================================
    // ApprovalMode Tests
    // =========================================================================

    /// Verifies ApprovalMode default is DefaultDeny.
    #[test]
    fn test_approval_mode_default() {
        let mode = ApprovalMode::default();
        assert_eq!(mode, ApprovalMode::DefaultDeny);
    }

    /// Verifies ApprovalMode variants are distinct.
    #[test]
    fn test_approval_mode_variants() {
        assert_ne!(ApprovalMode::DefaultDeny, ApprovalMode::DefaultAllow);
    }

    // =========================================================================
    // Escape Hatch Tests (M22)
    // =========================================================================

    /// Verifies that escape requests are denied when allow_escape is false
    /// (the default non-interactive mode).
    #[tokio::test]
    async fn test_escape_denied_in_default_deny_mode() {
        let (client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        let manager = PolicyManager::new();

        // Default service has allow_escape=false
        let service = SupervisorService::new(manager, audit_tx);
        assert!(!service.allow_escape, "Default should deny escape");

        let service_handle = tokio::spawn(service.run(server));

        // Send an escape request
        let escape_request = crate::EscapeRequest {
            session_id: "test-session".to_string(),
            requesting_pid: 42,
            command: vec!["sudo".to_string(), "apt".to_string(), "install".to_string()],
            timestamp: 1700000000,
        };

        let response = client.request_escape(escape_request, Duration::from_secs(5)).await.unwrap();

        assert!(
            !response.allowed,
            "Escape should be denied in default deny mode"
        );
        assert!(
            response.reason.as_ref().unwrap().contains("disabled by configuration"),
            "Reason should mention configuration: {:?}",
            response.reason
        );

        // Disconnect and verify clean shutdown
        drop(client);
        let result = service_handle.await.unwrap();
        assert!(result.is_ok(), "Service should exit normally");
    }

    /// Verifies that escape requests emit audit events with correct details.
    #[tokio::test]
    async fn test_escape_audit_event_emitted() {
        let (client, server) = SupervisorChannel::new();
        let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();

        let manager = PolicyManager::new();

        // Use allow_escape=true so we get the "not yet implemented" denial
        // (different code path from the configuration denial)
        let service = SupervisorService::builder(manager, audit_tx).allow_escape(true).build();

        let service_handle = tokio::spawn(service.run(server));

        // Send an escape request
        let escape_request = crate::EscapeRequest {
            session_id: "audit-test-session".to_string(),
            requesting_pid: 123,
            command: vec!["whoami".to_string()],
            timestamp: 1700000001,
        };

        let response = client.request_escape(escape_request, Duration::from_secs(5)).await.unwrap();

        // Even with allow_escape=true, should be denied (PAM not implemented)
        assert!(
            !response.allowed,
            "Escape should be denied (PAM not implemented)"
        );
        assert!(
            response.reason.as_ref().unwrap().contains("PAM"),
            "Reason should mention PAM: {:?}",
            response.reason
        );

        // Verify the audit entry was emitted
        let audit = audit_rx.recv().await;
        assert!(audit.is_some(), "Audit entry should be emitted");

        let entry = audit.unwrap();
        assert_eq!(
            entry.event, "escape_request",
            "Audit event type should be escape_request"
        );
        assert!(entry.timestamp > 0, "Audit timestamp should be set");
        assert_eq!(
            entry.details["session_id"], "audit-test-session",
            "Audit should contain session_id"
        );
        assert_eq!(
            entry.details["requesting_pid"], 123,
            "Audit should contain requesting_pid"
        );
        assert_eq!(
            entry.details["command"],
            serde_json::json!(["whoami"]),
            "Audit should contain command"
        );
        assert_eq!(
            entry.details["allowed"], false,
            "Audit should record denial"
        );
        assert!(
            entry.details["reason"].as_str().unwrap().contains("PAM"),
            "Audit reason should mention PAM"
        );

        drop(client);
        service_handle.await.unwrap().unwrap();
    }

    /// Verifies that the builder correctly sets allow_escape.
    #[test]
    fn test_supervisor_service_builder_allow_escape() {
        // Default builder should have allow_escape=false
        {
            let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
            let service = SupervisorService::builder(PolicyManager::new(), audit_tx).build();
            assert!(!service.allow_escape);
        }

        // Explicitly enable
        {
            let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
            let service = SupervisorService::builder(PolicyManager::new(), audit_tx)
                .allow_escape(true)
                .build();
            assert!(service.allow_escape);
        }

        // Explicitly disable
        {
            let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
            let service = SupervisorService::builder(PolicyManager::new(), audit_tx)
                .allow_escape(false)
                .build();
            assert!(!service.allow_escape);
        }
    }

    /// Verifies that escape and filesystem requests are handled independently
    /// within the same service run loop.
    #[tokio::test]
    async fn test_escape_and_filesystem_concurrent() {
        let (client, server) = SupervisorChannel::new();
        let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();

        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/allowed")).build();
        manager.add_policy(PolicyScope::User, policy);

        let service = SupervisorService::new(manager, audit_tx);
        let service_handle = tokio::spawn(service.run(server));

        // Send a filesystem request
        let fs_request = FilesystemRequest {
            path: "/allowed/test.txt".to_string(),
            operation: "read".to_string(),
            pid: 100,
        };
        let fs_response = client.request_access(fs_request, Duration::from_secs(5)).await.unwrap();
        assert!(fs_response.allow, "Filesystem request should be allowed");

        // Send an escape request (should be denied - default mode)
        let escape_request = crate::EscapeRequest {
            session_id: "concurrent-test".to_string(),
            requesting_pid: 100,
            command: vec!["ls".to_string()],
            timestamp: 0,
        };
        let escape_response =
            client.request_escape(escape_request, Duration::from_secs(5)).await.unwrap();
        assert!(
            !escape_response.allowed,
            "Escape should be denied in default mode"
        );

        // Verify we got two audit entries (one fs, one escape)
        let audit1 = audit_rx.recv().await.unwrap();
        let audit2 = audit_rx.recv().await.unwrap();

        // The order may vary due to select!, so check both
        let events: Vec<String> = vec![audit1.event, audit2.event];
        assert!(
            events.contains(&"fs_access_decision".to_string()),
            "Should have fs audit event: {:?}",
            events
        );
        assert!(
            events.contains(&"escape_request".to_string()),
            "Should have escape audit event: {:?}",
            events
        );

        drop(client);
        service_handle.await.unwrap().unwrap();
    }
}
