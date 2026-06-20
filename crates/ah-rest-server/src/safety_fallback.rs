// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M8b** (§4 "Stop/terminate stays available →
//! an independent safety-action store").
//!
//! The emergency [`SafetyController`](crate) lives in `ah-cli` (it owns the
//! provider orchestrator credentials, which are an `ah-cli`-level concern). The
//! REST stop/terminate handler, however, must be able to fall back to it when
//! the normal OLTP write fails because Postgres is unavailable — WITHOUT
//! `ah-rest-server` depending on `ah-cli` (the dependency edge runs the other
//! way). This module defines the narrow trait the handler calls; `ah-cli`
//! implements it for its `SafetyController` and installs a boxed instance into
//! [`AppState::safety_controller`](crate::state::AppState).

use async_trait::async_trait;

/// The cost-reducing safety verb a fallback stop/terminate performs. Mirrors
/// `ah_local_db::SafetyActionKind` without forcing the dependency here; the
/// `ah-cli` adapter maps it onto the real kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyStopKind {
    /// Stop a managed executor host (cost-reducing).
    Stop,
    /// Terminate / delete the session instance or host.
    Terminate,
}

/// Outcome of an accepted emergency stop/terminate via the safety path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyStopAccepted {
    /// The provider idempotency key / safety action id the stop was recorded
    /// under.
    pub action_id: String,
    /// `true` when THIS call created the durable record (vs observing a replay).
    pub newly_created: bool,
}

/// Errors from the emergency stop/terminate fallback.
#[derive(Debug, thiserror::Error)]
pub enum SafetyStopError {
    /// No safety registration exists for this session, so the emergency path is
    /// not available for it (the handler must surface the original DB error).
    #[error("no safety registration for session {0}")]
    NotRegistered(String),
    /// The safety path itself rejected or failed the action (bad/expired
    /// capability, stale resource generation, provider failure, store error).
    #[error("safety path error: {0}")]
    Safety(String),
}

/// The inputs the launch path supplies to register a session's emergency
/// stop/terminate state while Postgres is UP. The controller runs the live
/// membership + named-permission check, pre-mints the `CostControlCapability`,
/// seals the `SafetyResourceDescriptor`, and stores both keyed by `session_id`
/// so a later stop can fall back to the emergency path with no DB read.
#[derive(Debug, Clone)]
pub struct SafetyLaunchRegistration {
    /// The session the stop/terminate will target.
    pub session_id: String,
    /// Tenant + acting org + acting user for the live-membership check + mint.
    pub tenant_id: String,
    pub acting_org_id: String,
    pub user_id: String,
    /// The executor / resource id the descriptor binds to.
    pub executor_id: String,
    /// The provider-canonical resource id/URI the stop/terminate acts on.
    pub provider_uri: String,
    /// The orchestrator that owns the resource (selects the adapter + creds).
    pub orchestrator: String,
    /// The lease the resource is bound to, when known (for the ledger import).
    pub lease_id: Option<String>,
    /// The current resource generation (fences a delayed stop).
    pub resource_generation: i64,
}

/// The production stop/terminate fallback the REST handler consults when the
/// normal OLTP write fails during a Postgres outage. Implemented by `ah-cli`'s
/// `SafetyController` (which holds the OLTP-independent `FsSafetyActionStore` +
/// the pre-minted capability + sealed descriptor per registered session, and —
/// exclusively — the provider credentials).
#[async_trait]
pub trait SessionStopFallback: Send + Sync {
    /// Register a session's emergency stop/terminate state while Postgres is UP
    /// (called from the launch path after the resource is created/enrolled). The
    /// controller runs the live-membership + named-permission check, pre-mints
    /// the capability, seals the descriptor, and stores them keyed by
    /// `session_id`. Returns an error string if the membership check fails or the
    /// mint/seal cannot be performed (registration is best-effort at the call
    /// site — a failure leaves the session without an emergency fallback rather
    /// than failing the launch).
    async fn register_launch(&self, reg: SafetyLaunchRegistration) -> Result<(), String>;

    /// `true` iff an emergency stop/terminate is available for `session_id`
    /// (i.e. a safety registration was captured for it while Postgres was up).
    fn has_registration(&self, session_id: &str) -> bool;

    /// Route a stop/terminate for `session_id` through the emergency safety
    /// path. `action_id` is the stable provider idempotency key. Returns
    /// [`SafetyStopError::NotRegistered`] when the session has no registration.
    async fn request_session_stop(
        &self,
        session_id: &str,
        kind: SafetyStopKind,
        action_id: &str,
    ) -> Result<SafetyStopAccepted, SafetyStopError>;
}
