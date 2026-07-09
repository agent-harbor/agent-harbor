// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent liveness, session execution-epoch fencing, and split-brain-safe
//! restart — Task-Resource-Management M8 (§8).
//!
//! The reaper (§4) handles resources whose owner is *gone*. This module handles
//! the harder *live* case: an agent that has crashed — or only *appears* to have
//! crashed — must be restarted/resumed **without ever running two instances that
//! mutate the same branch**. The central hazard is **split-brain**: presuming a
//! live-but-unreachable agent dead and launching a replacement, so two agents
//! concurrently push to the branch's git remote, interleave writes to a shared
//! workspace, publish duplicate results, or corrupt a snapshot.
//!
//! This module is the **pure decision logic** for that model, plus a durable
//! per-session epoch store that integrates it with the real DB layer. It is the
//! agent-level twin of the shard-epoch machinery in
//! [`crate::executor_epoch`]/[`crate::shards`]/[`crate::operations`]:
//!
//! - **§8.1 unreachable ≠ dead.** [`classify_liveness`] can only ever return
//!   [`LivenessVerdict::Live`] or [`LivenessVerdict::Suspect`] — **never**
//!   "dead". A missed heartbeat past the `reattach_window` is *suspect*; a
//!   restart is never authorized on unreachability alone.
//! - **§8.2 fence before replace.** [`SessionEpochFence`] is the in-memory
//!   authoritative-sink fence: a monotonic per-session execution epoch, bumped
//!   at restart, that **rejects any effect carrying an epoch below the highest
//!   accepted** for the session. [`SessionEpochStore`] persists the same
//!   high-water mark durably (the exact structural twin of
//!   [`crate::executor_epoch::ExecutorEpochStore`], keyed by `session_id`).
//! - **§8.3 STONITH the substrate.** [`RestartCoordinator`] models the ordered
//!   decision `bump epoch → idempotent terminate → confirm gone → launch` over
//!   an injectable [`SubstrateController`] (the substrate control plane is the
//!   arbiter, never the agent's cooperation). Production wires the terminate
//!   through the idempotent [`crate::operations`] ledger.
//! - **§8.4 resume from a fenced snapshot.** The [`ResumePlan`] the coordinator
//!   emits always resumes from the **last fenced snapshot**
//!   ([`ResumeSource::FencedSnapshot`]) under the bumped epoch, so a zombie's
//!   post-fence writes are *discarded, not merged*.
//! - **§8.6 never a naked replacement.** [`RestartCoordinator::launch_replacement`]
//!   refuses to authorize a second instance until **either** the substrate
//!   confirms the first gone **or** the epoch fence is bumped *and* the resume
//!   is from a fenced snapshot.

use std::collections::HashMap;
use std::time::Duration;

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

// ---------------------------------------------------------------------------
// §8.2 — the session execution epoch (fencing token)
// ---------------------------------------------------------------------------

/// A monotonic per-session **execution epoch** — the agent-level analogue of the
/// shard epoch (Durable-Execution-State-and-HA §4). A session at rest runs at
/// [`SessionEpoch::INITIAL`]; each restart bumps it. Authoritative side effects
/// carry the epoch under which they were produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionEpoch(i64);

impl SessionEpoch {
    /// The epoch a freshly-started session runs under before any restart.
    pub const INITIAL: SessionEpoch = SessionEpoch(0);

    /// Wrap a raw epoch value.
    pub const fn new(value: i64) -> Self {
        SessionEpoch(value)
    }

    /// The underlying integer (as persisted / carried on effects).
    pub const fn value(self) -> i64 {
        self.0
    }

    /// The next epoch — what a bump produces.
    pub const fn next(self) -> SessionEpoch {
        SessionEpoch(self.0 + 1)
    }
}

impl std::fmt::Display for SessionEpoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The class of authoritative side effect flowing through the AH-mediated sink
/// (§8.2). Every one of these is fenced by the session epoch; a non-authoritative
/// effect (pure local scratch that never leaves the zombie) needs no fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    /// Publishing a result / commit to the session's authoritative record.
    ResultPublish,
    /// Taking a branch snapshot.
    BranchSnapshot,
    /// Pushing to the canonical git remote.
    CanonicalGitPush,
    /// Writing the session's durable outputs.
    DurableSessionOutput,
}

/// The outcome of a sink admitting (or rejecting) an authoritative effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceDecision {
    /// The effect's epoch is current — it is admitted and takes effect.
    Admitted { epoch: SessionEpoch },
    /// The effect's epoch is BELOW the highest accepted for the session — a
    /// stale (fenced) instance. Rejected; the effect is a harmless no-op (§8.2).
    RejectedStale {
        effect_epoch: SessionEpoch,
        highest_accepted: SessionEpoch,
    },
}

impl FenceDecision {
    /// `true` when the effect was admitted (its epoch was current).
    pub fn is_admitted(self) -> bool {
        matches!(self, FenceDecision::Admitted { .. })
    }

    /// `true` when the effect was rejected as stale (fenced).
    pub fn is_rejected(self) -> bool {
        matches!(self, FenceDecision::RejectedStale { .. })
    }
}

/// The in-memory **authoritative side-effect sink fence** (§8.2).
///
/// Holds the highest execution epoch granted per session. Every authoritative
/// effect ([`EffectKind`]) an agent performs through AH flows through
/// [`admit`](Self::admit); an effect carrying an epoch **below** the session's
/// high-water mark is rejected, so a fenced (old) instance — even if alive —
/// becomes a no-op at every sink. Restarting begins by [`bump`](Self::bump)ing
/// the epoch, which is the *sole* authority that advances the mark: admitting an
/// effect never advances it, so a zombie cannot self-promote by replaying.
#[derive(Debug, Default, Clone)]
pub struct SessionEpochFence {
    highest: HashMap<String, SessionEpoch>,
}

impl SessionEpochFence {
    /// A fence with no sessions seen yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The highest epoch granted for `session` — [`SessionEpoch::INITIAL`] when
    /// the session has never been bumped. This is the epoch the *current* live
    /// instance is expected to stamp on its effects.
    pub fn current(&self, session: &str) -> SessionEpoch {
        self.highest.get(session).copied().unwrap_or(SessionEpoch::INITIAL)
    }

    /// **Bump the session epoch (§8.2).** Restarting a session begins here: the
    /// mark advances by one and the new epoch is returned for the replacement to
    /// run under. Every effect from the prior instance (at the old epoch) is now
    /// stale and rejected by [`admit`](Self::admit).
    pub fn bump(&mut self, session: &str) -> SessionEpoch {
        let next = self.current(session).next();
        self.highest.insert(session.to_string(), next);
        next
    }

    /// **Admit an authoritative effect at the sink (§8.2).** Rejects any effect
    /// whose `effect_epoch` is below the highest accepted for the session;
    /// admits it otherwise. This is a *compare-only* check — it never advances
    /// the high-water mark (only [`bump`](Self::bump) does), so replaying an
    /// effect cannot move the fence.
    pub fn admit(
        &self,
        session: &str,
        effect_epoch: SessionEpoch,
        _kind: EffectKind,
    ) -> FenceDecision {
        let highest = self.current(session);
        if effect_epoch < highest {
            FenceDecision::RejectedStale {
                effect_epoch,
                highest_accepted: highest,
            }
        } else {
            FenceDecision::Admitted {
                epoch: effect_epoch,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// §8.1 — health-check semantics: unreachable ≠ dead
// ---------------------------------------------------------------------------

/// The verdict of the canonical executor-liveness policy applied to a session
/// (§8.1). There is **deliberately no `Dead` variant**: a missed heartbeat is
/// *suspect*, never *dead*, so a restart is never authorized on unreachability
/// alone. A partition, a paused VM, an NTP correction, or a GC pause silences a
/// perfectly healthy agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessVerdict {
    /// The executor is heartbeating, or its silence is still inside the
    /// `reattach_window` (salvageable) — do not fence or restart.
    Live,
    /// The executor has been silent past the `reattach_window`. This authorizes
    /// the *fence + STONITH* sequence — it does **not** authorize a bare spawn.
    Suspect,
}

/// A health-check reading for one session's executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthSignal {
    /// Consecutive missed heartbeats (0 = last heartbeat landed on time).
    pub missed_heartbeats: u32,
    /// Elapsed since the last heartbeat was accepted.
    pub elapsed_since_last_heartbeat: Duration,
    /// The one canonical `reattach_window` (Executor-Enrollment / Durable §6).
    pub reattach_window: Duration,
}

/// Classify a session's executor liveness (§8.1). **Cannot return "dead"**:
/// unreachability past the `reattach_window` is [`LivenessVerdict::Suspect`], and
/// anything still within the window (or heartbeating) is [`LivenessVerdict::Live`].
pub fn classify_liveness(signal: HealthSignal) -> LivenessVerdict {
    if signal.missed_heartbeats == 0 || signal.elapsed_since_last_heartbeat < signal.reattach_window
    {
        LivenessVerdict::Live
    } else {
        LivenessVerdict::Suspect
    }
}

// ---------------------------------------------------------------------------
// §8.3 / §8.4 / §8.6 — the safe-restart state machine
// ---------------------------------------------------------------------------

/// The substrate control plane the STONITH sequence drives (§8.3). The arbiter
/// of death is the substrate (cloud API / kernel) — **never** the agent's own
/// cooperation. Production implements this over the idempotent
/// [`crate::operations`] ledger (an idempotent `delete`/`stop` op) plus inventory
/// confirmation; tests inject a fake.
pub trait SubstrateController {
    /// Issue an **idempotent** terminate/stop of the instance's substrate
    /// (terminate/stop the VM, or kill the local process tree / sandbox). A
    /// repeat is a no-op. Returns `Ok` once the control plane has *accepted* the
    /// terminate request (not yet that it is gone — that is [`is_gone`]).
    ///
    /// [`is_gone`]: SubstrateController::is_gone
    fn terminate(&self, instance_id: &str) -> Result<(), String>;

    /// The substrate control plane's authoritative answer to "is it gone?".
    /// Polled after [`terminate`](SubstrateController::terminate) until it
    /// confirms; never derived from the agent's cooperation.
    fn is_gone(&self, instance_id: &str) -> bool;
}

/// Where a replacement resumes the branch from (§8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeSource {
    /// The last **fenced snapshot** (Session-Leadership-Migration) plus persisted
    /// session state — a zombie's post-fence writes are discarded, not merged.
    /// This is the *only* value the coordinator ever emits.
    FencedSnapshot,
    /// The live mutable working set. Never chosen on a restart — present only to
    /// name the unsafe option the model forbids.
    LiveState,
}

/// The authorized plan for launching a replacement (§8.4 + §8.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumePlan {
    /// The bumped epoch the replacement runs (and stamps its effects) under.
    pub epoch: SessionEpoch,
    /// Always [`ResumeSource::FencedSnapshot`] — resume is from the fenced
    /// snapshot, never from live state a zombie might still be touching.
    pub resume_source: ResumeSource,
    /// The fenced snapshot the replacement resumes from.
    pub fenced_snapshot_id: String,
}

/// The ordered phase of the safe-restart sequence (§8.3). Transitions only ever
/// move forward; each step refuses to run out of order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartPhase {
    /// Nothing done yet.
    Idle,
    /// The epoch was bumped — the prior instance's outputs are now fenced (§8.2).
    Fenced,
    /// The idempotent terminate was issued to the substrate (§8.3).
    StonithIssued,
    /// The substrate confirmed the prior instance is gone (§8.3).
    ConfirmedGone,
    /// A replacement was authorized and launched (§8.6).
    ReplacementLaunched,
}

impl RestartPhase {
    fn as_str(self) -> &'static str {
        match self {
            RestartPhase::Idle => "idle",
            RestartPhase::Fenced => "fenced",
            RestartPhase::StonithIssued => "stonith-issued",
            RestartPhase::ConfirmedGone => "confirmed-gone",
            RestartPhase::ReplacementLaunched => "replacement-launched",
        }
    }
}

/// A refusal from the safe-restart state machine. Each variant is a hazard the
/// model exists to prevent.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RestartError {
    /// Restart was attempted while the executor is [`LivenessVerdict::Live`] —
    /// unreachability alone never authorizes a restart (§8.1).
    #[error("refusing to restart a Live session (§8.1: unreachable != dead)")]
    NotSuspect,
    /// A step was invoked out of the `bump → stonith → confirm → launch` order.
    #[error("out-of-order restart step: cannot run {step} from phase '{phase}'")]
    OutOfOrder {
        step: &'static str,
        phase: &'static str,
    },
    /// The substrate terminate call failed; the sequence cannot proceed.
    #[error("STONITH terminate failed: {0}")]
    Stonith(String),
    /// The hard rule (§8.6): a replacement was requested but the prior instance
    /// is neither substrate-confirmed-gone nor (fenced AND resumed from a fenced
    /// snapshot). "Looks unreachable" authorizes fencing + STONITH; it never
    /// authorizes a bare spawn.
    #[error(
        "naked replacement refused (§8.6): prior instance is neither \
         substrate-confirmed-gone nor fenced+resumed-from-fenced-snapshot"
    )]
    NakedReplacementRefused,
}

/// The **safe-restart state machine** (§8.3, §8.4, §8.6).
///
/// Drives one session's replacement through the mandatory order — bump the
/// session epoch, STONITH the substrate, confirm it gone, then (and only then,
/// or via the fenced-snapshot shortcut) launch the replacement — and refuses any
/// path that could put two mutating instances on the branch at once. It is pure:
/// it holds only decision state and calls out through the injected
/// [`SessionEpochFence`] (the shared sink) and [`SubstrateController`].
#[derive(Debug, Clone)]
pub struct RestartCoordinator {
    session_id: String,
    instance_id: String,
    fenced_snapshot_id: String,
    phase: RestartPhase,
    bumped_epoch: Option<SessionEpoch>,
}

impl RestartCoordinator {
    /// Begin a restart plan for `session_id`'s current `instance_id`, resuming
    /// from `fenced_snapshot_id` (the last fenced snapshot, §8.4).
    pub fn new(
        session_id: impl Into<String>,
        instance_id: impl Into<String>,
        fenced_snapshot_id: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            instance_id: instance_id.into(),
            fenced_snapshot_id: fenced_snapshot_id.into(),
            phase: RestartPhase::Idle,
            bumped_epoch: None,
        }
    }

    /// The current phase of the sequence.
    pub fn phase(&self) -> RestartPhase {
        self.phase
    }

    /// The epoch produced by [`fence`](Self::fence), once run.
    pub fn bumped_epoch(&self) -> Option<SessionEpoch> {
        self.bumped_epoch
    }

    /// **Step 1 — fence before replace (§8.2).** Refuses unless the executor is
    /// [`LivenessVerdict::Suspect`] (§8.1). Bumps the session epoch on the shared
    /// `fence`, so the prior instance's authoritative outputs are rejected at
    /// every sink from now on. Returns the bumped epoch.
    pub fn fence(
        &mut self,
        verdict: LivenessVerdict,
        fence: &mut SessionEpochFence,
    ) -> Result<SessionEpoch, RestartError> {
        if self.phase != RestartPhase::Idle {
            return Err(RestartError::OutOfOrder {
                step: "fence",
                phase: self.phase.as_str(),
            });
        }
        if verdict != LivenessVerdict::Suspect {
            return Err(RestartError::NotSuspect);
        }
        let epoch = fence.bump(&self.session_id);
        self.bumped_epoch = Some(epoch);
        self.phase = RestartPhase::Fenced;
        Ok(epoch)
    }

    /// **Step 2 — STONITH the substrate (§8.3).** Issues the idempotent terminate
    /// through `substrate`. Requires the epoch to have been bumped first
    /// (`Fenced`); idempotent to re-issue while `StonithIssued`.
    pub fn stonith(&mut self, substrate: &dyn SubstrateController) -> Result<(), RestartError> {
        if !matches!(
            self.phase,
            RestartPhase::Fenced | RestartPhase::StonithIssued
        ) {
            return Err(RestartError::OutOfOrder {
                step: "stonith",
                phase: self.phase.as_str(),
            });
        }
        substrate.terminate(&self.instance_id).map_err(RestartError::Stonith)?;
        self.phase = RestartPhase::StonithIssued;
        Ok(())
    }

    /// **Step 3 — confirm gone (§8.3).** Polls the substrate control plane (the
    /// arbiter). Returns `true` and advances to `ConfirmedGone` once the prior
    /// instance is confirmed gone; returns `false` (staying `StonithIssued`)
    /// while it is not yet confirmed. Requires `StonithIssued` first.
    pub fn confirm_gone(
        &mut self,
        substrate: &dyn SubstrateController,
    ) -> Result<bool, RestartError> {
        if !matches!(
            self.phase,
            RestartPhase::StonithIssued | RestartPhase::ConfirmedGone
        ) {
            return Err(RestartError::OutOfOrder {
                step: "confirm_gone",
                phase: self.phase.as_str(),
            });
        }
        if substrate.is_gone(&self.instance_id) {
            self.phase = RestartPhase::ConfirmedGone;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// **Step 4 — never a naked replacement (§8.4 + §8.6).** Authorizes and
    /// launches the replacement iff **either** the substrate confirmed the prior
    /// instance gone (`ConfirmedGone`), **or** the epoch was bumped
    /// (`Fenced`/`StonithIssued`) *and* `resume_from_fenced_snapshot` is `true`.
    /// Otherwise refuses with [`RestartError::NakedReplacementRefused`]. The
    /// returned [`ResumePlan`] always resumes from the fenced snapshot under the
    /// bumped epoch (§8.4).
    pub fn launch_replacement(
        &mut self,
        resume_from_fenced_snapshot: bool,
    ) -> Result<ResumePlan, RestartError> {
        let confirmed_gone = self.phase == RestartPhase::ConfirmedGone;
        let fenced = matches!(
            self.phase,
            RestartPhase::Fenced | RestartPhase::StonithIssued | RestartPhase::ConfirmedGone
        );
        let authorized = confirmed_gone || (fenced && resume_from_fenced_snapshot);
        if !authorized {
            return Err(RestartError::NakedReplacementRefused);
        }
        // Reaching a fenced phase guarantees the epoch was bumped.
        let epoch = self.bumped_epoch.ok_or(RestartError::NakedReplacementRefused)?;
        // §8.4: resume is ALWAYS from the fenced snapshot, so a zombie's
        // post-fence writes are discarded, never merged — even on the confirmed-
        // gone path.
        self.phase = RestartPhase::ReplacementLaunched;
        Ok(ResumePlan {
            epoch,
            resume_source: ResumeSource::FencedSnapshot,
            fenced_snapshot_id: self.fenced_snapshot_id.clone(),
        })
    }
}

// ---------------------------------------------------------------------------
// §8.2 — durable session-epoch store (twin of ExecutorEpochStore)
// ---------------------------------------------------------------------------

/// Errors specific to the durable session-epoch store.
#[derive(Debug, thiserror::Error)]
pub enum SessionEpochStoreError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Result alias for the durable session-epoch store.
pub type SessionEpochStoreResult<T> = std::result::Result<T, SessionEpochStoreError>;

/// The **durable** per-session highest-granted-epoch store (§8.2).
///
/// The structural twin of [`crate::executor_epoch::ExecutorEpochStore`], keyed by
/// `session_id` instead of `(cell_id, shard_id)`. It gives the session fence its
/// durability across a server process restart: an in-memory high-water mark
/// would not fence a stale agent whose buffered output lands after the server
/// that bumped its epoch restarts. [`admit`](Self::admit) is the same
/// compare-only sink check the in-memory [`SessionEpochFence`] applies;
/// [`bump`](Self::bump) advances the durable mark.
pub struct SessionEpochStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SessionEpochStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// The highest epoch granted for `session`, or [`SessionEpoch::INITIAL`] when
    /// the session has never been bumped.
    pub async fn current(&self, session_id: &str) -> SessionEpochStoreResult<SessionEpoch> {
        let sql = portable(
            self.pool,
            "SELECT accepted_epoch FROM session_execution_epochs WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(self.pool).await?;
        Ok(match row {
            None => SessionEpoch::INITIAL,
            Some(row) => SessionEpoch::new(row.try_get::<i64, _>("accepted_epoch")?),
        })
    }

    /// **Bump the session epoch durably (§8.2).** Advances the stored high-water
    /// mark by one (inserting it at `1` on first sight) and returns the new
    /// epoch. This is the *sole* authority that advances the mark.
    pub async fn bump(&self, session_id: &str) -> SessionEpochStoreResult<SessionEpoch> {
        let now = db_now(self.pool).await?;
        // Atomic insert-or-increment: first bump lands `1`, subsequent bumps add
        // one to the stored value. The high-water mark only ever moves up.
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO session_execution_epochs (session_id, accepted_epoch, updated_at)
            VALUES (?, 1, ?)
            ON CONFLICT(session_id) DO UPDATE SET
                accepted_epoch = session_execution_epochs.accepted_epoch + 1,
                updated_at = excluded.updated_at
            "#,
        )
        .await?;
        sqlx::query(&sql).bind(session_id).bind(&now).execute(self.pool).await?;
        self.current(session_id).await
    }

    /// **Admit an authoritative effect against the durable mark (§8.2).** Rejects
    /// any effect whose `effect_epoch` is below the highest granted for the
    /// session; admits it otherwise. Compare-only — it never advances the mark
    /// (mirrors [`SessionEpochFence::admit`]).
    pub async fn admit(
        &self,
        session_id: &str,
        effect_epoch: SessionEpoch,
    ) -> SessionEpochStoreResult<FenceDecision> {
        let highest = self.current(session_id).await?;
        Ok(if effect_epoch < highest {
            FenceDecision::RejectedStale {
                effect_epoch,
                highest_accepted: highest,
            }
        } else {
            FenceDecision::Admitted {
                epoch: effect_epoch,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use std::cell::Cell;

    // ----- §8.2 pure fence -------------------------------------------------

    #[test]
    fn fence_rejects_below_highest_and_admits_current() {
        let mut fence = SessionEpochFence::new();
        // Unseen session runs at INITIAL and its effects are admitted.
        assert_eq!(fence.current("s"), SessionEpoch::INITIAL);
        assert!(fence.admit("s", SessionEpoch::INITIAL, EffectKind::ResultPublish).is_admitted());

        // Restart bumps the epoch to 1.
        let e1 = fence.bump("s");
        assert_eq!(e1, SessionEpoch::new(1));

        // The prior instance's effect (epoch 0) is now stale → rejected.
        let stale = fence.admit("s", SessionEpoch::INITIAL, EffectKind::CanonicalGitPush);
        assert_eq!(
            stale,
            FenceDecision::RejectedStale {
                effect_epoch: SessionEpoch::INITIAL,
                highest_accepted: SessionEpoch::new(1),
            }
        );
        // The replacement's effect (epoch 1) is admitted.
        assert!(fence.admit("s", e1, EffectKind::BranchSnapshot).is_admitted());

        // Admitting does not advance the mark (only bump does).
        assert_eq!(fence.current("s"), SessionEpoch::new(1));

        // A different session has an independent mark.
        assert_eq!(fence.current("other"), SessionEpoch::INITIAL);
    }

    // ----- §8.1 liveness ---------------------------------------------------

    #[test]
    fn classify_liveness_never_returns_dead_and_treats_silence_as_suspect() {
        let win = Duration::from_secs(120);
        // Heartbeating → Live.
        assert_eq!(
            classify_liveness(HealthSignal {
                missed_heartbeats: 0,
                elapsed_since_last_heartbeat: Duration::from_secs(1),
                reattach_window: win,
            }),
            LivenessVerdict::Live
        );
        // Silent but within the reattach window → still Live (salvageable).
        assert_eq!(
            classify_liveness(HealthSignal {
                missed_heartbeats: 3,
                elapsed_since_last_heartbeat: Duration::from_secs(60),
                reattach_window: win,
            }),
            LivenessVerdict::Live
        );
        // Silent past the reattach window → Suspect (never Dead).
        assert_eq!(
            classify_liveness(HealthSignal {
                missed_heartbeats: 6,
                elapsed_since_last_heartbeat: Duration::from_secs(300),
                reattach_window: win,
            }),
            LivenessVerdict::Suspect
        );
    }

    // ----- §8.3/§8.6 restart state machine ---------------------------------

    struct FakeSubstrate {
        gone: Cell<bool>,
        confirm_after: Cell<u32>,
        terminate_calls: Cell<u32>,
        fail: bool,
    }

    impl FakeSubstrate {
        fn new(confirm_after: u32) -> Self {
            Self {
                gone: Cell::new(false),
                confirm_after: Cell::new(confirm_after),
                terminate_calls: Cell::new(0),
                fail: false,
            }
        }
        fn failing() -> Self {
            Self {
                gone: Cell::new(false),
                confirm_after: Cell::new(0),
                terminate_calls: Cell::new(0),
                fail: true,
            }
        }
    }

    impl SubstrateController for FakeSubstrate {
        fn terminate(&self, _instance_id: &str) -> Result<(), String> {
            if self.fail {
                return Err("control plane rejected terminate".to_string());
            }
            self.terminate_calls.set(self.terminate_calls.get() + 1);
            Ok(())
        }
        fn is_gone(&self, _instance_id: &str) -> bool {
            // Confirm only after `confirm_after` polls (models the substrate
            // taking time to reap), then stays gone.
            if self.gone.get() {
                return true;
            }
            let remaining = self.confirm_after.get();
            if remaining == 0 {
                self.gone.set(true);
                true
            } else {
                self.confirm_after.set(remaining - 1);
                false
            }
        }
    }

    #[test]
    fn restart_refuses_when_live() {
        let mut fence = SessionEpochFence::new();
        let mut coord = RestartCoordinator::new("s", "vm-1", "snap-0");
        assert_eq!(
            coord.fence(LivenessVerdict::Live, &mut fence),
            Err(RestartError::NotSuspect)
        );
        assert_eq!(coord.phase(), RestartPhase::Idle);
    }

    #[test]
    fn restart_full_ordered_sequence_confirmed_gone() {
        let mut fence = SessionEpochFence::new();
        let sub = FakeSubstrate::new(1);
        let mut coord = RestartCoordinator::new("s", "vm-1", "snap-0");

        let epoch = coord.fence(LivenessVerdict::Suspect, &mut fence).unwrap();
        assert_eq!(epoch, SessionEpoch::new(1));
        assert_eq!(coord.phase(), RestartPhase::Fenced);

        coord.stonith(&sub).unwrap();
        assert_eq!(coord.phase(), RestartPhase::StonithIssued);

        // First poll: not gone yet.
        assert!(!coord.confirm_gone(&sub).unwrap());
        assert_eq!(coord.phase(), RestartPhase::StonithIssued);
        // Second poll: confirmed.
        assert!(coord.confirm_gone(&sub).unwrap());
        assert_eq!(coord.phase(), RestartPhase::ConfirmedGone);

        let plan = coord.launch_replacement(true).unwrap();
        assert_eq!(plan.epoch, SessionEpoch::new(1));
        assert_eq!(plan.resume_source, ResumeSource::FencedSnapshot);
        assert_eq!(coord.phase(), RestartPhase::ReplacementLaunched);
        assert_eq!(sub.terminate_calls.get(), 1);
    }

    #[test]
    fn naked_replacement_refused_before_fence_and_without_snapshot() {
        // Straight to launch from Idle → refused (§8.6).
        let mut coord = RestartCoordinator::new("s", "vm-1", "snap-0");
        assert_eq!(
            coord.launch_replacement(true),
            Err(RestartError::NakedReplacementRefused)
        );

        // Fenced but not confirmed gone AND not resuming from snapshot → refused.
        let mut fence = SessionEpochFence::new();
        let mut coord = RestartCoordinator::new("s", "vm-1", "snap-0");
        coord.fence(LivenessVerdict::Suspect, &mut fence).unwrap();
        assert_eq!(
            coord.launch_replacement(false),
            Err(RestartError::NakedReplacementRefused)
        );
        // But fenced + resume-from-fenced-snapshot is allowed (the §8.4 shortcut).
        assert!(coord.launch_replacement(true).is_ok());
    }

    #[test]
    fn stonith_out_of_order_before_fence_is_refused() {
        let sub = FakeSubstrate::new(0);
        let mut coord = RestartCoordinator::new("s", "vm-1", "snap-0");
        assert!(matches!(
            coord.stonith(&sub),
            Err(RestartError::OutOfOrder {
                step: "stonith",
                ..
            })
        ));
    }

    #[test]
    fn stonith_failure_propagates_and_blocks_progress() {
        let mut fence = SessionEpochFence::new();
        let sub = FakeSubstrate::failing();
        let mut coord = RestartCoordinator::new("s", "vm-1", "snap-0");
        coord.fence(LivenessVerdict::Suspect, &mut fence).unwrap();
        assert!(matches!(coord.stonith(&sub), Err(RestartError::Stonith(_))));
        assert_eq!(coord.phase(), RestartPhase::Fenced);
    }

    // ----- §8.2 durable store ---------------------------------------------

    #[tokio::test]
    async fn durable_store_bumps_and_fences_stale_output() {
        let db = Database::open_in_memory().await.unwrap();
        let store = SessionEpochStore::new(db.pool());

        // Fresh session: INITIAL, effects admitted.
        assert_eq!(store.current("s").await.unwrap(), SessionEpoch::INITIAL);
        assert!(store.admit("s", SessionEpoch::INITIAL).await.unwrap().is_admitted());

        // Durable bump → 1 (survives across store handles).
        assert_eq!(store.bump("s").await.unwrap(), SessionEpoch::new(1));
        let store2 = SessionEpochStore::new(db.pool());
        assert_eq!(store2.current("s").await.unwrap(), SessionEpoch::new(1));

        // A stale effect (epoch 0 < 1) is rejected durably.
        assert!(store2.admit("s", SessionEpoch::INITIAL).await.unwrap().is_rejected());
        // The current effect (epoch 1) is admitted.
        assert!(store2.admit("s", SessionEpoch::new(1)).await.unwrap().is_admitted());

        // A second bump → 2; another session is independent.
        assert_eq!(store2.bump("s").await.unwrap(), SessionEpoch::new(2));
        assert_eq!(
            store2.current("other").await.unwrap(),
            SessionEpoch::INITIAL
        );
    }
}
