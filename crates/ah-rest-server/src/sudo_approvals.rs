// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Broker ↔ REST bridge for the configurable sudo broker (Sudo-Broker M6).
//!
//! The sudo broker's [`PendingRegistry`] (the M2 approval seam) lives in the
//! session process and exposes `list_pending()` / `resolve(id, outcome)`. This
//! module bridges that seam to the REST surface: a process-local
//! [`SudoApprovalBridge`] maps a `session_id` to the broker's `PendingRegistry`
//! so the REST sudo-approval endpoints can
//!
//! - list a session's pending [`SudoApprovalRequest`]s
//!   (`GET /api/v1/sessions/{id}/sudo-approvals`), and
//! - post a decision back to the parked broker invocation
//!   (`POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`),
//!
//! exactly mirroring how M4 wires the TUI decider surface (`PendingRegistry::resolve`).
//!
//! When the broker runs out-of-process (a launched agent session), the launch
//! path arms it with the per-session `PendingRegistry` and registers a clone
//! here so the REST endpoints reach the same queue. When no broker is armed for
//! a session, the bridge has no entry and the endpoints report "no pending
//! approvals" / "not found".
//!
//! The bridge never persists, logs, or audits the transient credential carried
//! by a decision — it is moved straight into [`ApprovalOutcome::credential`] and
//! handed to the broker.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use ah_rest_api_contract::sudo::{
    ResolveSudoApprovalRequest, SudoApproval, SudoDecision, SudoPolicyScope, SudoRequester,
};
use ah_sudo_broker::{
    ApprovalOutcome, Decision, PendingRegistry, PolicyScope, SudoApprovalRequest,
};

/// Process-local registry mapping a session id to the broker's
/// [`PendingRegistry`]. Clone-cheap (`Arc` inside); shared via [`AppState`].
///
/// [`AppState`]: crate::state::AppState
#[derive(Clone, Default)]
pub struct SudoApprovalBridge {
    inner: Arc<RwLock<HashMap<String, PendingRegistry>>>,
    /// Woken when a registered session's pending requests change, so the
    /// inbox's readers refresh (`specs/Inbox-Prioritization.md` § Inbox Items,
    /// `security_approval`). Unset until the server connects it.
    wake: Arc<RwLock<Option<Arc<tokio::sync::Notify>>>>,
}

impl SudoApprovalBridge {
    /// Create an empty bridge with no armed sessions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register (or replace) the broker registry armed for `session_id`.
    ///
    /// The launch path calls this when it arms a per-session broker so the REST
    /// endpoints can reach the same pending queue.
    pub fn register(&self, session_id: impl Into<String>, registry: PendingRegistry) {
        let wake = Arc::clone(&self.wake);
        registry.on_change(Arc::new(move || {
            let signal = wake.read().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(signal) = signal {
                signal.notify_waiters();
            }
        }));
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(session_id.into(), registry);
    }

    /// Drop the registry for `session_id` (e.g. on session end / disarm).
    pub fn unregister(&self, session_id: &str) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(session_id);
    }

    /// Wakes `signal` whenever a registered session's pending requests
    /// change: the inbox tracker's change signal, which the inbox's stream
    /// waits on.
    pub fn wake_on_change(&self, signal: Arc<tokio::sync::Notify>) {
        *self.wake.write().unwrap_or_else(|e| e.into_inner()) = Some(signal);
    }

    /// Every registered session's pending requests, with when each was
    /// parked: the inbox's `security_approval` items.
    pub fn pending_gates(&self) -> Vec<(String, SudoApprovalRequest, std::time::SystemTime)> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .flat_map(|(session_id, registry)| {
                registry
                    .list_pending_since()
                    .into_iter()
                    .map(move |(request, parked_at)| (session_id.clone(), request, parked_at))
            })
            .collect()
    }

    /// Whether a broker is armed (registered) for `session_id`.
    pub fn is_armed(&self, session_id: &str) -> bool {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.contains_key(session_id)
    }

    /// Clone of the registry for `session_id`, if one is armed.
    pub fn registry(&self, session_id: &str) -> Option<PendingRegistry> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.get(session_id).cloned()
    }

    /// Snapshot of the session's currently-pending sudo approvals, mapped into
    /// the REST contract type. Returns `None` when no broker is armed for the
    /// session (so the handler can distinguish "no broker" from "empty queue").
    pub fn list_pending(&self, session_id: &str) -> Option<Vec<SudoApproval>> {
        let registry = self.registry(session_id)?;
        Some(registry.list_pending().iter().map(broker_request_to_contract).collect())
    }

    /// Resolve a pending sudo approval for `session_id` by posting the decision
    /// (and optional transient credential) to the broker's `PendingRegistry`.
    ///
    /// Returns:
    /// - `Ok(true)` when a pending request with `id` was waiting and is now resolved,
    /// - `Ok(false)` when the id was unknown / already resolved,
    /// - `Err(())` when no broker is armed for the session.
    #[allow(clippy::result_unit_err)]
    pub fn resolve(
        &self,
        session_id: &str,
        id: u64,
        body: &ResolveSudoApprovalRequest,
    ) -> Result<bool, ()> {
        let registry = self.registry(session_id).ok_or(())?;
        let outcome = ApprovalOutcome {
            decision: contract_decision_to_broker(&body.decision),
            // Transient credential rides out-of-band; never persisted/logged.
            credential: body.credential.clone(),
        };
        Ok(registry.resolve(id, outcome))
    }
}

/// Map a broker [`SudoApprovalRequest`] into the REST [`SudoApproval`] contract type.
pub fn broker_request_to_contract(req: &SudoApprovalRequest) -> SudoApproval {
    SudoApproval {
        id: req.id,
        session_id: req.session_id.clone(),
        requester: SudoRequester {
            uid: req.requester.uid,
            gid: req.requester.gid,
            sid: req.requester.sid.clone(),
        },
        command: req.command.clone(),
        reason: req.reason.clone(),
        cwd: req.cwd.clone(),
        run_as: req.run_as.clone(),
        armed: req.armed,
    }
}

/// Map a REST [`SudoDecision`] into the broker [`Decision`].
pub fn contract_decision_to_broker(decision: &SudoDecision) -> Decision {
    match decision {
        SudoDecision::Allow => Decision::Allow,
        SudoDecision::Deny => Decision::Deny,
        SudoDecision::AllowPersist { scope } => Decision::AllowPersist {
            scope: contract_scope_to_broker(*scope),
        },
        SudoDecision::DenyPersist { scope } => Decision::DenyPersist {
            scope: contract_scope_to_broker(*scope),
        },
    }
}

/// Map a REST [`SudoPolicyScope`] into the broker [`PolicyScope`].
pub fn contract_scope_to_broker(scope: SudoPolicyScope) -> PolicyScope {
    match scope {
        SudoPolicyScope::Session => PolicyScope::Session,
        SudoPolicyScope::User => PolicyScope::User,
        SudoPolicyScope::Project => PolicyScope::Project,
        SudoPolicyScope::Organization => PolicyScope::Organization,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_sudo_broker::{ApprovalDecider, PeerIdentity};
    use std::time::{Duration, Instant};

    fn sample_request(id: u64, session: &str) -> SudoApprovalRequest {
        SudoApprovalRequest {
            id,
            session_id: session.to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: "systemctl restart docker".to_string(),
            reason: Some("docker is dead".to_string()),
            cwd: "/tmp".to_string(),
            run_as: "root".to_string(),
            armed: true,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unarmed_session_lists_none_and_resolve_errs() {
        let bridge = SudoApprovalBridge::new();
        assert!(!bridge.is_armed("sess"));
        assert!(bridge.list_pending("sess").is_none());
        let body = ResolveSudoApprovalRequest {
            decision: SudoDecision::Allow,
            credential: None,
        };
        assert!(bridge.resolve("sess", 1, &body).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decision_and_scope_mapping_is_total() {
        assert_eq!(
            contract_decision_to_broker(&SudoDecision::Allow),
            Decision::Allow
        );
        assert_eq!(
            contract_decision_to_broker(&SudoDecision::Deny),
            Decision::Deny
        );
        assert_eq!(
            contract_decision_to_broker(&SudoDecision::AllowPersist {
                scope: SudoPolicyScope::Session
            }),
            Decision::AllowPersist {
                scope: PolicyScope::Session
            }
        );
        assert_eq!(
            contract_decision_to_broker(&SudoDecision::DenyPersist {
                scope: SudoPolicyScope::User
            }),
            Decision::DenyPersist {
                scope: PolicyScope::User
            }
        );
        assert_eq!(
            contract_scope_to_broker(SudoPolicyScope::Project),
            PolicyScope::Project
        );
        assert_eq!(
            contract_scope_to_broker(SudoPolicyScope::Organization),
            PolicyScope::Organization
        );
    }

    /// A request parked on the broker's `PendingRegistry` is listed through the
    /// bridge and unblocked when the bridge resolves it — proving the bridge
    /// drives the real M2 seam end-to-end.
    #[test]
    #[serial_test::parallel(env)]
    fn bridge_lists_and_resolves_through_real_registry() {
        let bridge = SudoApprovalBridge::new();
        let registry = PendingRegistry::new();
        bridge.register("sess", registry.clone());

        // Park a blocking decide() on its own thread (simulates the broker
        // escalating a non-allowlisted command).
        let req = sample_request(42, "sess");
        let reg2 = registry.clone();
        let joiner = std::thread::spawn(move || reg2.decide(&req));

        // Wait for it to show up as pending via the bridge.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let pending = bridge.list_pending("sess").expect("armed");
            if !pending.is_empty() {
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].id, 42);
                assert_eq!(pending[0].command, "systemctl restart docker");
                break;
            }
            assert!(Instant::now() < deadline, "request never became pending");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Resolve via the bridge with an AllowPersist{Session} + credential.
        let body = ResolveSudoApprovalRequest {
            decision: SudoDecision::AllowPersist {
                scope: SudoPolicyScope::Session,
            },
            credential: Some("hunter2".to_string()),
        };
        assert!(bridge.resolve("sess", 42, &body).expect("armed"));

        // The parked decide() returns the posted outcome (with credential).
        let outcome = joiner.join().expect("thread").expect("outcome");
        assert_eq!(
            outcome.decision,
            Decision::AllowPersist {
                scope: PolicyScope::Session
            }
        );
        assert_eq!(outcome.credential.as_deref(), Some("hunter2"));

        // No longer pending.
        assert!(bridge.list_pending("sess").expect("armed").is_empty());

        // Resolving an unknown id returns Ok(false).
        assert!(!bridge.resolve("sess", 999, &body).expect("armed"));
    }
}
