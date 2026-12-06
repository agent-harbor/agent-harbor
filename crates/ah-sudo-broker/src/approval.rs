// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Approval-bus integration for dynamic sudo requests (M2).
//!
//! When the policy engine escalates a non-allowlisted command (and dynamic
//! requests are enabled), the broker raises a [`SudoApprovalRequest`] and
//! BLOCKS the invocation until an [`ApprovalDecider`] returns a [`Decision`].
//!
//! Two decider implementations ship here:
//!
//! - [`PendingRegistry`] — a real in-broker pending-request queue keyed by
//!   request id. It is the seam an out-of-process surface (TUI/WebUI/REST in
//!   M4–M6) plugs into: the surface lists pending requests via
//!   [`PendingRegistry::list_pending`] and posts a decision via
//!   [`PendingRegistry::resolve`]. The blocking [`ApprovalDecider::decide`]
//!   call parks on a per-request channel until that happens.
//! - [`MockDecider`] — a programmable in-process decider for tests: it returns
//!   a preconfigured [`ApprovalOutcome`] and records every request it was asked
//!   about (and can signal/observe ordering).
//!
//! The trait is deliberately transport-agnostic so M4–M6 can wire a real
//! cross-process surface without touching the broker core: the broker only ever
//! sees an `&dyn ApprovalDecider`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::{Decision, PeerIdentity};

/// A request surfaced on the approval bus for a non-allowlisted command.
///
/// Mirrors the spec's "Approval bus integration" payload and is serializable so
/// an out-of-process surface can render it. The `requester` is the *verified*
/// peer identity captured by the transport, never anything the agent reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoApprovalRequest {
    /// Monotonically increasing request id (unique within a broker session).
    pub id: u64,
    /// Session identifier for the broker instance.
    pub session_id: String,
    /// Verified credentials of the requesting peer.
    pub requester: PeerIdentity,
    /// Canonical target command string (program + args, shell-quoted).
    pub command: String,
    /// Optional human-supplied reason (from `request-sudo --reason`).
    pub reason: Option<String>,
    /// Working directory of the requesting process.
    pub cwd: String,
    /// Identity the command would run as ("root" / user name).
    pub run_as: String,
    /// Whether the broker is already armed (no password needed). When `false`,
    /// the surface should collect a password that arms the fallback backend.
    pub armed: bool,
}

/// The trait a request payload must satisfy to ride the generic approval bus.
///
/// The bus ([`PendingRegistry`], [`ApprovalDecider`], [`MockDecider`]) is generic
/// over the request type so it can be reused by other brokers (e.g. the EG0
/// egress/domain broker in `ah-egress-broker`) without duplicating the
/// Condvar-parked pending-registry machinery — the only per-broker piece is the
/// request struct. The single requirement is a stable per-request id so the
/// registry can key pending slots and a surface can resolve them.
pub trait ApprovalRequest: Clone + Send + Sync + 'static {
    /// The request's unique-within-session id.
    fn id(&self) -> u64;
}

impl ApprovalRequest for SudoApprovalRequest {
    fn id(&self) -> u64 {
        self.id
    }
}

/// The full outcome of an approval: a [`Decision`] plus, when the response
/// arms the fallback backend, optional transient credential material.
///
/// The credential is carried out-of-band of [`Decision`] precisely because it
/// is transient and must never be persisted or audited. With a privileged root
/// daemon (M7) no credential is transmitted — approval alone authorizes the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOutcome {
    /// The decision to apply (allow/deny, optionally persisted).
    pub decision: Decision,
    /// Optional transient credential (e.g. a password) to arm the fallback
    /// backend. `None` when already armed or running via the root daemon.
    pub credential: Option<String>,
}

impl ApprovalOutcome {
    /// A bare decision with no credential material.
    pub fn decision(decision: Decision) -> Self {
        Self {
            decision,
            credential: None,
        }
    }

    /// Convenience: a one-shot allow.
    pub fn allow() -> Self {
        Self::decision(Decision::Allow)
    }

    /// Convenience: a one-shot deny.
    pub fn deny() -> Self {
        Self::decision(Decision::Deny)
    }
}

/// The seam a human-approval surface implements. [`decide`](ApprovalDecider::decide)
/// BLOCKS until a decision is available and is the single point the broker calls
/// to escalate. Implementations must be `Send + Sync` (the broker serves each
/// shim connection on its own thread and shares one decider).
///
/// Fail-closed contract: an implementation that cannot obtain a decision (closed
/// channel, transport error, timeout) returns `Err`; the broker treats any `Err`
/// as a deny.
pub trait ApprovalDecider<R: ApprovalRequest = SudoApprovalRequest>: Send + Sync {
    /// Block until a decision for `request` is available.
    fn decide(&self, request: &R) -> std::io::Result<ApprovalOutcome>;
}

/// One entry in the pending-request registry: the request plus the slot the
/// out-of-process surface posts its decision into.
struct PendingSlot<R> {
    request: R,
    /// Set once the surface resolves the request; the blocked `decide` reads it.
    outcome: Option<ApprovalOutcome>,
    /// When the request was parked: when a person was first asked.
    parked_at: SystemTime,
}

/// Called whenever the set of pending requests changes: a request parks, is
/// resolved, times out or is dropped. It must not block; it is called with
/// no lock of the registry held.
pub type PendingChangeHook = Arc<dyn Fn() + Send + Sync>;

/// A real in-broker pending-request registry. The blocking [`ApprovalDecider`]
/// implementation parks on a condition variable until an out-of-process surface
/// calls [`resolve`](PendingRegistry::resolve) with the matching id.
///
/// This is the production decider seam: M4–M6 list pending requests over their
/// own transport and post decisions back here. Clone-cheap (`Arc` inside).
pub struct PendingRegistry<R: ApprovalRequest = SudoApprovalRequest> {
    inner: Arc<RegistryInner<R>>,
}

// Manual `Clone` (derive would demand `R: Clone` on the struct, which the
// `Arc` makes unnecessary).
impl<R: ApprovalRequest> Clone for PendingRegistry<R> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct RegistryInner<R> {
    pending: Mutex<HashMap<u64, PendingSlot<R>>>,
    cv: Condvar,
    /// Optional bound on how long `decide` parks before failing closed.
    timeout: Option<Duration>,
    /// Called when the pending requests change ([`PendingChangeHook`]).
    on_change: Mutex<Vec<PendingChangeHook>>,
}

impl<R: ApprovalRequest> PendingRegistry<R> {
    /// Create an empty registry that blocks indefinitely until resolved.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                pending: Mutex::new(HashMap::new()),
                cv: Condvar::new(),
                timeout: None,
                on_change: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Create a registry whose `decide` fails closed (deny) if no decision
    /// arrives within `timeout`.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                pending: Mutex::new(HashMap::new()),
                cv: Condvar::new(),
                timeout: Some(timeout),
                on_change: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Snapshot of all currently-pending (unresolved) requests, for a surface to
    /// render. Ordered by id (request order).
    pub fn list_pending(&self) -> Vec<R> {
        let guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut reqs: Vec<R> = guard
            .values()
            .filter(|slot| slot.outcome.is_none())
            .map(|slot| slot.request.clone())
            .collect();
        reqs.sort_by_key(|r| r.id());
        reqs
    }

    /// Post a decision for a pending request. Returns `true` if a request with
    /// `id` was waiting (and is now resolved), `false` if it was unknown/already
    /// resolved. Wakes the blocked `decide` call.
    pub fn resolve(&self, id: u64, outcome: ApprovalOutcome) -> bool {
        let resolved = {
            let mut guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            match guard.get_mut(&id) {
                Some(slot) if slot.outcome.is_none() => {
                    slot.outcome = Some(outcome);
                    self.inner.cv.notify_all();
                    true
                }
                _ => false,
            }
        };
        if resolved {
            self.changed();
        }
        resolved
    }

    /// The pending requests, as [`Self::list_pending`], each with when it was
    /// parked.
    pub fn list_pending_since(&self) -> Vec<(R, SystemTime)> {
        let guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut reqs: Vec<(R, SystemTime)> = guard
            .values()
            .filter(|slot| slot.outcome.is_none())
            .map(|slot| (slot.request.clone(), slot.parked_at))
            .collect();
        reqs.sort_by_key(|(r, _)| r.id());
        reqs
    }

    /// Calls `hook` whenever the pending requests change (see
    /// [`PendingChangeHook`]). A surface that lists them elsewhere, such as
    /// a server's inbox, refreshes on it.
    pub fn on_change(&self, hook: PendingChangeHook) {
        self.inner.on_change.lock().unwrap_or_else(|e| e.into_inner()).push(hook);
    }

    fn changed(&self) {
        let hooks = self.inner.on_change.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for hook in hooks {
            hook();
        }
    }
}

impl<R: ApprovalRequest> Default for PendingRegistry<R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R: ApprovalRequest> ApprovalDecider<R> for PendingRegistry<R> {
    fn decide(&self, request: &R) -> std::io::Result<ApprovalOutcome> {
        self.park(request);
        self.settle(request)
    }
}

impl<R: ApprovalRequest> PendingRegistry<R> {
    /// Register `request` as pending, resolvable from now on.
    fn park(&self, request: &R) {
        {
            let mut guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                request.id(),
                PendingSlot {
                    request: request.clone(),
                    outcome: None,
                    parked_at: SystemTime::now(),
                },
            );
            self.inner.cv.notify_all();
        }
        self.changed();
    }

    /// Block until the parked `request` has an outcome, times out or is
    /// dropped.
    fn settle(&self, request: &R) -> std::io::Result<ApprovalOutcome> {
        let outcome = self.wait_for(request);
        // A resolved request was announced by `resolve`; a timed-out or
        // dropped one leaves the pending set only here.
        if outcome.is_err() {
            self.changed();
        }
        outcome
    }
}

impl<R: ApprovalRequest> PendingRegistry<R> {
    /// Blocks until `request`, parked by [`ApprovalDecider::decide`], has an
    /// outcome, times out or is dropped.
    fn wait_for(&self, request: &R) -> std::io::Result<ApprovalOutcome> {
        // Park until resolved (or timed out → fail closed).
        let mut guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(slot) = guard.get(&request.id()) {
                if let Some(outcome) = slot.outcome.clone() {
                    guard.remove(&request.id());
                    return Ok(outcome);
                }
            } else {
                // Slot vanished without an outcome → fail closed.
                return Err(std::io::Error::other("approval request was dropped"));
            }

            match self.inner.timeout {
                Some(timeout) => {
                    let (g, wait) = self
                        .inner
                        .cv
                        .wait_timeout(guard, timeout)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = g;
                    if wait.timed_out() {
                        guard.remove(&request.id());
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "approval request timed out",
                        ));
                    }
                }
                None => {
                    guard = self.inner.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

/// A programmable in-process decider for tests. Returns a preconfigured
/// [`ApprovalOutcome`] and records every request it was asked about.
///
/// It can also gate the response on an externally-signalled latch (via
/// [`MockDecider::with_gate`]) so a test can assert the caller stays blocked
/// until the gate is opened — exercising the real blocking path.
pub struct MockDecider<R: ApprovalRequest = SudoApprovalRequest> {
    inner: Arc<MockInner<R>>,
}

impl<R: ApprovalRequest> Clone for MockDecider<R> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct MockInner<R> {
    /// The outcome returned for every `decide` call.
    outcome: ApprovalOutcome,
    /// Whether `decide` should return an error (to exercise fail-closed).
    fail: bool,
    /// Recorded requests, in call order.
    asked: Mutex<Vec<R>>,
    /// How many times `decide` has been called.
    call_count: AtomicU64,
    /// Optional gate: when present, `decide` blocks until it is opened.
    gate: Option<Arc<Gate>>,
}

/// How an escalated request ended, as its surfaces are told
/// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport: the
/// `ah.gate.decided` observation's `outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutcome {
    /// A person allowed it (once or persisted).
    Approved,
    /// A person refused it (once or persisted).
    Denied,
    /// No decision came: the request timed out or its surface went away,
    /// and the broker failed it closed.
    Expired,
}

impl GateOutcome {
    /// The outcome's name on the wire: `approved`, `denied` or `expired`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
        }
    }

    /// The outcome of a `decide` call: its decision, or `Expired` for an
    /// error (the broker fails an error closed, as no decision).
    pub fn of(result: &std::io::Result<ApprovalOutcome>) -> Self {
        match result {
            Ok(outcome) if outcome.decision.is_allow() => Self::Approved,
            Ok(_) => Self::Denied,
            Err(_) => Self::Expired,
        }
    }
}

/// Told about each escalation a [`ReportingDecider`] passes on: the
/// launcher's link to the session's recorder, which records a park as an
/// `approval_required` event and an end as an `ah.gate.decided`
/// observation. Neither call carries a credential. Calls must not block for
/// long: `parked` runs before the request waits, `decided` after.
pub trait GateReporter<R: ApprovalRequest>: Send + Sync {
    /// `request` is parked, waiting for a person.
    fn parked(&self, request: &R);
    /// `request` ended with `outcome`.
    fn decided(&self, request: &R, outcome: GateOutcome);
}

/// A [`PendingRegistry`] that reports each request to a [`GateReporter`]:
/// parked once it is pending (so a decision that answers the report finds
/// it), then how it ended. The outcome passes through unchanged, credential
/// included.
pub struct ReportingDecider<R: ApprovalRequest> {
    registry: PendingRegistry<R>,
    reporter: Arc<dyn GateReporter<R>>,
}

impl<R: ApprovalRequest> ReportingDecider<R> {
    /// Decide on `registry`, reporting to `reporter`.
    pub fn new(registry: PendingRegistry<R>, reporter: Arc<dyn GateReporter<R>>) -> Self {
        Self { registry, reporter }
    }
}

impl<R: ApprovalRequest> ApprovalDecider<R> for ReportingDecider<R> {
    fn decide(&self, request: &R) -> std::io::Result<ApprovalOutcome> {
        self.registry.park(request);
        self.reporter.parked(request);
        let result = self.registry.settle(request);
        self.reporter.decided(request, GateOutcome::of(&result));
        result
    }
}

/// A simple openable latch used by [`MockDecider::with_gate`] to hold a `decide`
/// call until a test signals it — letting the test prove ordering (the command
/// must not run before the gate opens).
pub struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    /// Create a closed gate.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    /// Open the gate, releasing any waiter.
    pub fn open(&self) {
        let mut g = self.open.lock().unwrap_or_else(|e| e.into_inner());
        *g = true;
        self.cv.notify_all();
    }

    fn wait(&self) {
        let mut g = self.open.lock().unwrap_or_else(|e| e.into_inner());
        while !*g {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl<R: ApprovalRequest> MockDecider<R> {
    /// A decider that always returns `outcome`.
    pub fn new(outcome: ApprovalOutcome) -> Self {
        Self {
            inner: Arc::new(MockInner {
                outcome,
                fail: false,
                asked: Mutex::new(Vec::new()),
                call_count: AtomicU64::new(0),
                gate: None,
            }),
        }
    }

    /// A decider that always fails (to exercise the broker's fail-closed path).
    pub fn failing() -> Self {
        Self {
            inner: Arc::new(MockInner {
                outcome: ApprovalOutcome::deny(),
                fail: true,
                asked: Mutex::new(Vec::new()),
                call_count: AtomicU64::new(0),
                gate: None,
            }),
        }
    }

    /// A decider that returns `outcome` only after `gate` is opened. Use this to
    /// prove the caller blocks until a decision arrives.
    pub fn with_gate(outcome: ApprovalOutcome, gate: Arc<Gate>) -> Self {
        Self {
            inner: Arc::new(MockInner {
                outcome,
                fail: false,
                asked: Mutex::new(Vec::new()),
                call_count: AtomicU64::new(0),
                gate: Some(gate),
            }),
        }
    }

    /// Number of times `decide` was invoked.
    pub fn call_count(&self) -> u64 {
        self.inner.call_count.load(Ordering::SeqCst)
    }

    /// Snapshot of every request the decider was asked about, in order.
    pub fn asked(&self) -> Vec<R> {
        self.inner.asked.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl<R: ApprovalRequest> ApprovalDecider<R> for MockDecider<R> {
    fn decide(&self, request: &R) -> std::io::Result<ApprovalOutcome> {
        self.inner.call_count.fetch_add(1, Ordering::SeqCst);
        self.inner.asked.lock().unwrap_or_else(|e| e.into_inner()).push(request.clone());
        if let Some(gate) = &self.inner.gate {
            gate.wait();
        }
        if self.inner.fail {
            return Err(std::io::Error::other("mock decider configured to fail"));
        }
        Ok(self.inner.outcome.clone())
    }
}

/// Monotonic source of approval-request ids, owned by the broker.
#[derive(Debug, Default)]
pub struct RequestIdSource(AtomicU64);

impl RequestIdSource {
    /// Mint the next id (starts at 1).
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PolicyScope;
    use std::thread;

    fn sample_request(id: u64) -> SudoApprovalRequest {
        SudoApprovalRequest {
            id,
            session_id: "sess".to_string(),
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
    fn mock_decider_records_requests_and_returns_outcome() {
        let decider = MockDecider::new(ApprovalOutcome::allow());
        let req = sample_request(1);
        let out = decider.decide(&req).unwrap();
        assert_eq!(out.decision, Decision::Allow);
        assert_eq!(decider.call_count(), 1);
        assert_eq!(decider.asked().len(), 1);
        assert_eq!(decider.asked()[0].command, "systemctl restart docker");
    }

    #[test]
    fn mock_decider_failing_returns_err() {
        let decider = MockDecider::failing();
        assert!(decider.decide(&sample_request(1)).is_err());
    }

    #[test]
    fn pending_registry_blocks_until_resolved() {
        let registry: PendingRegistry = PendingRegistry::new();
        let req = sample_request(7);
        let reg2 = registry.clone();

        let joiner = thread::spawn(move || reg2.decide(&req));

        // Wait until the request shows up as pending.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while registry.list_pending().is_empty() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            registry.list_pending().len(),
            1,
            "request should be pending"
        );

        // Resolve it; the blocked decide must return the posted outcome.
        assert!(registry.resolve(
            7,
            ApprovalOutcome::decision(Decision::AllowPersist {
                scope: PolicyScope::Session
            })
        ));
        let out = joiner.join().unwrap().unwrap();
        assert_eq!(
            out.decision,
            Decision::AllowPersist {
                scope: PolicyScope::Session
            }
        );
        assert!(registry.list_pending().is_empty(), "no longer pending");
    }

    #[test]
    fn pending_registry_resolve_unknown_id_is_false() {
        let registry: PendingRegistry = PendingRegistry::new();
        assert!(!registry.resolve(999, ApprovalOutcome::allow()));
    }

    #[test]
    fn pending_registry_times_out_fail_closed() {
        let registry: PendingRegistry = PendingRegistry::with_timeout(Duration::from_millis(30));
        let err = registry.decide(&sample_request(1)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn gate_holds_decider_until_opened() {
        let gate = Gate::new();
        let decider = MockDecider::with_gate(ApprovalOutcome::allow(), Arc::clone(&gate));
        let d2 = decider.clone();
        let req = sample_request(1);
        let handle = thread::spawn(move || d2.decide(&req));
        // Give the thread time to enter decide and block on the gate.
        thread::sleep(Duration::from_millis(50));
        assert!(!handle.is_finished(), "decide must block until gate opens");
        gate.open();
        let out = handle.join().unwrap().unwrap();
        assert_eq!(out.decision, Decision::Allow);
    }

    #[test]
    fn request_id_source_is_monotonic() {
        let src = RequestIdSource::default();
        assert_eq!(src.next(), 1);
        assert_eq!(src.next(), 2);
        assert_eq!(src.next(), 3);
    }
}
