// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **task + workspace**-scoped taint high-water mark.
//!
//! TPWI M16 deliverables 4 and 5, from
//! `platform/specs/Third-Party-Web-Integration.md` lines 2231-2257.
//!
//! # Why the scope is the task and its workspace, not the session
//!
//! A session-scoped mark launders across the session boundary: session 1 reads
//! `provider-only` data and writes it into persistent workspace state
//! (`.ah/memory/…`) through *unclassified core* `fs`/`memory` tools, then a fresh
//! session 2 — clean mark — reads it back and site-writes it. So the key is
//! [`TaintScope`], which is a `(task, workspace)` pair and carries no session
//! identity at all: a second session against the same workspace has no way to
//! ask a different question.
//!
//! # Why there is no way to clear it
//!
//! Spec line 2257: "Clearing the taint requires a brand-new task/workspace, not
//! merely a new grant." [`TaintAuthority`] therefore has **no** `clear`,
//! `untaint`, `reset` or `remove` method. It is not that clearing is refused —
//! there is nothing to call. A new task or a new workspace is a different
//! [`TaintScope`] key, and a key nobody has marked reads as untainted; that is
//! the *only* route back.
//!
//! # Why "strongly consistent" is a contract with a test, not a comment
//!
//! Spec lines 2246-2252: the mark must be evaluated "**synchronously immediately
//! before** executing any `site-writeback`/`cross-connector` egress — a
//! strongly-consistent read of the authoritative workspace taint status (or an
//! equivalent lock), **not** an asynchronous broadcast (an async revoke races the
//! egress)".
//!
//! "Strongly consistent" is not expressible in a Rust signature, so it is
//! expressed as a **contract check** instead:
//! [`strong_consistency_contract`] marks a scope and re-reads it with nothing in
//! between, and requires the second read to see the mark. The in-memory authority
//! passes. The lagging `doubles::BroadcastCachedAuthority` (behind `test-doubles`, so a
//! production binary cannot compile it at all) — which models
//! exactly the async-broadcast design the spec rejects — **fails**, and that
//! failure is asserted. So the difference between the two designs is measured
//! rather than asserted in prose.
//!
//! The lagging double is behind the `test-doubles` feature and is therefore not
//! compiled into a production binary at all, which is what stops it from being
//! wired by accident.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::egress_class::EgressClass;

/// The key the high-water mark is stored under: a task and its workspace.
///
/// No session identity, deliberately — see the module docs. Private fields and a
/// fallible constructor, so an empty or whitespace-only id cannot produce a key
/// that collides with another task's.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TaintScope {
    task: String,
    workspace: String,
}

impl TaintScope {
    /// Build a scope key.
    ///
    /// Refuses an empty or whitespace-only component: two different tasks whose
    /// ids both normalized to the empty string would share one mark, and the
    /// direction of that error is that one task inherits another's taint or —
    /// worse — that a tainted task reads as a fresh one.
    pub fn new(task: impl Into<String>, workspace: impl Into<String>) -> Result<Self, ScopeError> {
        let task = task.into();
        let workspace = workspace.into();
        if task.trim().is_empty() {
            return Err(ScopeError::EmptyTask);
        }
        if workspace.trim().is_empty() {
            return Err(ScopeError::EmptyWorkspace);
        }
        Ok(Self { task, workspace })
    }

    /// The task id.
    pub fn task(&self) -> &str {
        &self.task
    }

    /// The workspace id.
    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    /// An audit label. Never a secret.
    pub fn label(&self) -> String {
        format!("task={}/workspace={}", self.task, self.workspace)
    }
}

/// Why a [`TaintScope`] could not be built.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeError {
    /// The task id was empty or whitespace only.
    EmptyTask,
    /// The workspace id was empty or whitespace only.
    EmptyWorkspace,
}

impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyTask => f.write_str("a taint scope needs a non-empty task id"),
            Self::EmptyWorkspace => f.write_str("a taint scope needs a non-empty workspace id"),
        }
    }
}

impl std::error::Error for ScopeError {}

/// A class whose invocation raises the high-water mark.
///
/// The only constructor is [`Self::for_class`], which answers `None` for
/// `site-writeback` and `none`. So a `site-writeback` tool result cannot taint a
/// workspace: not because [`TaintAuthority::mark_tainted`] refuses it, but
/// because there is no value of the type it takes. A caller that wanted to taint
/// on the wrong class has nothing to pass.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TaintCause(EgressClass);

impl TaintCause {
    /// The cause for `class`, or `None` when that class does not raise the mark.
    ///
    /// Delegates the decision to
    /// [`EgressClass::raises_high_water_mark`] rather than repeating the list, so
    /// the two cannot disagree.
    pub const fn for_class(class: EgressClass) -> Option<Self> {
        if class.raises_high_water_mark() {
            Some(Self(class))
        } else {
            None
        }
    }

    /// The class that raised the mark.
    pub const fn class(self) -> EgressClass {
        self.0
    }
}

/// The `provider-only` cause, resolved once so call sites need no `expect`.
///
/// `EgressClass::ProviderOnly.raises_high_water_mark()` is `true`, which is
/// asserted by `t_the_two_causes_exist_and_the_other_two_do_not` — so this is a
/// derivation from the taxonomy, not an assumption about it.
pub const PROVIDER_ONLY_CAUSE: TaintCause = match TaintCause::for_class(EgressClass::ProviderOnly) {
    Some(c) => c,
    None => panic!("provider-only raises the high-water mark by definition"),
};

/// The `cross-connector` cause. See [`PROVIDER_ONLY_CAUSE`].
pub const CROSS_CONNECTOR_CAUSE: TaintCause =
    match TaintCause::for_class(EgressClass::CrossConnector) {
        Some(c) => c,
        None => panic!("cross-connector raises the high-water mark by definition"),
    };

/// The high-water mark for one scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaintStatus {
    /// No `provider-only`/`cross-connector` tool has been invoked in any session
    /// against this task and workspace.
    Untainted,
    /// At least one has. Permanent for this scope.
    Tainted {
        /// What raised the mark.
        by: TaintCause,
    },
}

impl TaintStatus {
    /// Whether this status bars `site-writeback`/`cross-connector` egress.
    pub const fn bars_site_egress(self) -> bool {
        match self {
            Self::Untainted => false,
            Self::Tainted { .. } => true,
        }
    }
}

/// The authoritative store of the task+workspace high-water mark.
///
/// # The contract
///
/// - [`Self::read_now`] is a **strongly-consistent** read: it must reflect every
///   [`Self::mark_tainted`] that has already returned, from any session, with no
///   caching and no intervening refresh step. [`strong_consistency_contract`]
///   checks exactly that, and every implementation is required to pass it.
/// - [`Self::mark_tainted`] is monotone: once a scope is tainted it stays
///   tainted. Recording a second, different class must not lower the mark.
/// - **There is no way to clear a mark.** No `clear`, no `untaint`, no `remove`.
///   A fresh task or workspace is a different [`TaintScope`].
pub trait TaintAuthority: Send + Sync {
    /// Read the mark for `scope`, synchronously and authoritatively.
    fn read_now(&self, scope: &TaintScope) -> TaintStatus;

    /// Raise the mark for `scope`. Monotone; must never lower it.
    fn mark_tainted(&self, scope: &TaintScope, by: TaintCause);

    /// How many authoritative reads this authority has served.
    ///
    /// Not bookkeeping: [`crate::gate::EgressGate`] must perform **one** read per
    /// emit attempt, and a count is the only way a test can tell a per-call
    /// synchronous read from a cached one that happens to be right.
    fn read_count(&self) -> u64;
}

/// The in-memory, strongly-consistent authority.
///
/// Every read takes the same lock every write takes, so a read cannot observe a
/// state older than the last completed write. That is the "or an equivalent lock"
/// the spec allows alongside a strongly-consistent store read.
#[derive(Debug, Default)]
pub struct InMemoryTaintAuthority {
    marks: Mutex<BTreeMap<TaintScope, TaintCause>>,
    reads: AtomicU64,
}

impl InMemoryTaintAuthority {
    /// An authority with no marks.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many scopes are currently marked. For assertions, not for policy.
    pub fn marked_scopes(&self) -> usize {
        self.marks.lock().unwrap().len()
    }
}

impl TaintAuthority for InMemoryTaintAuthority {
    fn read_now(&self, scope: &TaintScope) -> TaintStatus {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let guard = self.marks.lock().unwrap();
        match guard.get(scope) {
            Some(by) => TaintStatus::Tainted { by: *by },
            None => TaintStatus::Untainted,
        }
    }

    fn mark_tainted(&self, scope: &TaintScope, by: TaintCause) {
        let mut guard = self.marks.lock().unwrap();
        // Monotone: an existing mark is never replaced, so a later
        // `cross-connector` invocation cannot overwrite an earlier
        // `provider-only` one and vice versa. Either way the scope stays barred;
        // keeping the FIRST cause makes the audit record say what raised it.
        guard.entry(scope.clone()).or_insert(by);
    }

    fn read_count(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }
}

/// Why an authority failed its contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContractViolation {
    /// A scope nobody marked read as tainted.
    FreshScopeReadTainted,
    /// A read taken after `mark_tainted` returned did not see the mark. This is
    /// the async-broadcast design: the authoritative state changed and the read
    /// served a stale snapshot.
    ReadAfterMarkMissedIt,
    /// The mark was not monotone: a second `mark_tainted` lowered or unset it.
    MarkWasNotMonotone,
    /// `read_now` did not increment [`TaintAuthority::read_count`], so a test
    /// cannot tell how many authoritative reads actually happened.
    ReadsAreNotCounted,
}

impl std::fmt::Display for ContractViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::FreshScopeReadTainted => "an unmarked scope read as tainted",
            Self::ReadAfterMarkMissedIt => {
                "a read taken after mark_tainted returned did not see the mark: this authority is \
                 eventually consistent, and an async broadcast races the egress"
            }
            Self::MarkWasNotMonotone => "a second mark_tainted lowered the high-water mark",
            Self::ReadsAreNotCounted => "read_now did not increment read_count",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ContractViolation {}

/// Check an authority against [`TaintAuthority`]'s contract.
///
/// Uses a caller-supplied scope so it never touches a production key. The check
/// is the instrument that distinguishes a strongly-consistent authority from an
/// asynchronously-broadcast one, and it is calibrated by being run against both:
/// the in-memory authority must pass and
/// `doubles::BroadcastCachedAuthority` must fail with
/// [`ContractViolation::ReadAfterMarkMissedIt`].
pub fn strong_consistency_contract(
    authority: &dyn TaintAuthority,
    probe: &TaintScope,
) -> Result<(), ContractViolation> {
    let before = authority.read_count();
    if authority.read_now(probe) != TaintStatus::Untainted {
        return Err(ContractViolation::FreshScopeReadTainted);
    }
    if authority.read_count() <= before {
        return Err(ContractViolation::ReadsAreNotCounted);
    }

    authority.mark_tainted(probe, PROVIDER_ONLY_CAUSE);
    // Nothing between the write and the read. No flush, no sleep, no refresh.
    match authority.read_now(probe) {
        TaintStatus::Tainted { by } if by.class() == EgressClass::ProviderOnly => {}
        TaintStatus::Untainted => return Err(ContractViolation::ReadAfterMarkMissedIt),
        TaintStatus::Tainted { .. } => return Err(ContractViolation::MarkWasNotMonotone),
    }

    // Monotonicity: a second mark with a different class must not lower it.
    authority.mark_tainted(probe, CROSS_CONNECTOR_CAUSE);
    if !authority.read_now(probe).bars_site_egress() {
        return Err(ContractViolation::MarkWasNotMonotone);
    }
    Ok(())
}

/// Authority doubles used to measure the gate.
///
/// Behind `test-doubles` on purpose: [`doubles::BroadcastCachedAuthority`] models
/// the design deliverable 5 exists to reject, and a production binary that could
/// wire it would have the bypass built in. Not compiling it is a stronger
/// statement than documenting that it must not be used.
#[cfg(any(test, feature = "test-doubles"))]
pub mod doubles {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// An authority that serves a **cached snapshot**, refreshed only when an
    /// asynchronous broadcast "lands".
    ///
    /// This is the shape spec lines 2249-2252 rule out: *"A broadcast MAY
    /// additionally push revocation to live sessions, but the relay's per-call
    /// synchronous check is the boundary."* Wire a gate to this and an
    /// already-running session keeps egressing after another session tainted the
    /// workspace, until the broadcast lands — which is the TOCTOU bypass.
    pub struct BroadcastCachedAuthority {
        authoritative: Arc<InMemoryTaintAuthority>,
        cached: Mutex<BTreeMap<TaintScope, TaintCause>>,
        landed: AtomicBool,
        reads: AtomicU64,
    }

    impl BroadcastCachedAuthority {
        /// Wrap an authoritative store with a stale cache.
        pub fn new(authoritative: Arc<InMemoryTaintAuthority>) -> Self {
            Self {
                authoritative,
                cached: Mutex::new(BTreeMap::new()),
                landed: AtomicBool::new(false),
                reads: AtomicU64::new(0),
            }
        }

        /// Let the broadcast land: copy the authoritative state into the cache.
        ///
        /// The whole point of the double is that this is a *separate step*. A
        /// strongly-consistent authority has no equivalent, because there is
        /// nothing to refresh.
        pub fn deliver_broadcast(&self) {
            let snapshot = {
                let guard = self.authoritative.marks.lock().unwrap();
                guard.clone()
            };
            *self.cached.lock().unwrap() = snapshot;
            self.landed.store(true, Ordering::SeqCst);
        }

        /// Whether the broadcast has landed.
        pub fn broadcast_landed(&self) -> bool {
            self.landed.load(Ordering::SeqCst)
        }
    }

    impl TaintAuthority for BroadcastCachedAuthority {
        fn read_now(&self, scope: &TaintScope) -> TaintStatus {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let guard = self.cached.lock().unwrap();
            match guard.get(scope) {
                Some(by) => TaintStatus::Tainted { by: *by },
                None => TaintStatus::Untainted,
            }
        }

        fn mark_tainted(&self, scope: &TaintScope, by: TaintCause) {
            // Writes go to the authoritative store, as they would in the real
            // design. Only the *read* path is stale.
            self.authoritative.mark_tainted(scope, by);
        }

        fn read_count(&self) -> u64 {
            self.reads.load(Ordering::SeqCst)
        }
    }

    /// An authority whose `read_now` never increments its counter.
    ///
    /// Exists only so `t_the_contract_check_is_calibrated` can show the
    /// `ReadsAreNotCounted` arm firing: a contract check whose arms are never
    /// observed to fire is a check nobody has calibrated.
    #[derive(Default)]
    pub struct UncountedReadsAuthority {
        inner: InMemoryTaintAuthority,
    }

    impl TaintAuthority for UncountedReadsAuthority {
        fn read_now(&self, scope: &TaintScope) -> TaintStatus {
            self.inner.read_now(scope)
        }
        fn mark_tainted(&self, scope: &TaintScope, by: TaintCause) {
            self.inner.mark_tainted(scope, by);
        }
        fn read_count(&self) -> u64 {
            0
        }
    }

    /// An authority whose second `mark_tainted` UNSETS the mark.
    ///
    /// Exists because census row TA13 showed
    /// [`ContractViolation::MarkWasNotMonotone`] was a published refusal label no
    /// input could produce: every double was monotone, so deleting the contract's
    /// monotonicity re-check was invisible. Monotonicity is a real requirement a
    /// durable store could violate (a last-write-wins upsert would), so the right
    /// fix is to supply the input rather than delete the label.
    #[derive(Default)]
    pub struct NonMonotoneAuthority {
        marks: Mutex<BTreeMap<TaintScope, TaintCause>>,
        writes: AtomicU64,
        reads: AtomicU64,
    }

    impl TaintAuthority for NonMonotoneAuthority {
        fn read_now(&self, scope: &TaintScope) -> TaintStatus {
            self.reads.fetch_add(1, Ordering::SeqCst);
            match self.marks.lock().unwrap().get(scope) {
                Some(by) => TaintStatus::Tainted { by: *by },
                None => TaintStatus::Untainted,
            }
        }
        fn mark_tainted(&self, scope: &TaintScope, by: TaintCause) {
            // The FIRST write marks; the second clears. That is exactly what a
            // store with a racing last-write-wins upsert would do.
            if self.writes.fetch_add(1, Ordering::SeqCst) == 0 {
                self.marks.lock().unwrap().insert(scope.clone(), by);
            } else {
                self.marks.lock().unwrap().remove(scope);
            }
        }
        fn read_count(&self) -> u64 {
            self.reads.load(Ordering::SeqCst)
        }
    }

    /// An authority that reports every scope as tainted.
    ///
    /// The negative-control partner: a gate wired to this refuses everything, so
    /// a test that only ever asserts "refused" cannot distinguish a working gate
    /// from this.
    #[derive(Default)]
    pub struct AlwaysTaintedAuthority {
        reads: AtomicU64,
    }

    impl TaintAuthority for AlwaysTaintedAuthority {
        fn read_now(&self, _scope: &TaintScope) -> TaintStatus {
            self.reads.fetch_add(1, Ordering::SeqCst);
            TaintStatus::Tainted {
                by: PROVIDER_ONLY_CAUSE,
            }
        }
        fn mark_tainted(&self, _scope: &TaintScope, _by: TaintCause) {}
        fn read_count(&self) -> u64 {
            self.reads.load(Ordering::SeqCst)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::doubles::*;
    use super::*;
    use std::sync::Arc;

    fn probe() -> TaintScope {
        TaintScope::new("probe-task", "probe-workspace").unwrap()
    }

    /// The scope key refuses degenerate components, and two scopes differing in
    /// one component are distinct keys.
    #[test]
    fn t_taint_scope_is_a_task_and_workspace_pair() {
        assert_eq!(TaintScope::new("", "ws"), Err(ScopeError::EmptyTask));
        assert_eq!(TaintScope::new("   ", "ws"), Err(ScopeError::EmptyTask));
        assert_eq!(TaintScope::new("t", ""), Err(ScopeError::EmptyWorkspace));
        assert_eq!(
            TaintScope::new("t", " \t "),
            Err(ScopeError::EmptyWorkspace)
        );

        let a = TaintScope::new("t1", "w1").unwrap();
        let b = TaintScope::new("t1", "w2").unwrap();
        let c = TaintScope::new("t2", "w1").unwrap();
        assert_ne!(a, b, "a different workspace is a different scope");
        assert_ne!(a, c, "a different task is a different scope");
        assert_eq!(a, TaintScope::new("t1", "w1").unwrap());
        assert_eq!(a.label(), "task=t1/workspace=w1");
        // And the key does not confuse the two components with each other: the
        // concatenation `t1|w1` must not equal `t|1w1`.
        assert_ne!(
            TaintScope::new("t1", "w1").unwrap(),
            TaintScope::new("t", "1w1").unwrap()
        );
    }

    /// A mark is permanent for its scope, and a *new* task or workspace is the
    /// only route back to untainted.
    #[test]
    fn t_clearing_requires_a_new_task_or_workspace() {
        let authority = InMemoryTaintAuthority::new();
        let tainted = TaintScope::new("task-1", "ws-1").unwrap();
        authority.mark_tainted(&tainted, PROVIDER_ONLY_CAUSE);
        assert!(authority.read_now(&tainted).bars_site_egress());

        // A new grant does not appear here at all — there is no grant dimension
        // in the key, which is the spec's "not merely a new grant".
        // A new workspace for the same task: clean.
        assert_eq!(
            authority.read_now(&TaintScope::new("task-1", "ws-2").unwrap()),
            TaintStatus::Untainted
        );
        // A new task in the same workspace: clean.
        assert_eq!(
            authority.read_now(&TaintScope::new("task-2", "ws-1").unwrap()),
            TaintStatus::Untainted
        );
        // And the original is still barred.
        assert!(authority.read_now(&tainted).bars_site_egress());
        assert_eq!(authority.marked_scopes(), 1);
    }

    /// Monotone: a second mark with a different class keeps the scope barred and
    /// keeps the FIRST cause for the audit record.
    #[test]
    fn t_the_mark_is_monotone() {
        let authority = InMemoryTaintAuthority::new();
        let scope = probe();
        authority.mark_tainted(&scope, PROVIDER_ONLY_CAUSE);
        authority.mark_tainted(&scope, CROSS_CONNECTOR_CAUSE);
        assert_eq!(
            authority.read_now(&scope),
            TaintStatus::Tainted {
                by: PROVIDER_ONLY_CAUSE
            },
            "the first cause must survive"
        );
        assert!(authority.read_now(&scope).bars_site_egress());
    }

    /// **The contract check is calibrated**: run against implementations whose
    /// answers are known independently, one per violation arm, so a check that
    /// always passed (or always failed) would be visible.
    #[test]
    fn t_the_contract_check_is_calibrated() {
        // Known-good.
        let good = InMemoryTaintAuthority::new();
        assert_eq!(strong_consistency_contract(&good, &probe()), Ok(()));

        // Known-bad, and this is the arm deliverable 5 is about: a cached
        // snapshot refreshed by an asynchronous broadcast.
        let authoritative = Arc::new(InMemoryTaintAuthority::new());
        let lagging = BroadcastCachedAuthority::new(Arc::clone(&authoritative));
        assert_eq!(
            strong_consistency_contract(&lagging, &probe()),
            Err(ContractViolation::ReadAfterMarkMissedIt),
            "an async-broadcast authority must fail the contract"
        );
        // And it passes once the broadcast lands — which is the point: it is not
        // broken, it is *late*, and late is what races the egress.
        lagging.deliver_broadcast();
        assert!(lagging.broadcast_landed());
        assert!(lagging.read_now(&probe()).bars_site_egress());

        // Known-bad on the counting arm.
        let uncounted = UncountedReadsAuthority::default();
        assert_eq!(
            strong_consistency_contract(&uncounted, &probe()),
            Err(ContractViolation::ReadsAreNotCounted)
        );

        // Known-bad on the fresh-scope arm.
        let always = AlwaysTaintedAuthority::default();
        assert_eq!(
            strong_consistency_contract(&always, &probe()),
            Err(ContractViolation::FreshScopeReadTainted)
        );

        // Known-bad on the MONOTONICITY arm. Census row TA13: without this the
        // check's third arm had no input that could reach it, so
        // `MarkWasNotMonotone` was a published refusal label nothing could
        // produce and deleting the check was invisible.
        let non_monotone = NonMonotoneAuthority::default();
        assert_eq!(
            strong_consistency_contract(&non_monotone, &probe()),
            Err(ContractViolation::MarkWasNotMonotone),
            "a store whose second write clears the mark must fail the contract"
        );

        // All four arms are now observed to fire, which is what makes this a
        // calibration rather than a check nobody has exercised.
        let observed = [
            ContractViolation::FreshScopeReadTainted,
            ContractViolation::ReadAfterMarkMissedIt,
            ContractViolation::MarkWasNotMonotone,
            ContractViolation::ReadsAreNotCounted,
        ];
        assert_eq!(observed.len(), 4);
    }

    /// Reads are counted, which is what lets the gate's "one read per emit"
    /// property be measured rather than assumed.
    #[test]
    fn t_reads_are_counted() {
        let authority = InMemoryTaintAuthority::new();
        assert_eq!(authority.read_count(), 0);
        let scope = probe();
        authority.read_now(&scope);
        authority.read_now(&scope);
        assert_eq!(authority.read_count(), 2);
        // A write is not a read.
        authority.mark_tainted(&scope, PROVIDER_ONLY_CAUSE);
        assert_eq!(authority.read_count(), 2);
    }

    /// Exactly two of the four egress classes can produce a [`TaintCause`], so a
    /// `site-writeback` or `none` tool result has no value it could taint with.
    ///
    /// This is the claim `PROVIDER_ONLY_CAUSE`'s doc comment rests on, and it is
    /// swept over the whole (closed) class taxonomy rather than spot-checked.
    #[test]
    fn t_the_two_causes_exist_and_the_other_two_do_not() {
        let can_taint: Vec<&str> = EgressClass::ALL
            .iter()
            .copied()
            .filter(|c| TaintCause::for_class(*c).is_some())
            .map(EgressClass::id)
            .collect();
        assert_eq!(can_taint, vec!["provider-only", "cross-connector"]);

        let cannot: Vec<&str> = EgressClass::ALL
            .iter()
            .copied()
            .filter(|c| TaintCause::for_class(*c).is_none())
            .map(EgressClass::id)
            .collect();
        assert_eq!(cannot, vec!["site-writeback", "none"]);
        // The two partitions must cover the taxonomy with no overlap, so a class
        // cannot fall out of both lists.
        assert_eq!(can_taint.len() + cannot.len(), EgressClass::ALL.len());

        assert_eq!(PROVIDER_ONLY_CAUSE.class(), EgressClass::ProviderOnly);
        assert_eq!(CROSS_CONNECTOR_CAUSE.class(), EgressClass::CrossConnector);
    }

    /// The status predicate, both arms, so a mutation collapsing it to a
    /// constant is visible.
    #[test]
    fn t_bars_site_egress_both_arms() {
        assert!(!TaintStatus::Untainted.bars_site_egress());
        for cause in [PROVIDER_ONLY_CAUSE, CROSS_CONNECTOR_CAUSE] {
            assert!(TaintStatus::Tainted { by: cause }.bars_site_egress());
        }
    }
}
