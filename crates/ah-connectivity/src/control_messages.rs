// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore HRCS HRRD HRNH HRID HRIM HRTN HRGH HRGU

//! QUIC control connection message types for executor<->access point communication.
//!
//! These messages are exchanged over a dedicated control stream within the QUIC
//! connection. They establish executor identity, propagate tenant context, and
//! handle connection lifecycle events.
//!
//! # Security
//!
//! The org_id in these messages MUST match the org_id from the executor's
//! SPIFFE certificate or enrollment token. The access point validates this binding
//! before accepting any control messages.

use crate::resource_usage::{ResourceCapacity, ResourceUsage};
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealthDiff, FeatureSetHash, feature_set_hash,
};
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
/// - org_id is immutable after connection establishment
/// - MUST match the org_id in the executor's SPIFFE certificate SAN URI
/// - MUST match the org_id in the executor's enrollment token (JWT)
/// - Validated on every control message to prevent tenant spoofing
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthzContext {
    /// The tenant this executor is bound to (UUID string).
    ///
    /// This MUST be the same org_id that was specified during executor
    /// enrollment. Cross-tenant task assignment is prohibited.
    pub org_id: String,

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
    /// * `org_id` - The tenant UUID this executor belongs to
    ///
    /// # Security
    ///
    /// The org_id MUST come from a validated source (enrollment token JWT
    /// or SPIFFE certificate SAN). Do not allow arbitrary tenant IDs.
    pub fn new(org_id: impl Into<String>) -> Self {
        Self {
            org_id: org_id.into(),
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
    /// Returns true if the org_id matches, false otherwise.
    ///
    /// # Security
    ///
    /// This is used by the access point to verify that control messages
    /// come from the expected tenant and prevent cross-tenant spoofing.
    pub fn matches_tenant(&self, expected_tenant_id: &str) -> bool {
        self.org_id == expected_tenant_id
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
///    - authz_context.org_id matches SPIFFE SAN or JWT claim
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
    /// This MUST match the org_id from the executor's enrollment token
    /// and SPIFFE certificate. The access point validates this binding.
    pub authz_context: AuthzContext,

    /// Executor capabilities (CPU cores, memory, labels, etc.).
    pub resources: HashMap<String, String>,

    /// Labels for task placement (OS, region, tags, etc.).
    pub labels: HashMap<String, String>,

    /// Timestamp when this connection was initiated.
    pub connected_at: DateTime<Utc>,

    /// Feature inventory advertised by this executor (M8.d).
    ///
    /// Each entry is a [`FeatureDescriptor`] produced by the executor's probe
    /// runner and YAML manifest merge (M8.b / M8.c). The server persists this
    /// list to the `executor_features` table on receipt and uses it for
    /// capability-aware session placement (see
    /// [Executor Enrollment §6.8 Hello extension]).
    ///
    /// Backward compatible: peers (older executors or servers without M8.d
    /// support) that omit this field receive an empty `Vec` via
    /// `#[serde(default)]`.
    ///
    /// [Executor Enrollment §6.8 Hello extension]: ../../../../specs/Executor-Enrollment.md
    #[serde(default)]
    pub features: Vec<FeatureDescriptor>,

    /// Canonical hash of the advertised feature set (M8.d).
    ///
    /// Computed by the executor via
    /// [`ah_domain_types::executor_features::feature_set_hash`]. The server
    /// stores it alongside the feature rows and compares it against the value
    /// reported on subsequent heartbeats (M8.e) to detect drift cheaply.
    ///
    /// Backward compatible: defaults to `0` when missing from the wire form.
    #[serde(default)]
    pub feature_set_hash: FeatureSetHash,

    /// Static capacity (cores, memory) for Signal 1's verdict
    /// ([Executor Enrollment §6.7], `ResourceCapacity`).
    ///
    /// Backward compatible: absent from an older executor's Hello.
    ///
    /// [Executor Enrollment §6.7]: ../../../../specs/Executor-Enrollment.md
    #[serde(default)]
    pub resource_capacity: Option<ResourceCapacity>,
}

impl Hello {
    /// Create a new Hello message for executor connection.
    ///
    /// # Arguments
    ///
    /// * `executor_id` - Unique identifier for this executor
    /// * `authz_context` - Authorization context with validated org_id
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
            features: Vec::new(),
            feature_set_hash: 0,
            resource_capacity: None,
        }
    }

    /// Announce the executor's static capacity (§6.7 `ResourceCapacity`).
    pub fn with_resource_capacity(mut self, capacity: ResourceCapacity) -> Self {
        self.resource_capacity = Some(capacity);
        self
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

    /// Attach the executor's advertised feature inventory (M8.d).
    ///
    /// Sets [`Hello::features`] to `features` and automatically recomputes
    /// [`Hello::feature_set_hash`] using
    /// [`ah_domain_types::executor_features::feature_set_hash`]. The hash is
    /// order-independent (see the M8.a hash determinism contract), so calling
    /// `with_features` with the same logical set in different orders yields
    /// the same `feature_set_hash`.
    pub fn with_features(mut self, features: Vec<FeatureDescriptor>) -> Self {
        self.feature_set_hash = feature_set_hash(&features);
        self.features = features;
        self
    }

    /// Validate that this Hello matches the expected tenant.
    ///
    /// # Security
    ///
    /// The access point MUST call this to validate that the Hello message's
    /// org_id matches the org_id from the SPIFFE certificate or JWT.
    pub fn validate_tenant(&self, expected_tenant_id: &str) -> Result<(), TenantValidationError> {
        if !self.authz_context.matches_tenant(expected_tenant_id) {
            return Err(TenantValidationError::Mismatch {
                expected: expected_tenant_id.to_string(),
                actual: self.authz_context.org_id.clone(),
            });
        }
        Ok(())
    }
}

/// Error returned when tenant validation fails.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum TenantValidationError {
    /// The org_id in the control message doesn't match the expected value.
    #[error("tenant mismatch: expected {expected}, got {actual}")]
    Mismatch { expected: String, actual: String },

    /// The org_id is missing from the control message.
    #[error("org_id missing from control message")]
    Missing,
}

/// Acknowledgment of Hello from access point to executor.
///
/// Sent by the access point after validating the executor's Hello message.
/// Confirms that the executor is enrolled and authorized.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelloAck {
    /// The validated org_id that this connection is bound to.
    ///
    /// This MUST match the org_id from the Hello message.
    pub org_id: String,

    /// Whether the executor is authorized to connect.
    pub authorized: bool,

    /// Optional message explaining authorization status.
    pub message: Option<String>,

    /// Server timestamp when authorization was granted.
    pub authorized_at: DateTime<Utc>,
}

/// The exact [`HelloAck::message`] an access point returns when the presented
/// SVID is not active in its issuance store — unknown serial, expired issuance,
/// or revoked identity (Executor-Enrollment.md §6.7.1, "the reaped executor's
/// SVID is revoked").
///
/// This is a **contract between the two sides**, not a log string. The executor
/// has to tell "the server refused my identity" (which is recoverable only by
/// re-running the §2.4.2 mint) from "the handshake failed" (which is recoverable
/// by retrying with the same identity), and the only channel the `HelloAck`
/// carries that information on is its message. Both sides therefore go through
/// this constant and [`hello_ack_refused_for_svid`] rather than spelling the
/// sentence out twice, so a reworded refusal cannot silently turn revocation
/// recovery into an endless reconnect loop.
pub const HELLO_ACK_SVID_NOT_ACTIVE: &str = "executor SVID is unknown, expired, or revoked";

/// Whether a rejecting [`HelloAck`] refused the executor's **identity** rather
/// than something about this particular connection attempt.
///
/// Matching is on the [`HELLO_ACK_SVID_NOT_ACTIVE`] marker, with a lower-cased
/// "revoked" fallback so an access point running an older or a differently
/// worded build is still classified correctly — erring toward recovery, because
/// a spurious re-mint costs one rate-limited round trip while a missed one
/// leaves the machine out of the fleet until a human intervenes.
pub fn hello_ack_refused_for_svid(message: Option<&str>) -> bool {
    let Some(message) = message else {
        return false;
    };
    if message.contains(HELLO_ACK_SVID_NOT_ACTIVE) {
        return true;
    }
    let lowered = message.to_ascii_lowercase();
    lowered.contains("revoked") || lowered.contains("svid is unknown")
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

    /// Current canonical hash of the executor's feature set (M8.e).
    ///
    /// Computed by the executor via
    /// [`ah_domain_types::executor_features::feature_set_hash`] over its
    /// up-to-date inventory. The server compares this against the hash
    /// recomputed over the rows it has stored for this executor; a
    /// mismatch (and both values non-zero) triggers the
    /// [`FeaturesReannounceRequest`] server→executor RPC. See
    /// [Executor Enrollment §6.8 "Heartbeat extension"].
    ///
    /// Backward compatible: defaults to `0` when missing from the wire
    /// form (a pre-M8.e executor's heartbeats), and `0` on either side
    /// is treated as "no drift information; skip the comparison".
    ///
    /// [Executor Enrollment §6.8 "Heartbeat extension"]: ../../../../specs/Executor-Enrollment.md
    #[serde(default)]
    pub feature_set_hash: FeatureSetHash,

    /// In-place feature health updates (M8.e).
    ///
    /// `None` means this heartbeat carries no health updates (the
    /// common case). `Some(diff)` means the server should apply the
    /// listed `(feature_name, health)` changes to the executor's
    /// stored rows without triggering a full re-announce. See
    /// [Executor Enrollment §6.8 "Feature health updates"].
    ///
    /// Backward compatible: defaults to `None` when missing from the
    /// wire form.
    ///
    /// [Executor Enrollment §6.8 "Feature health updates"]: ../../../../specs/Executor-Enrollment.md
    #[serde(default)]
    pub feature_health_diff: Option<FeatureHealthDiff>,

    /// Cumulative resource counters for Signal 1's host-room verdict
    /// ([Executor Enrollment §6.7], `ResourceUsage`;
    /// `specs/Fleet-Capacity.md` → Signal 1). The executor reports
    /// counters and does not judge them.
    ///
    /// Backward compatible: `None` when an older executor omits it, which
    /// the server judges on `load` alone (the load fallback) or as
    /// `unknown`.
    ///
    /// [Executor Enrollment §6.7]: ../../../../specs/Executor-Enrollment.md
    #[serde(default)]
    pub resource_usage: Option<ResourceUsage>,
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
            feature_set_hash: 0,
            feature_health_diff: None,
            resource_usage: None,
        }
    }

    /// Attach the executor's resource counters (§6.7 `ResourceUsage`).
    pub fn with_resource_usage(mut self, usage: ResourceUsage) -> Self {
        self.resource_usage = Some(usage);
        self
    }

    /// Add load information to the heartbeat.
    pub fn with_load(mut self, load: f64) -> Self {
        self.load = Some(load);
        self
    }

    /// Attach the executor's current canonical feature-set hash (M8.e).
    ///
    /// Set this on every heartbeat once an executor has called
    /// [`Hello::with_features`] at connect time. The server uses the
    /// value as a cheap drift detector — see [`Heartbeat::feature_set_hash`].
    pub fn with_feature_set_hash(mut self, hash: FeatureSetHash) -> Self {
        self.feature_set_hash = hash;
        self
    }

    /// Attach an in-place feature health diff (M8.e).
    ///
    /// Pass `None` to drop a previously-set diff; pass `Some(diff)` to
    /// have the server apply per-feature health updates without
    /// triggering a full re-announce. See [`FeatureHealthDiff`].
    pub fn with_health_diff(mut self, diff: FeatureHealthDiff) -> Self {
        self.feature_health_diff = Some(diff);
        self
    }

    /// Validate that this heartbeat matches the expected tenant.
    pub fn validate_tenant(&self, expected_tenant_id: &str) -> Result<(), TenantValidationError> {
        if !self.authz_context.matches_tenant(expected_tenant_id) {
            return Err(TenantValidationError::Mismatch {
                expected: expected_tenant_id.to_string(),
                actual: self.authz_context.org_id.clone(),
            });
        }
        Ok(())
    }
}

/// Server→executor request asking the executor to re-announce its full
/// feature inventory (M8.e).
///
/// Issued when the server detects drift between the
/// [`Heartbeat::feature_set_hash`] reported by the executor and the
/// canonical hash recomputed from the rows the server has stored, or on
/// admin trigger. The executor's reply ([`FeaturesReannounceResponse`])
/// carries its current full `Vec<FeatureDescriptor>` and the
/// authoritative hash. See [Executor Enrollment §6.8].
///
/// [Executor Enrollment §6.8]: ../../../../specs/Executor-Enrollment.md
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeaturesReannounceRequest {
    /// The executor whose inventory the server wants refreshed. Always
    /// the same as the connection's bound `executor_id`; included
    /// explicitly for log/audit clarity at the RPC site.
    pub executor_id: String,

    /// Short machine-readable cause string. Stable tags surfaced by
    /// the server today are `"hash_mismatch"` (the §6.8 hot path) and
    /// `"admin_triggered"` (manual REST trigger; M8.g). Future tags
    /// may be added; consumers must tolerate unknown values.
    pub reason: String,
}

impl FeaturesReannounceRequest {
    /// Create a new request with the given executor id and reason tag.
    pub fn new(executor_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            executor_id: executor_id.into(),
            reason: reason.into(),
        }
    }

    /// Convenience constructor for the §6.8 hot path
    /// ("`heartbeat.feature_set_hash` differs from the server's stored hash").
    pub fn hash_mismatch(executor_id: impl Into<String>) -> Self {
        Self::new(executor_id, "hash_mismatch")
    }

    /// Convenience constructor for the admin REST trigger (M8.g).
    pub fn admin_triggered(executor_id: impl Into<String>) -> Self {
        Self::new(executor_id, "admin_triggered")
    }
}

/// Executor→server reply to [`FeaturesReannounceRequest`] (M8.e).
///
/// The reply carries the executor's authoritative current inventory —
/// the server replaces every stored row for the executor with the
/// contents of `features` and stores the accompanying
/// `feature_set_hash`. Mirrors the `Hello.features` /
/// `Hello.feature_set_hash` payload but at re-announce time rather than
/// at connect time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeaturesReannounceResponse {
    /// Full current advertised feature set.
    pub features: Vec<FeatureDescriptor>,

    /// Canonical hash computed over `features` by the executor; the
    /// server should verify this matches its own recompute (
    /// [`feature_set_hash`]) before persisting.
    pub feature_set_hash: FeatureSetHash,
}

impl FeaturesReannounceResponse {
    /// Build a response by computing the hash from the supplied feature
    /// list — the typical executor-side construction.
    pub fn from_features(features: Vec<FeatureDescriptor>) -> Self {
        let feature_set_hash = feature_set_hash(&features);
        Self {
            features,
            feature_set_hash,
        }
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

/// Request to open a TCP tunnel to a target host and port.
///
/// Sent by the access point to an executor when a client initiates an HTTP CONNECT
/// request to reach a service on the executor (typically SSH on port 22).
///
/// # Protocol Flow
///
/// 1. Client sends `CONNECT executor-hostname:22 HTTP/1.1` to access point
/// 2. Access point opens a new QUIC bidirectional stream to the executor
/// 3. Access point sends `OpenTunnel` message on that stream
/// 4. Executor connects to the specified target (localhost:22 for SSH)
/// 5. Executor responds with `TunnelReady` or `TunnelError`
/// 6. On success, both sides pump bytes bidirectionally until EOF
///
/// # Security
///
/// The executor SHOULD validate that the requested target is allowed.
/// Typically only localhost connections are permitted (e.g., localhost:22 for SSH).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenTunnel {
    /// Target host to connect to (e.g., "127.0.0.1" or "localhost").
    ///
    /// For security, executors should typically only allow localhost connections.
    pub target_host: String,

    /// Target port to connect to (e.g., 22 for SSH).
    pub target_port: u16,

    /// Optional reason/description for the tunnel (e.g., "ssh").
    ///
    /// Used for logging and auditing purposes.
    pub reason: Option<String>,
}

impl OpenTunnel {
    /// Create a new tunnel request for SSH access.
    ///
    /// This is the most common use case: tunneling to the executor's local SSH daemon.
    pub fn ssh() -> Self {
        Self {
            target_host: "127.0.0.1".to_string(),
            target_port: 22,
            reason: Some("ssh".to_string()),
        }
    }

    /// Create a new tunnel request for a custom target.
    pub fn new(target_host: impl Into<String>, target_port: u16) -> Self {
        Self {
            target_host: target_host.into(),
            target_port,
            reason: None,
        }
    }

    /// Add a reason/description to the tunnel request.
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Check if this is a localhost connection (allowed by default).
    ///
    /// Returns true if the target_host is localhost, 127.0.0.1, or ::1.
    pub fn is_localhost(&self) -> bool {
        matches!(self.target_host.as_str(), "localhost" | "127.0.0.1" | "::1")
    }
}

/// Confirmation that a TCP tunnel has been established.
///
/// Sent by the executor after successfully connecting to the requested target.
/// After receiving this message, both sides should begin bidirectional byte copying.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelReady {
    /// The actual target that was connected to (may differ from requested if resolved).
    pub connected_to: String,
}

impl TunnelReady {
    /// Create a new TunnelReady response.
    pub fn new(connected_to: impl Into<String>) -> Self {
        Self {
            connected_to: connected_to.into(),
        }
    }
}

/// Error response when a tunnel cannot be established.
///
/// Sent by the executor if it cannot connect to the requested target.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelError {
    /// Human-readable reason for the failure.
    pub reason: String,

    /// Optional error code for programmatic handling.
    pub code: Option<String>,
}

impl TunnelError {
    /// Create a new tunnel error with the given reason.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            code: None,
        }
    }

    /// Create a tunnel error for connection refused.
    pub fn connection_refused(target: &str) -> Self {
        Self {
            reason: format!("connection refused: {}", target),
            code: Some("ECONNREFUSED".to_string()),
        }
    }

    /// Create a tunnel error for permission denied.
    pub fn permission_denied(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            code: Some("EPERM".to_string()),
        }
    }

    /// Create a tunnel error for target not allowed.
    pub fn target_not_allowed(target: &str) -> Self {
        Self {
            reason: format!("target not allowed: {}", target),
            code: Some("EACCES".to_string()),
        }
    }

    /// Add an error code.
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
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

    /// Request to open a TCP tunnel (access point -> executor).
    OpenTunnel(OpenTunnel),

    /// Tunnel established successfully (executor -> access point).
    TunnelReady(TunnelReady),

    /// Tunnel establishment failed (executor -> access point).
    TunnelError(TunnelError),

    /// Server→executor request to re-announce the full feature inventory
    /// (M8.e). Issued on hash mismatch (heartbeat-vs-stored) or admin
    /// trigger. See [`FeaturesReannounceRequest`].
    FeaturesReannounceRequest(FeaturesReannounceRequest),

    /// Executor→server reply to a [`FeaturesReannounceRequest`] (M8.e).
    /// See [`FeaturesReannounceResponse`].
    FeaturesReannounceResponse(FeaturesReannounceResponse),

    /// Server→executor request to attach to a session's live terminal
    /// (Fleet-Connect M9). Opens a long-lived bidirectional stream whose body,
    /// after the answer below, is the follower protocol verbatim.
    AttachSessionTerminal(AttachSessionTerminal),

    /// Executor→server: the attach succeeded (Fleet-Connect M9).
    AttachOk(AttachOk),

    /// Executor→server: the attach was refused (Fleet-Connect M9).
    AttachErr(AttachErr),

    /// Executor→server: redeem the single-use credential reference of an
    /// `ExecuteAgent` command the executor is about to run. See
    /// [`RedeemCredentials`].
    RedeemCredentials(RedeemCredentials),

    /// Server→executor: the credentials a redemption delivered.
    CredentialsRedeemed(CredentialsRedeemed),

    /// Server→executor: the redemption was refused.
    CredentialRedemptionRefused(CredentialRedemptionRefused),

    /// Executor→server: issue a recording-upload token for one session placed
    /// on this executor. See [`IssueRecordingUploadToken`].
    IssueRecordingUploadToken(IssueRecordingUploadToken),

    /// Server→executor: the recording-upload token.
    RecordingUploadTokenIssued(RecordingUploadTokenIssued),

    /// Server→executor: no token was issued.
    RecordingUploadTokenRefused(RecordingUploadTokenRefused),

    /// Executor→server: issue a `session_import` token for importing this
    /// executor's native agent sessions. See [`IssueSessionImportToken`]. The
    /// gateway answers with [`ControlMessage::RecordingUploadTokenIssued`] or
    /// [`ControlMessage::RecordingUploadTokenRefused`].
    IssueSessionImportToken(IssueSessionImportToken),

    /// Executor→server: issue a `chat_history_import` token for sending this
    /// device's chats to its hub's chat-history ingestion route. See
    /// [`IssueChatHistoryImportToken`]. The gateway answers with
    /// [`ControlMessage::RecordingUploadTokenIssued`] or
    /// [`ControlMessage::RecordingUploadTokenRefused`].
    IssueChatHistoryImportToken(IssueChatHistoryImportToken),

    /// Executor→server: store one batch of this executor's account-limit
    /// observations (Account Limits AL17). The gateway answers on the same
    /// stream with [`ControlMessage::AccountLimitObservationsReported`] or
    /// [`ControlMessage::AccountLimitObservationsRefused`], and stores the
    /// observations under the connection's SVID-proven executor id and
    /// organization, never under an id the payload names. See
    /// [`ah_executor_control_proto::account_limits`].
    ReportAccountLimitObservations(ah_executor_control_proto::ReportAccountLimitObservations),

    /// Server→executor: the batch is committed (the cumulative ack).
    AccountLimitObservationsReported(ah_executor_control_proto::AccountLimitObservationsReported),

    /// Server→executor: nothing of the batch was stored.
    AccountLimitObservationsRefused(ah_executor_control_proto::AccountLimitObservationsRefused),

    /// Executor→server: this executor renewed its SVID and now holds the one
    /// with the named serial. See [`SvidRenewed`]. The gateway answers on the
    /// same stream with [`ControlMessage::SvidRenewalAccepted`] or
    /// [`ControlMessage::SvidRenewalRefused`].
    SvidRenewed(SvidRenewed),

    /// Server→executor: the connection now answers for the renewed SVID.
    SvidRenewalAccepted(SvidRenewalAccepted),

    /// Server→executor: the connection keeps answering for the SVID it
    /// presented, and is closed when that one stops being active.
    SvidRenewalRefused(SvidRenewalRefused),
}

/// The QUIC application close code a gateway closes an executor's connection
/// with when the SVID the connection answers for is no longer active: it was
/// revoked or it expired (`specs/Executor-Enrollment.md` §3.1.1, "A live
/// connection follows its SVID"). The close reason is
/// [`HELLO_ACK_SVID_NOT_ACTIVE`], so the executor's next `Hello` meets the
/// same, expected refusal.
pub const SVID_NOT_ACTIVE_CLOSE_CODE: u32 = u32::from_be_bytes(*b"SVID");

// -----------------------------------------------------------------------------
// Hello refusal close codes (`specs/Executor-Enrollment.md` §4.2.1)
// -----------------------------------------------------------------------------
//
// A gateway that refuses an executor's `Hello` closes the QUIC connection with
// one of these application error codes (RFC 9000 §20.2: the application code
// space is the application's to define) and a fixed, short reason phrase
// ([`HelloRefusal::close_reason`]). The code is what lets an executor, and the
// operator reading its `ah login status`, tell one refusal from another: the
// connection a refusing gateway dropped used to close with code 0 and no
// reason, whatever the cause.
//
// Every code follows the convention [`SVID_NOT_ACTIVE_CLOSE_CODE`] set: four
// ASCII bytes read big-endian, so a code is recognizable in a packet capture
// or a hex dump. The `Hello` refusals share the `HR` ("Hello refused") prefix.
// The SVID refusal keeps `SVID`, the code a live connection is closed with when
// its SVID stops being active, so both say the same thing about the identity.
// <https://www.rfc-editor.org/rfc/rfc9000.html#section-20.2>

/// The executor's control stream never opened: accepting it failed (in
/// practice, the connection was already lost).
pub const HELLO_REFUSED_NO_CONTROL_STREAM_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRCS");

/// The first control message could not be read: the stream failed, it was
/// empty or too large, or it was not a well-formed control message.
pub const HELLO_REFUSED_UNREADABLE_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRRD");

/// The first control message was well formed, but it was not a `Hello`.
pub const HELLO_REFUSED_NOT_HELLO_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRNH");

/// No executor identity could be read from the verified peer certificate: no
/// certificate, no SPIFFE URI SAN, or a malformed one.
pub const HELLO_REFUSED_IDENTITY_UNREADABLE_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRID");

/// The `Hello` claimed another executor id than the one the presented SVID
/// names.
pub const HELLO_REFUSED_IMPERSONATION_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRIM");

/// The `Hello` claimed another organization than the one the presented SVID
/// authorizes.
pub const HELLO_REFUSED_TENANT_MISMATCH_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRTN");

/// Another gateway holds this executor's ownership lease; the executor
/// reconnects (to another replica, or here once the lease has expired).
pub const HELLO_REFUSED_GATEWAY_CLAIM_HELD_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRGH");

/// The gateway could not record its ownership claim (its database failed).
pub const HELLO_REFUSED_GATEWAY_CLAIM_UNAVAILABLE_CLOSE_CODE: u32 = u32::from_be_bytes(*b"HRGU");

/// Why a gateway refused an executor's `Hello`, as carried by the QUIC
/// application close that ends the refused connection.
///
/// The gateway closes with [`Self::close_code`] and [`Self::close_reason`];
/// the executor maps a close code back with [`Self::from_close_code`] and
/// names it with [`Self::name`] when it reports the failed handshake. The
/// reasons are fixed strings: they never carry a tenant, a serial or anything
/// else the executor did not send itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HelloRefusal {
    /// [`HELLO_REFUSED_NO_CONTROL_STREAM_CLOSE_CODE`].
    NoControlStream,
    /// [`HELLO_REFUSED_UNREADABLE_CLOSE_CODE`].
    Unreadable,
    /// [`HELLO_REFUSED_NOT_HELLO_CLOSE_CODE`].
    NotHello,
    /// [`HELLO_REFUSED_IDENTITY_UNREADABLE_CLOSE_CODE`].
    IdentityUnreadable,
    /// [`HELLO_REFUSED_IMPERSONATION_CLOSE_CODE`].
    Impersonation,
    /// The presented SVID is unknown, revoked or expired:
    /// [`SVID_NOT_ACTIVE_CLOSE_CODE`] with the [`HELLO_ACK_SVID_NOT_ACTIVE`]
    /// reason, exactly as a live connection whose SVID stops being active is
    /// closed.
    SvidNotActive,
    /// [`HELLO_REFUSED_TENANT_MISMATCH_CLOSE_CODE`].
    TenantMismatch,
    /// [`HELLO_REFUSED_GATEWAY_CLAIM_HELD_CLOSE_CODE`].
    GatewayClaimHeld,
    /// [`HELLO_REFUSED_GATEWAY_CLAIM_UNAVAILABLE_CLOSE_CODE`].
    GatewayClaimUnavailable,
}

impl HelloRefusal {
    /// Every refusal, for lookups and exhaustive tests.
    pub const ALL: [Self; 9] = [
        Self::NoControlStream,
        Self::Unreadable,
        Self::NotHello,
        Self::IdentityUnreadable,
        Self::Impersonation,
        Self::SvidNotActive,
        Self::TenantMismatch,
        Self::GatewayClaimHeld,
        Self::GatewayClaimUnavailable,
    ];

    /// The QUIC application error code the gateway closes with.
    pub const fn close_code(self) -> u32 {
        match self {
            Self::NoControlStream => HELLO_REFUSED_NO_CONTROL_STREAM_CLOSE_CODE,
            Self::Unreadable => HELLO_REFUSED_UNREADABLE_CLOSE_CODE,
            Self::NotHello => HELLO_REFUSED_NOT_HELLO_CLOSE_CODE,
            Self::IdentityUnreadable => HELLO_REFUSED_IDENTITY_UNREADABLE_CLOSE_CODE,
            Self::Impersonation => HELLO_REFUSED_IMPERSONATION_CLOSE_CODE,
            Self::SvidNotActive => SVID_NOT_ACTIVE_CLOSE_CODE,
            Self::TenantMismatch => HELLO_REFUSED_TENANT_MISMATCH_CLOSE_CODE,
            Self::GatewayClaimHeld => HELLO_REFUSED_GATEWAY_CLAIM_HELD_CLOSE_CODE,
            Self::GatewayClaimUnavailable => HELLO_REFUSED_GATEWAY_CLAIM_UNAVAILABLE_CLOSE_CODE,
        }
    }

    /// A stable snake_case name for logs and the status surface.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoControlStream => "hello_refused_no_control_stream",
            Self::Unreadable => "hello_refused_unreadable",
            Self::NotHello => "hello_refused_not_hello",
            Self::IdentityUnreadable => "hello_refused_identity_unreadable",
            Self::Impersonation => "hello_refused_impersonation",
            Self::SvidNotActive => "svid_not_active",
            Self::TenantMismatch => "hello_refused_tenant_mismatch",
            Self::GatewayClaimHeld => "hello_refused_gateway_claim_held",
            Self::GatewayClaimUnavailable => "hello_refused_gateway_claim_unavailable",
        }
    }

    /// The fixed reason phrase the gateway closes with. It names the refusal
    /// and nothing else.
    pub const fn close_reason(self) -> &'static str {
        match self {
            Self::NoControlStream => "hello refused: control stream not opened",
            Self::Unreadable => "hello refused: unreadable control message",
            Self::NotHello => "hello refused: first control message is not a Hello",
            Self::IdentityUnreadable => "hello refused: no executor identity in the SVID",
            Self::Impersonation => "hello refused: executor id does not match the SVID",
            Self::SvidNotActive => HELLO_ACK_SVID_NOT_ACTIVE,
            Self::TenantMismatch => "hello refused: tenant mismatch",
            Self::GatewayClaimHeld => "hello refused: executor is owned by another gateway",
            Self::GatewayClaimUnavailable => "hello refused: gateway ownership is unavailable",
        }
    }

    /// The refusal a close code stands for, if it is one of these codes.
    pub fn from_close_code(code: u64) -> Option<Self> {
        Self::ALL.into_iter().find(|refusal| u64::from(refusal.close_code()) == code)
    }

    /// Whether the same executor, presenting the same identity and the same
    /// `Hello`, would meet this refusal again on every attempt: only a change
    /// of configuration or identity material can lift it. The other refusals
    /// are about the attempt (a lease another gateway holds expires, a
    /// database recovers, a lost connection is redialed). [`Self::SvidNotActive`]
    /// is not counted here: it has a recovery of its own, a re-mint.
    pub const fn is_persistent(self) -> bool {
        matches!(
            self,
            Self::Unreadable
                | Self::NotHello
                | Self::IdentityUnreadable
                | Self::Impersonation
                | Self::TenantMismatch
        )
    }
}

/// The executor renewed its SVID over the enrollment endpoint
/// (`specs/Executor-Enrollment.md` §3.7, "Renewal") and tells the gateway
/// that terminates its connection which serial it holds now.
///
/// The gateway adopts the serial for this connection only when it is an
/// active issuance of the very identity the connection authenticated as: the
/// same executor id, SPIFFE id, organization and scope. It then rebinds its
/// lease to the serial, so placement and every later check read the renewed
/// SVID, and the connection outlives the old certificate's expiry. Nothing
/// else about the connection changes; the next reconnect presents the new
/// certificate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvidRenewed {
    /// The renewed SVID's serial (lowercase hex, no separators).
    pub serial_hex: String,
}

/// An accepted [`SvidRenewed`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvidRenewalAccepted {}

/// A refused [`SvidRenewed`]. Every refusal carries the same `code`
/// ([`SVID_RENEWED_REFUSED_CODE`]); the reason is audited on the gateway.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SvidRenewalRefused {
    pub code: String,
}

/// The code of every [`SvidRenewalRefused`].
pub const SVID_RENEWED_REFUSED_CODE: &str = "svid_renewed_refused";

/// Redeem the single-use credential reference an `ExecuteAgent` command
/// carries (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived
/// secrets in durable payloads").
///
/// The executor sends it on a fresh bidirectional stream of its own
/// SVID-authenticated connection when it starts the run, and the gateway that
/// terminates the connection answers with [`CredentialsRedeemed`] or
/// [`CredentialRedemptionRefused`] on the same stream. The message names no
/// executor and no organization: the gateway takes both from the connection's
/// validated SVID, never from the peer, and redeems only a grant bound to that
/// executor, that organization and `command_id`. The reference is spent by the
/// first redemption, whatever its outcome for the caller.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RedeemCredentials {
    /// The durable command (the fencing `operation_id` the run was delivered
    /// with) whose reference this is.
    pub command_id: String,
    /// The opaque reference the command carried.
    pub reference: String,
}

impl std::fmt::Debug for RedeemCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedeemCredentials")
            .field("command_id", &self.command_id)
            .field("reference", &"<redacted>")
            .finish()
    }
}

/// The credentials a [`RedeemCredentials`] delivered. The wrapped types
/// redact every value in their `Debug` rendering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsRedeemed {
    pub bundle: ah_executor_control_proto::CredentialBundle,
}

/// A refused [`RedeemCredentials`]. The gateway answers every refusal the same
/// way (`code` [`ah_executor_control_proto::CREDENTIALS_REFUSED_CODE`]): an
/// unknown reference, a spent one, one bound to another executor or command,
/// an expired one and one whose command is no longer in flight are not told
/// apart to the peer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CredentialRedemptionRefused {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Ask the gateway for a recording-upload token for one session
/// (Self-Hosted-Fleet.md §3.5, "The executor's recording credential").
///
/// Sent by the executor on a fresh bidirectional stream of its own
/// SVID-authenticated connection; the gateway answers with
/// [`RecordingUploadTokenIssued`] or [`RecordingUploadTokenRefused`] on the
/// same stream. Like [`RedeemCredentials`] the message names no executor and
/// no organization: the gateway takes both from the connection's validated
/// SVID and issues a token only for a session the hub placed on that executor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IssueRecordingUploadToken {
    pub session_id: String,
}

/// Ask the gateway for a recording-upload token with the `session_import`
/// scope (Fleet-Session-Archive.md §3, "Authentication").
///
/// Sent by the executor on a fresh bidirectional stream of its own
/// SVID-authenticated connection; the gateway answers with
/// [`RecordingUploadTokenIssued`] or [`RecordingUploadTokenRefused`] on the
/// same stream. It has no fields: the token names no session, and the gateway
/// takes the executor id, the organization and the owner from the
/// connection's validated SVID, never from the peer. The token lets the
/// executor register its imported sessions (`POST /api/v1/sessions/import`)
/// and upload their recordings, and nothing else.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IssueSessionImportToken {}

/// Ask the gateway for a recording-upload token with the
/// `chat_history_import` scope (`specs/Hub-Synced-Session-Search.md` § "How a
/// device obtains the import token").
///
/// Sent by the executor on a fresh bidirectional stream of its own
/// SVID-authenticated connection; the gateway answers with
/// [`RecordingUploadTokenIssued`] or [`RecordingUploadTokenRefused`] on the
/// same stream. It has no fields: the token names no session, and the gateway
/// takes the executor id and the organization from the connection's validated
/// SVID, never from the peer. The token admits the hub's chat-history
/// ingestion route (`POST /api/v1/chat-history/import`) and nothing else; a
/// multi-tenant server, which does not serve that route, refuses it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IssueChatHistoryImportToken {}

/// The token an [`IssueRecordingUploadToken`] produced, presented as
/// `Authorization: AhRecordingToken <token>` on the session's recording
/// append/finalize routes only.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingUploadTokenIssued {
    pub token: String,
    /// Seconds until the token expires; the executor asks again after that.
    pub expires_in_secs: u64,
}

impl std::fmt::Debug for RecordingUploadTokenIssued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingUploadTokenIssued")
            .field("token", &"<redacted>")
            .field("expires_in_secs", &self.expires_in_secs)
            .finish()
    }
}

/// A refused [`IssueRecordingUploadToken`]. Every refusal carries the same
/// `code` (`recording_upload_refused`); the reason is audited on the hub.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingUploadTokenRefused {
    pub code: String,
}

/// Attach to a session's live terminal over the enrollment channel.
///
/// Carries only what the executor needs to resolve and size the attachment.
/// The follower frames that follow are NOT described here: the stream becomes
/// a byte pipe after the answer, which is what keeps the protocol
/// single-sourced in `ah-passthrough-protocol` and means a future frame type
/// needs no change on this path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachSessionTerminal {
    pub session_id: String,
    /// Which execution within the session. `None` means the live leader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    /// `"rw"` or `"ro"`. Resolved server-side, and enforced AGAIN by the
    /// executor: it drops keystrokes on a read-only stream rather than
    /// trusting this field to have been set honestly.
    pub mode: String,
    /// `"from_last_clear"` (default), `"none"`, or `"bytes:<n>"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog: Option<String>,
    pub cols: u16,
    pub rows: u16,
    /// The connection generation this attach belongs to.
    ///
    /// Echoed back on the stream so frames from a superseded transport are
    /// fenced: a reconnect that raced an in-flight attach must not have its
    /// output mixed into the new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_epoch: Option<u64>,
}

/// The executor accepted an attach.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachOk {
    /// The execution actually attached to, which the caller may not have named.
    pub execution_id: String,
    /// The negotiated PTY size — the smallest across live attachments, so it
    /// may differ from what this client asked for.
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_epoch: Option<u64>,
}

/// The executor refused an attach.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachErr {
    /// `session_not_found`, `no_live_execution`, or `already_terminal`.
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ControlMessage {
    /// Extract the org_id from this control message, if present.
    ///
    /// Used by the access point to validate tenant binding.
    ///
    /// Note: Tunnel messages (OpenTunnel, TunnelReady, TunnelError) do not carry
    /// org_id as they are sent on streams that are already authenticated by
    /// the connection-level tenant binding.
    pub fn org_id(&self) -> Option<&str> {
        match self {
            ControlMessage::Hello(h) => Some(&h.authz_context.org_id),
            ControlMessage::HelloAck(ack) => Some(&ack.org_id),
            ControlMessage::Heartbeat(hb) => Some(&hb.authz_context.org_id),
            ControlMessage::Goodbye(g) => Some(&g.authz_context.org_id),
            // Tunnel messages don't carry org_id - the connection itself is tenant-bound
            ControlMessage::OpenTunnel(_) => None,
            ControlMessage::TunnelReady(_) => None,
            ControlMessage::TunnelError(_) => None,
            // FeaturesReannounce messages ride the already-authenticated
            // control stream and don't carry org_id (M8.e).
            ControlMessage::FeaturesReannounceRequest(_) => None,
            ControlMessage::FeaturesReannounceResponse(_) => None,
            // Attach messages ride a stream the connection already
            // tenant-bound, exactly as the tunnel messages do. Carrying an
            // org_id here would invite trusting it.
            ControlMessage::AttachSessionTerminal(_) => None,
            ControlMessage::AttachOk(_) => None,
            ControlMessage::AttachErr(_) => None,
            // A redemption is bound to the connection's validated SVID; a
            // tenant field the peer supplies would invite trusting it.
            ControlMessage::RedeemCredentials(_) => None,
            ControlMessage::CredentialsRedeemed(_) => None,
            ControlMessage::CredentialRedemptionRefused(_) => None,
            // Bound to the connection's validated SVID, like a redemption.
            ControlMessage::IssueRecordingUploadToken(_) => None,
            ControlMessage::RecordingUploadTokenIssued(_) => None,
            ControlMessage::RecordingUploadTokenRefused(_) => None,
            ControlMessage::IssueSessionImportToken(_) => None,
            ControlMessage::IssueChatHistoryImportToken(_) => None,
            // Bound to the connection's validated SVID, like a redemption: the
            // gateway stores the observations under the SVID's organization.
            ControlMessage::ReportAccountLimitObservations(_) => None,
            ControlMessage::AccountLimitObservationsReported(_) => None,
            ControlMessage::AccountLimitObservationsRefused(_) => None,
            // A renewal names a serial the gateway checks against the
            // connection's own validated identity; it carries no tenant.
            ControlMessage::SvidRenewed(_) => None,
            ControlMessage::SvidRenewalAccepted(_) => None,
            ControlMessage::SvidRenewalRefused(_) => None,
        }
    }

    /// Validate that this message matches the expected tenant.
    ///
    /// # Security
    ///
    /// The access point MUST call this on every received control message
    /// to prevent tenant spoofing attacks.
    ///
    /// Note: Tunnel messages always pass validation as they don't carry org_id.
    /// The tenant is validated at the connection level when the Hello message is received.
    pub fn validate_tenant(&self, expected_tenant_id: &str) -> Result<(), TenantValidationError> {
        match self {
            ControlMessage::Hello(h) => h.validate_tenant(expected_tenant_id),
            ControlMessage::HelloAck(ack) => {
                if ack.org_id != expected_tenant_id {
                    return Err(TenantValidationError::Mismatch {
                        expected: expected_tenant_id.to_string(),
                        actual: ack.org_id.clone(),
                    });
                }
                Ok(())
            }
            ControlMessage::Heartbeat(hb) => hb.validate_tenant(expected_tenant_id),
            ControlMessage::Goodbye(g) => {
                if !g.authz_context.matches_tenant(expected_tenant_id) {
                    return Err(TenantValidationError::Mismatch {
                        expected: expected_tenant_id.to_string(),
                        actual: g.authz_context.org_id.clone(),
                    });
                }
                Ok(())
            }
            // Tunnel messages don't need tenant validation - the connection is already validated
            ControlMessage::OpenTunnel(_) => Ok(()),
            ControlMessage::TunnelReady(_) => Ok(()),
            ControlMessage::TunnelError(_) => Ok(()),
            // FeaturesReannounce messages similarly ride an
            // already-authenticated connection (M8.e).
            ControlMessage::FeaturesReannounceRequest(_) => Ok(()),
            ControlMessage::FeaturesReannounceResponse(_) => Ok(()),
            // Attach messages ride the already-authenticated stream, as the
            // tunnel messages do: the tenant was bound when the connection was
            // established, and re-deriving it from a field the peer supplies
            // would weaken that, not strengthen it.
            ControlMessage::AttachSessionTerminal(_) => Ok(()),
            ControlMessage::AttachOk(_) => Ok(()),
            ControlMessage::AttachErr(_) => Ok(()),
            ControlMessage::RedeemCredentials(_) => Ok(()),
            ControlMessage::CredentialsRedeemed(_) => Ok(()),
            ControlMessage::CredentialRedemptionRefused(_) => Ok(()),
            ControlMessage::IssueRecordingUploadToken(_) => Ok(()),
            ControlMessage::RecordingUploadTokenIssued(_) => Ok(()),
            ControlMessage::RecordingUploadTokenRefused(_) => Ok(()),
            ControlMessage::IssueSessionImportToken(_) => Ok(()),
            ControlMessage::IssueChatHistoryImportToken(_) => Ok(()),
            ControlMessage::ReportAccountLimitObservations(_) => Ok(()),
            ControlMessage::AccountLimitObservationsReported(_) => Ok(()),
            ControlMessage::AccountLimitObservationsRefused(_) => Ok(()),
            ControlMessage::SvidRenewed(_) => Ok(()),
            ControlMessage::SvidRenewalAccepted(_) => Ok(()),
            ControlMessage::SvidRenewalRefused(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The redemption messages carry no tenant (the connection's SVID is the
    /// only authority), keep their wire tags, and never render a reference or
    /// a credential value in `Debug` output.
    #[test]
    fn credential_redemption_messages_round_trip_and_redact() {
        let redeem = ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id: "cmd-1".to_string(),
            reference: "ahcr1.secret-reference".to_string(),
        });
        let json = serde_json::to_string(&redeem).expect("serialize");
        assert!(json.contains("\"type\":\"redeem-credentials\""), "{json}");
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            redeem
        );
        assert_eq!(redeem.org_id(), None);
        assert!(redeem.validate_tenant("any-org").is_ok());
        let rendered = format!("{redeem:?}");
        assert!(rendered.contains("cmd-1") && !rendered.contains("secret-reference"));

        let granted = ControlMessage::CredentialsRedeemed(CredentialsRedeemed {
            bundle: ah_executor_control_proto::CredentialBundle {
                credential_env: vec![ah_executor_control_proto::AgentCredentialEnv {
                    name: "AH_SDK_TOKEN".to_string(),
                    value: "secret-token".to_string(),
                }],
                credential_files: Vec::new(),
            },
        });
        let json = serde_json::to_string(&granted).expect("serialize");
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            granted
        );
        assert!(!format!("{granted:?}").contains("secret-token"));
    }

    /// Self-Hosted-Fleet M5: the recording-upload token messages carry no
    /// tenant, keep their wire tags, and never render the token in `Debug`.
    #[test]
    fn recording_upload_token_messages_round_trip_and_redact() {
        let ask = ControlMessage::IssueRecordingUploadToken(IssueRecordingUploadToken {
            session_id: "sess-1".to_string(),
        });
        let json = serde_json::to_string(&ask).expect("serialize");
        assert!(
            json.contains("\"type\":\"issue-recording-upload-token\""),
            "{json}"
        );
        assert!(json.contains("\"sessionId\":\"sess-1\""), "{json}");
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            ask
        );
        assert_eq!(ask.org_id(), None);
        assert!(ask.validate_tenant("any-org").is_ok());

        let issued = ControlMessage::RecordingUploadTokenIssued(RecordingUploadTokenIssued {
            token: "secret-recording-token".to_string(),
            expires_in_secs: 3600,
        });
        let json = serde_json::to_string(&issued).expect("serialize");
        assert!(
            json.contains("\"type\":\"recording-upload-token-issued\""),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            issued
        );
        assert!(!format!("{issued:?}").contains("secret-recording-token"));

        let refused = ControlMessage::RecordingUploadTokenRefused(RecordingUploadTokenRefused {
            code: "recording_upload_refused".to_string(),
        });
        let json = serde_json::to_string(&refused).expect("serialize");
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            refused
        );
    }

    /// Fleet-Session-Archive FSA4: the session-import token request has no
    /// fields and carries no tenant; its wire tag is stable.
    #[test]
    fn session_import_token_request_round_trips_without_fields() {
        let ask = ControlMessage::IssueSessionImportToken(IssueSessionImportToken {});
        let json = serde_json::to_string(&ask).expect("serialize");
        assert_eq!(json, r#"{"type":"issue-session-import-token"}"#);
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            ask
        );
        assert_eq!(ask.org_id(), None);
        assert!(ask.validate_tenant("any-org").is_ok());
    }

    /// HSS6: the chat-history import token request has no fields and carries
    /// no tenant; its wire tag is stable and differs from the session
    /// import's.
    #[test]
    fn chat_history_import_token_request_round_trips_without_fields() {
        let ask = ControlMessage::IssueChatHistoryImportToken(IssueChatHistoryImportToken {});
        let json = serde_json::to_string(&ask).expect("serialize");
        assert_eq!(json, r#"{"type":"issue-chat-history-import-token"}"#);
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            ask
        );
        assert_ne!(
            serde_json::from_str::<ControlMessage>(r#"{"type":"issue-session-import-token"}"#)
                .expect("decode"),
            ask
        );
        assert_eq!(ask.org_id(), None);
        assert!(ask.validate_tenant("any-org").is_ok());
    }

    /// Account Limits AL17: the executor's report and its two answers keep
    /// their wire tags and carry no tenant (the connection's SVID is the only
    /// authority for the organization and the device).
    #[test]
    fn account_limit_report_messages_round_trip_without_a_tenant() {
        let report = ControlMessage::ReportAccountLimitObservations(
            ah_executor_control_proto::ReportAccountLimitObservations {
                executor_id: "exec-1".to_string(),
                batch: serde_json::json!({"sent_at_ms": 5, "observations": []}),
            },
        );
        let json = serde_json::to_string(&report).expect("serialize");
        assert!(
            json.contains("\"type\":\"report-account-limit-observations\""),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            report
        );
        assert_eq!(report.org_id(), None);
        assert!(report.validate_tenant("any-org").is_ok());
        let reported = ControlMessage::AccountLimitObservationsReported(
            ah_executor_control_proto::AccountLimitObservationsReported {
                acked_through_seq: 3,
                clock_skew_ms: -40,
                accepted: Vec::new(),
            },
        );
        let json = serde_json::to_string(&reported).expect("serialize");
        assert_eq!(
            json,
            r#"{"type":"account-limit-observations-reported","ackedThroughSeq":3,"clockSkewMs":-40}"#
        );
        let refused = ControlMessage::AccountLimitObservationsRefused(
            ah_executor_control_proto::AccountLimitObservationsRefused::local_seq_conflict(9),
        );
        let json = serde_json::to_string(&refused).expect("serialize");
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&json).expect("decode"),
            refused
        );
    }

    #[test]
    fn test_authz_context_creation() {
        let ctx = AuthzContext::new("tenant-123")
            .with_project("project-456")
            .with_role("executor");

        assert_eq!(ctx.org_id, "tenant-123");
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
        assert_eq!(hello.authz_context.org_id, "tenant-123");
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

        assert_eq!(hello.org_id(), Some("tenant-123"));
        assert_eq!(heartbeat.org_id(), Some("tenant-123"));
        assert_eq!(goodbye.org_id(), Some("tenant-123"));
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

    // =========================================================================
    // Tunnel Message Tests
    // =========================================================================

    #[test]
    fn test_open_tunnel_ssh() {
        let tunnel = OpenTunnel::ssh();
        assert_eq!(tunnel.target_host, "127.0.0.1");
        assert_eq!(tunnel.target_port, 22);
        assert_eq!(tunnel.reason, Some("ssh".to_string()));
        assert!(tunnel.is_localhost());
    }

    #[test]
    fn test_open_tunnel_custom() {
        let tunnel = OpenTunnel::new("192.168.1.1", 8080).with_reason("http");
        assert_eq!(tunnel.target_host, "192.168.1.1");
        assert_eq!(tunnel.target_port, 8080);
        assert_eq!(tunnel.reason, Some("http".to_string()));
        assert!(!tunnel.is_localhost());
    }

    #[test]
    fn test_open_tunnel_is_localhost() {
        // localhost variations
        assert!(OpenTunnel::new("localhost", 22).is_localhost());
        assert!(OpenTunnel::new("127.0.0.1", 22).is_localhost());
        assert!(OpenTunnel::new("::1", 22).is_localhost());

        // Non-localhost
        assert!(!OpenTunnel::new("192.168.1.1", 22).is_localhost());
        assert!(!OpenTunnel::new("example.com", 22).is_localhost());
    }

    #[test]
    fn test_tunnel_ready() {
        let ready = TunnelReady::new("127.0.0.1:22");
        assert_eq!(ready.connected_to, "127.0.0.1:22");
    }

    #[test]
    fn test_tunnel_error_variants() {
        let err1 = TunnelError::new("generic error");
        assert_eq!(err1.reason, "generic error");
        assert!(err1.code.is_none());

        let err2 = TunnelError::connection_refused("localhost:22");
        assert!(err2.reason.contains("connection refused"));
        assert_eq!(err2.code, Some("ECONNREFUSED".to_string()));

        let err3 = TunnelError::permission_denied("not authorized");
        assert_eq!(err3.reason, "not authorized");
        assert_eq!(err3.code, Some("EPERM".to_string()));

        let err4 = TunnelError::target_not_allowed("192.168.1.1:22");
        assert!(err4.reason.contains("not allowed"));
        assert_eq!(err4.code, Some("EACCES".to_string()));

        let err5 = TunnelError::new("custom").with_code("CUSTOM_CODE");
        assert_eq!(err5.code, Some("CUSTOM_CODE".to_string()));
    }

    #[test]
    fn test_tunnel_message_serialization() {
        // OpenTunnel
        let open = ControlMessage::OpenTunnel(OpenTunnel::ssh());
        let json = serde_json::to_string(&open).unwrap();
        assert!(json.contains("open-tunnel"));
        assert!(json.contains("127.0.0.1"));
        assert!(json.contains("22"));

        let deserialized: ControlMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, open);

        // TunnelReady
        let ready = ControlMessage::TunnelReady(TunnelReady::new("127.0.0.1:22"));
        let json = serde_json::to_string(&ready).unwrap();
        assert!(json.contains("tunnel-ready"));

        let deserialized: ControlMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ready);

        // TunnelError
        let error = ControlMessage::TunnelError(TunnelError::connection_refused("localhost:22"));
        let json = serde_json::to_string(&error).unwrap();
        assert!(json.contains("tunnel-error"));
        assert!(json.contains("ECONNREFUSED"));

        let deserialized: ControlMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, error);
    }

    #[test]
    fn test_tunnel_messages_no_tenant_id() {
        // Tunnel messages should return None for org_id
        let open = ControlMessage::OpenTunnel(OpenTunnel::ssh());
        assert_eq!(open.org_id(), None);

        let ready = ControlMessage::TunnelReady(TunnelReady::new("127.0.0.1:22"));
        assert_eq!(ready.org_id(), None);

        let error = ControlMessage::TunnelError(TunnelError::new("error"));
        assert_eq!(error.org_id(), None);
    }

    #[test]
    fn test_tunnel_messages_tenant_validation_always_passes() {
        // Tunnel messages always pass tenant validation since they are
        // sent on already-authenticated connections
        let open = ControlMessage::OpenTunnel(OpenTunnel::ssh());
        assert!(open.validate_tenant("any-tenant").is_ok());

        let ready = ControlMessage::TunnelReady(TunnelReady::new("127.0.0.1:22"));
        assert!(ready.validate_tenant("any-tenant").is_ok());

        let error = ControlMessage::TunnelError(TunnelError::new("error"));
        assert!(error.validate_tenant("any-tenant").is_ok());
    }

    // =========================================================================
    // M8.d: Hello extension — features + feature_set_hash
    // =========================================================================

    fn sample_features() -> Vec<ah_domain_types::executor_features::FeatureDescriptor> {
        use ah_domain_types::executor_features::{
            FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
        };
        use std::collections::BTreeMap;

        let mut browser_attrs = BTreeMap::new();
        browser_attrs.insert(
            "engines".to_string(),
            serde_json::json!(["chromium", "firefox"]),
        );
        browser_attrs.insert("headed".to_string(), serde_json::json!(true));

        let mut kvm_attrs = BTreeMap::new();
        kvm_attrs.insert("nested_virt".to_string(), serde_json::json!(true));
        kvm_attrs.insert("kernel_min".to_string(), serde_json::json!("5.10"));

        vec![
            FeatureDescriptor {
                name: FeatureName::new("browser.automation").unwrap(),
                version: "1.2.0".to_string(),
                attributes: browser_attrs,
                scope: FeatureScope::PerSessionAccount { max_concurrent: 4 },
                health: FeatureHealth::Available,
            },
            FeatureDescriptor {
                name: FeatureName::new("vm.kvm").unwrap(),
                version: "1.0.0".to_string(),
                attributes: kvm_attrs,
                scope: FeatureScope::SystemWide,
                health: FeatureHealth::Degraded {
                    reason: "nested-virt disabled in BIOS".to_string(),
                },
            },
        ]
    }

    /// Regression: existing Hello messages produced before M8.d (i.e. without
    /// `features` or `feature_set_hash` on the wire) must still deserialize
    /// into the new struct shape, with `features = []` and
    /// `feature_set_hash = 0`. This protects rolling upgrades where one side
    /// of the QUIC control connection is older than the other.
    #[test]
    fn hello_pre_m8d_json_still_deserializes() {
        let legacy_json = r#"{
            "executor_id": "executor-legacy",
            "version": "1.0.0",
            "authz_context": {
                "org_id": "tenant-123",
                "project_id": null,
                "role": null
            },
            "resources": {"cpu": "4"},
            "labels": {"os": "linux"},
            "connected_at": "2026-06-08T12:00:00Z"
        }"#;

        let hello: Hello = serde_json::from_str(legacy_json)
            .expect("legacy Hello (no features / no feature_set_hash) must still deserialize");
        assert_eq!(hello.executor_id, "executor-legacy");
        assert_eq!(hello.authz_context.org_id, "tenant-123");
        assert!(
            hello.features.is_empty(),
            "missing `features` must default to an empty Vec"
        );
        assert_eq!(
            hello.feature_set_hash, 0,
            "missing `feature_set_hash` must default to 0"
        );

        // Same property must hold inside the ControlMessage envelope.
        let envelope_json = r#"{
            "type": "hello",
            "executor_id": "executor-legacy",
            "version": "1.0.0",
            "authz_context": {"org_id": "tenant-123", "project_id": null, "role": null},
            "resources": {},
            "labels": {},
            "connected_at": "2026-06-08T12:00:00Z"
        }"#;
        let envelope: ControlMessage = serde_json::from_str(envelope_json)
            .expect("legacy ControlMessage::Hello must still deserialize");
        match envelope {
            ControlMessage::Hello(h) => {
                assert!(h.features.is_empty());
                assert_eq!(h.feature_set_hash, 0);
            }
            other => panic!("expected Hello variant, got {other:?}"),
        }
    }

    /// A Hello populated via `with_features` must JSON-round-trip without
    /// loss: deserialized form equals the source, and re-encoding it yields
    /// byte-identical JSON (the canonical form is stable, so the same
    /// in-memory value always produces the same bytes).
    #[test]
    fn hello_with_features_round_trips_json() {
        use ah_domain_types::executor_features::feature_set_hash;

        let features = sample_features();
        let expected_hash = feature_set_hash(&features);

        let hello = Hello::new("executor-1", AuthzContext::new("tenant-123"))
            .with_resource("cpu", "8")
            .with_label("os", "linux")
            .with_features(features.clone());

        assert_eq!(
            hello.feature_set_hash, expected_hash,
            "with_features must auto-populate feature_set_hash from feature_set_hash()"
        );

        let encoded = serde_json::to_string(&hello).expect("encode JSON");
        let decoded: Hello = serde_json::from_str(&encoded).expect("decode JSON");
        assert_eq!(decoded, hello);

        let reencoded = serde_json::to_string(&decoded).expect("re-encode JSON");
        assert_eq!(
            reencoded, encoded,
            "JSON round-trip must be byte-identical (canonical form stable)"
        );

        // Tag-discriminated envelope round-trips too.
        let envelope = ControlMessage::Hello(hello.clone());
        let env_json = serde_json::to_string(&envelope).expect("encode envelope JSON");
        let env_back: ControlMessage =
            serde_json::from_str(&env_json).expect("decode envelope JSON");
        assert_eq!(env_back, envelope);
    }

    /// Postcard (a non-self-describing binary serializer) must also round-trip
    /// the extended Hello. This proves the new fields don't depend on
    /// `serialize_any` — important because the attribute bag inside
    /// `FeatureDescriptor` switches to a JSON-bytes envelope for binary
    /// formats (M8.a contract). Byte identity holds: re-encoding the decoded
    /// value yields exactly the same bytes.
    #[test]
    fn hello_with_features_round_trips_postcard() {
        let features = sample_features();
        let hello = Hello::new("executor-binary", AuthzContext::new("tenant-binary"))
            .with_features(features);

        let bytes = postcard::to_allocvec(&hello).expect("encode postcard");
        let decoded: Hello = postcard::from_bytes(&bytes).expect("decode postcard");
        assert_eq!(decoded, hello);

        let rebytes = postcard::to_allocvec(&decoded).expect("re-encode postcard");
        assert_eq!(rebytes, bytes, "postcard round-trip must be byte-identical");
    }

    // =========================================================================
    // M8.e: Heartbeat extension + FeaturesReannounce RPC
    // =========================================================================

    /// Build a sample FeatureHealthDiff for tests. Two changes — one to
    /// Degraded, one back to Available — exercise both the
    /// reason-carrying and reason-less health shapes.
    fn sample_health_diff() -> FeatureHealthDiff {
        use ah_domain_types::executor_features::{FeatureHealth, FeatureName};
        FeatureHealthDiff::new()
            .with_change(
                FeatureName::new("browser.automation").unwrap(),
                FeatureHealth::Degraded {
                    reason: "chromium binary missing".to_string(),
                },
            )
            .with_change(
                FeatureName::new("vm.kvm").unwrap(),
                FeatureHealth::Available,
            )
    }

    /// Regression: existing Heartbeat messages produced before M8.e
    /// (i.e. without `feature_set_hash` or `feature_health_diff` on the
    /// wire) must still deserialize into the new struct shape, with
    /// both new fields at their defaults. Protects rolling upgrades
    /// where the executor side is older than the access point.
    #[test]
    fn heartbeat_pre_m8e_json_still_deserializes() {
        let legacy_json = r#"{
            "authz_context": {
                "org_id": "tenant-123",
                "project_id": null,
                "role": null
            },
            "running_tasks": 2,
            "load": 0.5,
            "free_slots": 8,
            "timestamp": "2026-06-08T12:00:00Z"
        }"#;

        let hb: Heartbeat = serde_json::from_str(legacy_json).expect(
            "legacy Heartbeat (no feature_set_hash / no feature_health_diff) must still deserialize",
        );
        assert_eq!(hb.running_tasks, 2);
        assert_eq!(hb.free_slots, 8);
        assert_eq!(hb.load, Some(0.5));
        assert_eq!(
            hb.feature_set_hash, 0,
            "missing `feature_set_hash` must default to 0"
        );
        assert!(
            hb.feature_health_diff.is_none(),
            "missing `feature_health_diff` must default to None"
        );

        // Same property must hold inside the ControlMessage envelope.
        let envelope_json = r#"{
            "type": "heartbeat",
            "authz_context": {"org_id": "tenant-123", "project_id": null, "role": null},
            "running_tasks": 0,
            "load": null,
            "free_slots": 4,
            "timestamp": "2026-06-08T12:00:00Z"
        }"#;
        let envelope: ControlMessage = serde_json::from_str(envelope_json)
            .expect("legacy ControlMessage::Heartbeat must still deserialize");
        match envelope {
            ControlMessage::Heartbeat(hb) => {
                assert_eq!(hb.feature_set_hash, 0);
                assert!(hb.feature_health_diff.is_none());
            }
            other => panic!("expected Heartbeat variant, got {other:?}"),
        }
    }

    /// JSON round-trip for a Heartbeat carrying both a non-zero
    /// `feature_set_hash` and a populated `feature_health_diff`.
    /// Verifies the new fields survive encode/decode through the
    /// canonical wire form and that re-encoding the decoded value
    /// yields byte-identical JSON.
    #[test]
    fn heartbeat_with_health_diff_round_trips_json() {
        let hb = Heartbeat::new(AuthzContext::new("tenant-123"), 1, 7)
            .with_load(0.25)
            .with_feature_set_hash(0xdead_beef_cafe_babe)
            .with_health_diff(sample_health_diff());

        let encoded = serde_json::to_string(&hb).expect("encode Heartbeat JSON");
        let decoded: Heartbeat = serde_json::from_str(&encoded).expect("decode Heartbeat JSON");
        assert_eq!(decoded, hb);
        let reencoded = serde_json::to_string(&decoded).expect("re-encode JSON");
        assert_eq!(
            reencoded, encoded,
            "JSON round-trip must be byte-identical (canonical form stable)"
        );

        // Round-trip via the envelope too.
        let envelope = ControlMessage::Heartbeat(hb.clone());
        let env_json = serde_json::to_string(&envelope).expect("encode envelope JSON");
        let env_back: ControlMessage =
            serde_json::from_str(&env_json).expect("decode envelope JSON");
        assert_eq!(env_back, envelope);
    }

    /// Postcard round-trip for an extended Heartbeat. Mirrors the
    /// `hello_with_features_round_trips_postcard` contract — the new
    /// fields must not depend on `serialize_any` so that binary formats
    /// can transport heartbeats.
    #[test]
    fn heartbeat_with_health_diff_round_trips_postcard() {
        let hb = Heartbeat::new(AuthzContext::new("tenant-bin"), 0, 4)
            .with_feature_set_hash(0x0123_4567_89ab_cdef)
            .with_health_diff(sample_health_diff());

        let bytes = postcard::to_allocvec(&hb).expect("encode postcard");
        let decoded: Heartbeat = postcard::from_bytes(&bytes).expect("decode postcard");
        assert_eq!(decoded, hb);
        let rebytes = postcard::to_allocvec(&decoded).expect("re-encode postcard");
        assert_eq!(rebytes, bytes, "postcard round-trip must be byte-identical");
    }

    /// FeaturesReannounce request + response round-trip via JSON, both
    /// bare and through the ControlMessage envelope. Verifies the
    /// envelope tag rename + the field shape match the spec.
    #[test]
    fn features_reannounce_round_trips_json() {
        // Request side: bare round-trip.
        let req = FeaturesReannounceRequest::hash_mismatch("executor-1");
        let req_json = serde_json::to_string(&req).expect("encode request");
        let req_back: FeaturesReannounceRequest =
            serde_json::from_str(&req_json).expect("decode request");
        assert_eq!(req_back, req);

        // Round-trip through the envelope; the kebab-case tag must be
        // stable and match the spec wording.
        let env_req = ControlMessage::FeaturesReannounceRequest(req.clone());
        let env_req_json = serde_json::to_string(&env_req).expect("encode envelope request");
        assert!(
            env_req_json.contains("features-reannounce-request"),
            "envelope tag must be kebab-case `features-reannounce-request`, got: {env_req_json}"
        );
        let env_req_back: ControlMessage =
            serde_json::from_str(&env_req_json).expect("decode envelope request");
        assert_eq!(env_req_back, env_req);

        // Response side: build from a feature set; the hash should
        // match what feature_set_hash computes over the same input.
        let features = sample_features();
        let resp = FeaturesReannounceResponse::from_features(features.clone());
        assert_eq!(
            resp.feature_set_hash,
            ah_domain_types::executor_features::feature_set_hash(&features)
        );

        let resp_json = serde_json::to_string(&resp).expect("encode response");
        let resp_back: FeaturesReannounceResponse =
            serde_json::from_str(&resp_json).expect("decode response");
        assert_eq!(resp_back, resp);

        let env_resp = ControlMessage::FeaturesReannounceResponse(resp.clone());
        let env_resp_json = serde_json::to_string(&env_resp).expect("encode envelope response");
        assert!(
            env_resp_json.contains("features-reannounce-response"),
            "envelope tag must be kebab-case `features-reannounce-response`, got: {env_resp_json}"
        );
        let env_resp_back: ControlMessage =
            serde_json::from_str(&env_resp_json).expect("decode envelope response");
        assert_eq!(env_resp_back, env_resp);
    }

    /// FeaturesReannounce messages do not carry a org_id (they ride
    /// on the already-authenticated control connection). `org_id()`
    /// returns `None`, and `validate_tenant` always succeeds —
    /// mirroring the OpenTunnel/TunnelReady/TunnelError contract.
    #[test]
    fn features_reannounce_envelope_has_no_tenant_id() {
        let req = ControlMessage::FeaturesReannounceRequest(
            FeaturesReannounceRequest::hash_mismatch("executor-1"),
        );
        assert_eq!(req.org_id(), None);
        assert!(req.validate_tenant("any-tenant").is_ok());

        let resp = ControlMessage::FeaturesReannounceResponse(
            FeaturesReannounceResponse::from_features(sample_features()),
        );
        assert_eq!(resp.org_id(), None);
        assert!(resp.validate_tenant("any-tenant").is_ok());
    }

    /// Fleet Connect M3: the executor's whole revocation-recovery decision
    /// hangs off this classifier, so it must say "re-run the mint" for the
    /// refusal the access point actually sends and for the older/differently
    /// worded variants it might meet across a version skew — and must NOT say
    /// it for an ordinary per-attempt rejection.
    #[test]
    fn hello_ack_svid_refusal_is_told_apart_from_a_transient_rejection() {
        assert!(hello_ack_refused_for_svid(Some(HELLO_ACK_SVID_NOT_ACTIVE)));
        assert!(hello_ack_refused_for_svid(Some(&format!(
            "rejecting executor: {HELLO_ACK_SVID_NOT_ACTIVE} (serial 00ff)"
        ))));
        // Version skew: an access point wording it differently still has to be
        // classified as an identity refusal, because a missed one leaves the
        // machine out of the fleet until a human intervenes.
        assert!(hello_ack_refused_for_svid(Some(
            "executor SVID has been REVOKED"
        )));
        assert!(hello_ack_refused_for_svid(Some("SVID is unknown here")));

        // …and the things that are not identity refusals must not trigger a
        // mint: a spurious re-mint burns the user's §2.4.5 rate-limit budget.
        assert!(!hello_ack_refused_for_svid(None));
        assert!(!hello_ack_refused_for_svid(Some("")));
        assert!(!hello_ack_refused_for_svid(Some(
            "executor tenant mismatch: expected org-a"
        )));
        assert!(!hello_ack_refused_for_svid(Some(
            "gateway claim is held by another node"
        )));
    }

    /// The Hello refusal close codes are part of the wire contract
    /// (`specs/Executor-Enrollment.md` §4.2.1): their values, names and
    /// reasons are pinned, each code is distinct, each maps back to its
    /// refusal, and every reason is short fixed text.
    #[test]
    fn hello_refusal_close_codes_are_distinct_and_round_trip() {
        assert_eq!(SVID_NOT_ACTIVE_CLOSE_CODE, 0x5356_4944);
        assert_eq!(
            HelloRefusal::ALL.map(|refusal| (refusal.close_code(), refusal.name())),
            [
                (0x4852_4353, "hello_refused_no_control_stream"),
                (0x4852_5244, "hello_refused_unreadable"),
                (0x4852_4e48, "hello_refused_not_hello"),
                (0x4852_4944, "hello_refused_identity_unreadable"),
                (0x4852_494d, "hello_refused_impersonation"),
                (0x5356_4944, "svid_not_active"),
                (0x4852_544e, "hello_refused_tenant_mismatch"),
                (0x4852_4748, "hello_refused_gateway_claim_held"),
                (0x4852_4755, "hello_refused_gateway_claim_unavailable"),
            ]
        );
        let mut codes: Vec<u32> = HelloRefusal::ALL.map(HelloRefusal::close_code).to_vec();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(
            codes.len(),
            HelloRefusal::ALL.len(),
            "codes must be distinct"
        );
        for refusal in HelloRefusal::ALL {
            assert_eq!(
                HelloRefusal::from_close_code(u64::from(refusal.close_code())),
                Some(refusal)
            );
            let reason = refusal.close_reason();
            assert!(reason.len() <= 64 && reason.is_ascii(), "{reason:?}");
        }
        assert_eq!(
            HelloRefusal::SvidNotActive.close_reason(),
            HELLO_ACK_SVID_NOT_ACTIVE
        );
        assert_eq!(HelloRefusal::from_close_code(0), None);
        assert_eq!(HelloRefusal::from_close_code(0x4842_0007), None);
        // Only refusals no retry can lift are persistent; the identity refusal
        // has its own recovery (a re-mint).
        assert!(HelloRefusal::TenantMismatch.is_persistent());
        assert!(HelloRefusal::Impersonation.is_persistent());
        assert!(!HelloRefusal::GatewayClaimHeld.is_persistent());
        assert!(!HelloRefusal::SvidNotActive.is_persistent());
    }

    /// A heartbeat carrying every Signal 1 counter (§6.7 `ResourceUsage`)
    /// survives the `ControlMessage` envelope unchanged, and re-encodes to
    /// the same bytes.
    #[test]
    fn heartbeat_with_resource_usage_round_trips_json() {
        use crate::resource_usage::{
            CpuTimes, DataRootUsage, LoadAverages, MemoryUsage, PressureTotals,
        };
        let usage = ResourceUsage {
            logical_cores: Some(16),
            cpu: Some(CpuTimes {
                busy_millis: 10_000_000,
                idle_millis: 30_000_000,
                saturated_millis: 120_000,
            }),
            cgroup_pressure: Some(PressureTotals {
                cpu_some_micros: 7_000_000,
                io_some_micros: 300_000,
            }),
            host_pressure: Some(PressureTotals {
                cpu_some_micros: 9_000_000,
                io_some_micros: 400_000,
            }),
            load_average: Some(LoadAverages {
                one: 3.5,
                five: 2.25,
                fifteen: 1.0,
            }),
            memory: Some(MemoryUsage {
                total_bytes: 64 << 30,
                available_bytes: 20 << 30,
            }),
            data_roots: vec![DataRootUsage {
                path: "/var/lib/agent-harbor/workspaces".to_string(),
                free_bytes: 80 << 30,
                total_bytes: Some(1 << 40),
            }],
        };
        let hb = Heartbeat::new(AuthzContext::new("tenant-123"), 2, 6)
            .with_load(3.5)
            .with_resource_usage(usage.clone());
        let message = ControlMessage::Heartbeat(hb);
        let json = serde_json::to_string(&message).expect("encode");
        let decoded: ControlMessage = serde_json::from_str(&json).expect("decode");
        match &decoded {
            ControlMessage::Heartbeat(hb) => {
                assert_eq!(hb.resource_usage.as_ref(), Some(&usage));
            }
            other => panic!("expected Heartbeat, got {other:?}"),
        }
        assert_eq!(serde_json::to_string(&decoded).expect("re-encode"), json);

        // The binary form (postcard, not self-describing) round-trips too,
        // with and without the block, as the M8.d/M8.e fields do.
        let ControlMessage::Heartbeat(hb) = decoded else {
            unreachable!("matched above")
        };
        // An all-empty block too: every field is written even when empty.
        let empty = Heartbeat {
            resource_usage: Some(ResourceUsage::default()),
            ..hb.clone()
        };
        for hb in [
            hb.clone(),
            empty,
            Heartbeat {
                resource_usage: None,
                ..hb
            },
        ] {
            let bytes = postcard::to_allocvec(&hb).expect("encode postcard");
            let back: Heartbeat = postcard::from_bytes(&bytes).expect("decode postcard");
            assert_eq!(back, hb);
        }
    }

    /// An executor that cannot measure something omits it, and a JSON
    /// heartbeat that leaves out blocks or fields still parses.
    #[test]
    fn resource_usage_fields_may_be_left_out() {
        let hb = Heartbeat::new(AuthzContext::new("tenant-123"), 0, 4);
        let json = serde_json::to_value(&hb).expect("encode");
        assert_eq!(
            json.get("resource_usage"),
            Some(&serde_json::Value::Null),
            "{json}"
        );

        // Off Linux: CPU times and memory, no PSI, no load average.
        let partial = r#"{
            "authz_context": {"org_id": "tenant-123", "project_id": null, "role": null},
            "running_tasks": 1, "load": null, "free_slots": 4,
            "timestamp": "2026-12-21T12:00:00Z",
            "resource_usage": {
                "cpu": {"busy_millis": 15, "idle_millis": 85, "saturated_millis": 0},
                "memory": {"total_bytes": 100, "available_bytes": 40}
            }
        }"#;
        let hb: Heartbeat = serde_json::from_str(partial).expect("partial usage parses");
        let usage = hb.resource_usage.expect("usage");
        assert_eq!(usage.cpu.expect("cpu").busy_millis, 15);
        assert!(usage.cgroup_pressure.is_none() && usage.host_pressure.is_none());
        assert!(usage.load_average.is_none());
        assert!(usage.data_roots.is_empty());
    }

    /// A Hello from an executor that predates `resource_capacity` still
    /// parses, and one that announces it round-trips.
    #[test]
    fn hello_resource_capacity_is_backward_compatible() {
        let legacy = Hello::new("exec-1", AuthzContext::new("tenant-123"));
        let mut legacy_json = serde_json::to_value(&legacy).expect("encode");
        legacy_json.as_object_mut().expect("object").remove("resource_capacity");
        let parsed: Hello = serde_json::from_value(legacy_json).expect("legacy Hello parses");
        assert_eq!(parsed.resource_capacity, None);

        let hello = Hello::new("exec-1", AuthzContext::new("tenant-123")).with_resource_capacity(
            ResourceCapacity {
                logical_cores: Some(32),
                memory_bytes: Some(128 << 30),
            },
        );
        let message = ControlMessage::Hello(hello.clone());
        let decoded: ControlMessage =
            serde_json::from_str(&serde_json::to_string(&message).expect("encode"))
                .expect("decode");
        match decoded {
            ControlMessage::Hello(h) => assert_eq!(h, hello),
            other => panic!("expected Hello, got {other:?}"),
        }
        let empty = hello.clone().with_resource_capacity(ResourceCapacity::default());
        for hello in [hello, empty] {
            let bytes = postcard::to_allocvec(&hello).expect("encode postcard");
            let back: Hello = postcard::from_bytes(&bytes).expect("decode postcard");
            assert_eq!(back, hello);
        }
    }
}
