// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's evaluation scheduler (`specs/Manager-Agent.md` § The
//! evaluation scheduler): one timer per waiting item of the server's inbox,
//! which at the item's fire time calls
//! [`DecisionFramework::decide`](ah_manager_agent::decision::DecisionFramework::decide)
//! and carries the decision out through `Session::deliver`
//! ([`deliver_manager_decision`]).
//!
//! # When an item is evaluated
//!
//! [`ItemTimer`] holds the rules, as a pure function of the times it is
//! given (nothing in it reads a clock):
//!
//! - **The first evaluation** is [`evaluation_at`] under the item's timing
//!   mode (`--auto-answer-timing`). The elapsed schedule first fires at the
//!   **acting point**: the session's cache lifetime minus the fire margin
//!   ([`fire_margin`]), measured from the entry, so the Manager acts while the
//!   cache is warm. The lifetime is the warmth estimate's, capped at
//!   `manager.acting-lifetime` (1 h), and the cap without an estimate: 54
//!   minutes with no decision history, about 4 minutes for a 5-minute API
//!   cache.
//! - **After an evaluation that defers**, the elapsed schedule waits for the
//!   item's autonomy curve to reach the **acting bias**
//!   ([`AutonomyCurve::time_to_reach`]); a curve that never reaches it plans
//!   nothing more on the elapsed schedule.
//! - **Warmth is judged when an evaluation is planned or re-planned**, not
//!   when it fires (operator decision, 2026-11-10). An evaluation fires at
//!   its planned time even if the estimate has since moved from `warm` to
//!   `expiring`, which for a lifetime of ten minutes or less it always has.
//!   The runner re-plans an item only when its estimate's deadline, lifetime,
//!   confidence or stake qualification changes, or the cache stops being
//!   alive ([`DeadlineBasis`]); the estimate's own timed moves do not re-plan.
//! - **An evaluation that delivers nothing re-plans the item** at the next
//!   point on its elapsed schedule: the next point where the curve reaches the
//!   acting bias or changes shape ([`AutonomyCurve::next_change_after`]), or a
//!   new warmth estimate's deadline. A deadline already evaluated is not
//!   evaluated again (operator decision, 2026-11-10).
//! - **The timer is held while the operator has the item open**
//!   ([`EvaluationHolds`]): nothing fires, and the elapsed schedule resumes
//!   with the time already elapsed (`specs/Agent-Question-Automation.md`
//!   § The answering timeline). A deadline is the cache's, so holding does not
//!   move it; one that passed during the hold fires on release.
//! - **The timer is cancelled when the operator answers**: the answer
//!   releases the wait, the item leaves the inbox, and its timer goes with it.
//!
//! # What an evaluation does
//!
//! [`ManagerItemEvaluator`] decides under the boundary the session's
//! `--auto-answer` set compiles to ([`session_boundary`]). Consent is the
//! session's `--auto-answer` configuration (B34, decided 2026-11-26 by
//! operator, relayed by fm-mgr): a session not configured with
//! auto-answering (no stored set, as a direct session launched without
//! `--auto-answer` or a task that named none, or a set naming no category
//! of the boundary) gets no automated Manager action, not even `continue`.
//! Before it claims an item or asks the Manager, the evaluator reads the
//! session's consent (its own row; for another server's item, the item's
//! `manager` or the owner's session) and checks the item's kind against it
//! ([`boundary_covers`]): a question needs `questions`, a permission gate
//! `permissions`, an ended turn any category. An item it does not cover is
//! not evaluated and is left to the operator; its point is used up as a
//! deferral's, so it is not retried a minute later. The owner's check when
//! a decision arrives applies the same rule, as a race guard. Every
//! evaluation, elapsed or at a deadline,
//! carries out only what [`deadline_step`] allows: a category that is not
//! permitted may only `continue`, and a session held on its question receives
//! nothing but a permitted answer (the delivery seam refuses anything else to
//! it too, `ManagerDelivery::carry_out`). A login
//! request is never evaluated: the Manager cannot log in for the operator.
//!
//! A reframe or a pass-on (FM-AREQ55) delivers nothing and ends the
//! scheduler's work on the wait, as a delivery does. What the Manager did
//! with the item (a delivered answer, a reframe, a pass-on) is kept in the
//! item's record as its disposition, which the inbox serves on the item as
//! `managerDisposition` ([`disposition_for`]).
//!
//! The scheduler starts only when the server is given a Manager LLM
//! ([`ManagerEvaluationSlot`]); without one it cannot decide anything.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ah_domain_types::AutoAnswerTiming;
use ah_inbox::{InboxItemKind, SelectorConfig};
use ah_lib_loader::AhLib;
use ah_llm_cost::{CacheWarmth, WarmthConfidence, WarmthState};
use ah_manager_agent::decision::{
    AutonomyCurve, CacheDeadline, ConsentBoundary, ConsentDecision, DEFAULT_OPERATOR_ANSWERS,
    DeadlineConfidence, DeadlineEvaluation, DeadlineStep, DecisionContext, DecisionError,
    DecisionFramework, DecisionPoint, DecisionTimes, Evaluation, EvaluationReason,
    ManagerActionKind, ManagerLlm, ManagerLlmError, OperatorAnswer, OutstandingRequest,
    PromptAssembler, QuestionGate, consent_boundary_from_categories, deadline_step, evaluation_at,
    fire_margin, read_operator_answers, session_status_of,
};
use ah_rest_api_contract::{
    InboxClaimOutcome, InboxManagerDisposition, ManagerDecisionAnswer, ManagerDecisionDelivery,
    ManagerDecisionOutcome, SessionEvent,
};

use crate::inbox::WaitingItem;
use crate::session_delivery::deliver_manager_decision;
use crate::state::AppState;

/// The default of `manager.acting-bias`: the autonomy bias at which the
/// Manager decides an item again after an evaluation that deferred
/// (`specs/Manager-Agent.md` § The evaluation scheduler; operator decisions
/// of 2026-11-10 and 2026-11-11). Two hours on the default curve. It does not
/// place the first evaluation: that is the acting point.
pub const DEFAULT_ACTING_BIAS: f64 = 0.5;

/// The default of `manager.acting-lifetime`: the cache lifetime the acting
/// point is computed from when the server has no warmth estimate for the
/// session, and the cap on an estimate's lifetime when it has one (operator
/// decisions, 2026-11-11). A Claude Code subscription's
/// cache lifetime, so the Manager acts at 54 minutes with no decision
/// history.
pub const DEFAULT_ACTING_LIFETIME: Duration = Duration::from_secs(60 * 60);

/// The first segment of every scheduler's claimant on the wire
/// ([`SchedulerClaimant::wire`]).
pub const EVALUATION_SCHEDULER_CLAIMANT_PREFIX: &str = "evaluation-scheduler";

/// Whom a server's scheduler claims items as (`specs/Manager-Agent.md`
/// § The evaluation scheduler, "No double decisions" and "Sessions on other
/// servers", "The claimant names its server"). A key, not one name shared by
/// every server: two servers' schedulers that claimed under one name would
/// both "hold" the same claim, on the owner of the item as well as on their
/// own server.
///
/// The key names the scheduler's server. It is a structure so that a tenant
/// can be added to it later, as a further segment of its wire form
/// `evaluation-scheduler:<server>`.
///
/// The server segment is this server process's instance id, a fresh UUID
/// each time a server's scheduler is set up ([`Self::for_this_server`]),
/// not the machine's device id: a hub and a daemon on one host, under one
/// OS user, share a device id (`ah_device_id` is the host's machine id and
/// the user), and would then share a claimant. Claims are in memory and
/// last minutes, and a restart ends every evaluation in flight, so a
/// restarted scheduler that claims under a new id holds nothing its previous
/// run held; that run's claims on other servers lapse there on their own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SchedulerClaimant {
    server: String,
}

impl SchedulerClaimant {
    /// The key of the scheduler of server instance `server`.
    pub fn for_server(server: impl Into<String>) -> Self {
        Self {
            server: server.into(),
        }
    }

    /// The key of a scheduler set up now: a server instance id no other
    /// server has.
    pub fn for_this_server() -> Self {
        Self::for_server(uuid::Uuid::new_v4().simple().to_string())
    }

    /// The server instance the key names.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// The claimant string the claim routes and [`InboxClaims`] carry:
    /// `evaluation-scheduler:<server>`.
    ///
    /// [`InboxClaims`]: crate::inbox_claims::InboxClaims
    pub fn wire(&self) -> String {
        format!("{EVALUATION_SCHEDULER_CLAIMANT_PREFIX}:{}", self.server)
    }

    /// The key a claimant string names, when it is a scheduler's.
    pub fn parse(wire: &str) -> Option<Self> {
        let server = wire.strip_prefix(EVALUATION_SCHEDULER_CLAIMANT_PREFIX)?.strip_prefix(':')?;
        (!server.is_empty()).then(|| Self::for_server(server))
    }
}

impl std::fmt::Display for SchedulerClaimant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.wire())
    }
}

/// How many of the agent's latest messages an evaluation shows the Manager.
const RECENT_MESSAGES: usize = 5;

/// How much of each message it shows.
const MESSAGE_CHARS: usize = 2_000;

/// How soon a failed read of the inbox is retried.
const INBOX_READ_RETRY: Duration = Duration::from_secs(5);

/// How often the inbox is read again while the server has a fleet: a
/// connected server's items change without telling this server.
const FLEET_INBOX_POLL: Duration = Duration::from_secs(15);

/// The shortest wait before a remote claim is renewed again.
const MIN_RENEWAL_WAIT_MS: u64 = 1_000;

/// How soon an evaluation that did not reach a decision is retried.
pub const EVALUATION_RETRY: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Configuration

/// What the scheduler needs to run: the Manager LLM it decides with, and the
/// schedule's settings.
#[derive(Clone)]
pub struct ManagerEvaluationSetup {
    /// The Manager LLM boundary.
    pub llm: Arc<dyn ManagerLlm>,
    /// The bias at which the Manager decides again after a deferral
    /// (`manager.acting-bias`).
    pub acting_bias: f64,
    /// The cache lifetime the acting point uses when the server has no
    /// estimate for the session, and the cap on an estimate's lifetime
    /// (`manager.acting-lifetime`).
    pub acting_lifetime: Duration,
    /// The autonomy curve that governs every item: `time-to-answer` is not
    /// built, and no configuration sets another curve yet.
    pub curve: AutonomyCurve,
    /// The items the operator has open.
    pub holds: EvaluationHolds,
    /// Whom the scheduler claims an item as before it evaluates it, on its
    /// own server and on the server that owns the item.
    pub claimant: SchedulerClaimant,
}

impl ManagerEvaluationSetup {
    /// A setup over `llm` with the default acting bias and curve.
    pub fn new(llm: Arc<dyn ManagerLlm>) -> Self {
        Self {
            llm,
            acting_bias: DEFAULT_ACTING_BIAS,
            acting_lifetime: DEFAULT_ACTING_LIFETIME,
            curve: AutonomyCurve::default_curve(),
            holds: EvaluationHolds::default(),
            claimant: SchedulerClaimant::for_this_server(),
        }
    }
}

/// The schedule's settings the host configures (`manager.acting-lifetime`
/// and `manager.acting-bias`, `specs/Configuration.md` → `[manager]`
/// Section), applied to whatever [`ManagerEvaluationSetup`] the server is
/// given when its scheduler starts ([`start_evaluation_scheduler`]). A key
/// left unset keeps the setup's own value, the default for a setup made by
/// [`ManagerEvaluationSetup::new`].
///
/// They are applied there, not where a setup is made, because the setup is
/// made by whichever Manager mechanism the server installs
/// (`crate::manager_fresh_spawn`), and the schedule is the scheduler's, not
/// the mechanism's.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ManagerScheduleSettings {
    /// `manager.acting-lifetime`: the cache lifetime the acting point uses
    /// when the server has no estimate for the session, and the cap on an
    /// estimate's lifetime.
    pub acting_lifetime: Option<Duration>,
    /// `manager.acting-bias`: the bias at which the Manager decides again
    /// after a deferral, within `0.0..=1.0`.
    pub acting_bias: Option<f64>,
}

impl ManagerScheduleSettings {
    /// Whether no key is set, so applying them changes nothing.
    pub fn is_empty(&self) -> bool {
        self.acting_lifetime.is_none() && self.acting_bias.is_none()
    }

    /// `setup` with the keys that are set.
    pub fn apply(&self, mut setup: ManagerEvaluationSetup) -> ManagerEvaluationSetup {
        if let Some(lifetime) = self.acting_lifetime {
            setup.acting_lifetime = lifetime;
        }
        if let Some(bias) = self.acting_bias {
            setup.acting_bias = bias;
        }
        setup
    }
}

impl std::fmt::Debug for ManagerEvaluationSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagerEvaluationSetup")
            .field("acting_bias", &self.acting_bias)
            .field("acting_lifetime", &self.acting_lifetime)
            .field("curve", &self.curve)
            .finish_non_exhaustive()
    }
}

/// Where the server is given its [`ManagerEvaluationSetup`] (the pattern of
/// [`crate::fleet_upstream::FleetUpstreamSlot`]). Empty by default: a server
/// with no Manager LLM schedules no evaluations.
#[derive(Clone, Default)]
pub struct ManagerEvaluationSlot {
    inner: Arc<RwLock<Option<ManagerEvaluationSetup>>>,
    /// Why the server could not start its Manager, when it tried.
    refusal: Arc<RwLock<Option<String>>>,
}

impl ManagerEvaluationSlot {
    /// Install `setup`, replacing any installed one. Read when the server
    /// starts.
    pub fn install(&self, setup: ManagerEvaluationSetup) {
        *self.inner.write().unwrap_or_else(|poison| poison.into_inner()) = Some(setup);
    }

    /// The installed setup, if any.
    pub fn get(&self) -> Option<ManagerEvaluationSetup> {
        self.inner.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// Record why the server could not start its Manager
    /// (`crate::manager_fresh_spawn::install`).
    pub fn refuse(&self, why: String) {
        *self.refusal.write().unwrap_or_else(|poison| poison.into_inner()) = Some(why);
    }

    /// Why the server could not start its Manager, when it tried.
    pub fn refusal(&self) -> Option<String> {
        self.refusal.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }
}

impl std::fmt::Debug for ManagerEvaluationSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagerEvaluationSlot")
            .field("installed", &self.get().is_some())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Holds

/// How long a viewing heartbeat holds its session's item: 60 s after the
/// last one (operator decision, 2026-11-11; surfaces send one every 20 s, so
/// two lost in a row do not release it).
pub const VIEWING_LEASE: Duration = Duration::from_secs(60);

/// The items the operator has open, which the scheduler does not evaluate
/// while they are (`specs/Agent-Question-Automation.md` § The answering
/// timeline). Cloning shares it.
///
/// Two things hold an item: an in-process [`EvaluationHold`], and a viewing
/// heartbeat for the item's session (`PUT /api/v1/sessions/{id}/viewing`,
/// `specs/Manager-Agent.md` § The evaluation scheduler, "What holds an item:
/// viewer heartbeats"), which holds whichever item the session waits on
/// until its [`VIEWING_LEASE`] runs out.
#[derive(Clone, Default)]
pub struct EvaluationHolds {
    held: Arc<Mutex<HashMap<String, usize>>>,
    /// Session id → when its viewing lease ends, in Unix ms on the
    /// scheduler's clock. An ended lease stays until the scheduler has seen
    /// it end ([`Self::prune_viewing`]), so it releases the item at the
    /// time the lease ended rather than whenever it next looks.
    viewing: Arc<Mutex<HashMap<String, u64>>>,
    changed: Arc<tokio::sync::Notify>,
}

/// Keeps one item held; dropping it releases the hold.
#[derive(Debug)]
pub struct EvaluationHold {
    holds: EvaluationHolds,
    item_id: String,
}

impl EvaluationHolds {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hold `item_id` until the returned guard is dropped. Holds nest: the
    /// item stays held while any guard for it lives.
    pub fn hold(&self, item_id: &str) -> EvaluationHold {
        *self.lock().entry(item_id.to_string()).or_default() += 1;
        self.changed.notify_waiters();
        EvaluationHold {
            holds: self.clone(),
            item_id: item_id.to_string(),
        }
    }

    /// Whether `item_id` is held now.
    pub fn is_held(&self, item_id: &str) -> bool {
        self.lock().get(item_id).is_some_and(|count| *count > 0)
    }

    fn viewing_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
        self.viewing.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A viewing heartbeat for `session_id` at `now_ms`: its item is held
    /// until [`VIEWING_LEASE`] after it. A heartbeat never shortens a lease.
    pub fn viewing(&self, session_id: &str, now_ms: u64) {
        let until = now_ms.saturating_add(millis(VIEWING_LEASE));
        let mut viewing = self.viewing_lock();
        let lease = viewing.entry(session_id.to_string()).or_default();
        // Only a heartbeat that starts a hold wakes the scheduler: a renewal
        // of a live lease changes nothing it acts on until the lease ends,
        // which it already wakes for, and waking it re-reads the inbox.
        let starts = *lease <= now_ms;
        *lease = (*lease).max(until);
        drop(viewing);
        if starts {
            self.changed.notify_waiters();
        }
    }

    /// When `session_id`'s viewing lease ends, or ended if the scheduler has
    /// not yet seen it end; `None` when there is none.
    pub fn viewed_until(&self, session_id: &str) -> Option<u64> {
        self.viewing_lock().get(session_id).copied()
    }

    /// Forget the leases that ended by `now_ms`.
    fn prune_viewing(&self, now_ms: u64) {
        self.viewing_lock().retain(|_, until| *until > now_ms);
    }

    fn changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.changed.notified()
    }
}

impl std::fmt::Debug for EvaluationHolds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvaluationHolds")
            .field("held", &self.lock().len())
            .field("viewing", &self.viewing_lock().len())
            .finish()
    }
}

impl Drop for EvaluationHold {
    fn drop(&mut self) {
        let mut held = self.holds.lock();
        if let Some(count) = held.get_mut(&self.item_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                held.remove(&self.item_id);
            }
        }
        drop(held);
        self.holds.changed.notify_waiters();
    }
}

// ---------------------------------------------------------------------------
// Planning

/// The schedule's settings, as [`ItemTimer`] plans with them.
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    pub curve: AutonomyCurve,
    pub acting_bias: f64,
    /// The lifetime of the acting point when there is no estimate, and the
    /// cap on an estimate's lifetime when there is one.
    pub acting_lifetime: Duration,
    /// The observed 90th percentile of the Manager's decision time.
    pub decision_p90: Duration,
}

/// An evaluation the timer planned, with the cache deadline it was planned
/// on (judged when planned, and shown to the Manager when it fires).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlannedEvaluation {
    pub evaluation: Evaluation,
    /// The deadline a [`EvaluationReason::CacheDeadline`] evaluation was
    /// planned on; `None` for an elapsed one.
    pub deadline: Option<CacheDeadline>,
}

/// One waiting item's timer (module docs). Times are Unix milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemTimer {
    entered_at_ms: u64,
    mode: AutoAnswerTiming,
    /// When the current hold began.
    held_since_ms: Option<u64>,
    /// How long earlier holds lasted: the elapsed schedule does not count it.
    held_total_ms: u64,
    /// Where on the elapsed schedule the last evaluation of this item fired
    /// (the time since entry, without the time held). Positions, not wall
    /// times: a hold moves the schedule's wall times on, and must not bring
    /// back a point that was already evaluated.
    evaluated_position: Option<Duration>,
    /// The deadlines this item was evaluated at.
    evaluated_deadlines: Vec<u64>,
    planned: Option<PlannedEvaluation>,
    /// An evaluation is running.
    in_flight: bool,
    /// An evaluation delivered a decision: the item is done with, whatever
    /// the inbox reads until the delivery releases its wait.
    delivered: bool,
    /// What the Manager did with the item (FM-AREQ55), served on the item as
    /// its `managerDisposition`.
    disposition: Option<InboxManagerDisposition>,
}

impl ItemTimer {
    /// The timer of an item that entered the inbox at `entered_at_ms`,
    /// evaluated under `mode`. Nothing is planned until [`Self::plan`].
    pub fn new(entered_at_ms: u64, mode: AutoAnswerTiming) -> Self {
        Self {
            entered_at_ms,
            mode,
            held_since_ms: None,
            held_total_ms: 0,
            evaluated_position: None,
            evaluated_deadlines: Vec::new(),
            planned: None,
            in_flight: false,
            delivered: false,
            disposition: None,
        }
    }

    /// The planned evaluation, if any.
    pub fn planned(&self) -> Option<PlannedEvaluation> {
        self.planned
    }

    /// Whether the item is held.
    pub fn is_held(&self) -> bool {
        self.held_since_ms.is_some()
    }

    /// The elapsed schedule's origin: the entry, moved on by the time the
    /// item was held.
    fn elapsed_origin(&self) -> u64 {
        self.entered_at_ms.saturating_add(self.held_total_ms)
    }

    /// How much of the elapsed schedule has run at `now_ms`: the time since
    /// entry, without the time held. The bias an evaluation is shown.
    pub fn elapsed_at(&self, now_ms: u64) -> Duration {
        let held_now = self.held_since_ms.map_or(0, |since| now_ms.saturating_sub(since));
        Duration::from_millis(now_ms.saturating_sub(self.elapsed_origin()).saturating_sub(held_now))
    }

    /// Plan (or re-plan) the item's next evaluation with `deadline` as the
    /// server's estimate reads now (warmth is judged here, never at fire
    /// time). Returns the plan, which [`Self::planned`] also reads.
    pub fn plan(
        &mut self,
        schedule: &Schedule,
        deadline: Option<CacheDeadline>,
    ) -> Option<PlannedEvaluation> {
        self.planned = if self.delivered {
            None
        } else {
            self.next(schedule, deadline)
        };
        self.planned
    }

    fn next(
        &self,
        schedule: &Schedule,
        deadline: Option<CacheDeadline>,
    ) -> Option<PlannedEvaluation> {
        let origin = self.elapsed_origin();
        // An elapsed evaluation at `position` on the elapsed schedule.
        let on_schedule = |position: Duration| PlannedEvaluation {
            evaluation: Evaluation {
                at_ms: origin.saturating_add(millis(position)),
                reason: EvaluationReason::Elapsed,
            },
            deadline: None,
        };
        // Where the curve reaches the acting bias; `None` when it never does,
        // and then nothing is planned on the elapsed schedule at all.
        let reach = schedule.curve.time_to_reach(schedule.acting_bias);
        // The deadline evaluation the item's mode would make, when the
        // deadline applies and was not evaluated already.
        let at_deadline = deadline
            .filter(|deadline| self.mode != AutoAnswerTiming::Elapsed && deadline.applies())
            .filter(|deadline| !self.evaluated_deadlines.contains(&deadline.deadline_ms))
            .map(|deadline| PlannedEvaluation {
                evaluation: evaluation_at(
                    AutoAnswerTiming::CacheDeadline,
                    self.entered_at_ms,
                    Duration::ZERO,
                    Some(&deadline),
                    schedule.decision_p90,
                ),
                deadline: Some(deadline),
            });
        let Some(evaluated) = self.evaluated_position else {
            // The first evaluation on the elapsed schedule is the acting
            // point: the session's cache lifetime minus the fire margin, so
            // the Manager acts while the cache is warm (operator decision,
            // 2026-11-10, values confirmed 2026-11-11). The lifetime is the
            // estimate's, whether or not its deadline applies, capped at
            // `manager.acting-lifetime` (operator decision, 2026-11-11: a
            // longer estimate does not delay the Manager past the point the
            // cap gives), and the cap itself when there is no estimate. It
            // does not wait for the curve: the bias shown there is the
            // curve's.
            let lifetime = deadline.map_or(schedule.acting_lifetime, |deadline| {
                deadline.lifetime.min(schedule.acting_lifetime)
            });
            let elapsed = Some(on_schedule(
                lifetime.saturating_sub(fire_margin(lifetime, schedule.decision_p90)),
            ));
            // The acting point caps the first evaluation in every mode
            // (operator decision, 2026-11-12): under cache-deadline a
            // deadline later than it is not waited for, so the first
            // evaluation is whichever comes first, as under earliest. A later
            // deadline not evaluated yet is planned after it, below.
            return match self.mode {
                AutoAnswerTiming::Elapsed => elapsed,
                AutoAnswerTiming::CacheDeadline | AutoAnswerTiming::Earliest => {
                    earliest(at_deadline, elapsed)
                }
            };
        };
        // After an evaluation that delivered nothing: the next point on the
        // elapsed schedule past the one it fired at, or a deadline not
        // evaluated yet, whichever comes first. On the schedule that is the
        // acting-bias point, and past it the curve's next change; a curve
        // that never reaches the acting bias plans nothing more there. A change
        // before the acting-bias point plans nothing: the bias there is below
        // the one the Manager acts at (the end of the default curve's defer
        // window at 1 h, after a deadline evaluation deferred).
        let elapsed = reach
            .and_then(|reach| {
                if reach > evaluated {
                    Some(reach)
                } else {
                    schedule.curve.next_change_after(evaluated)
                }
            })
            .map(on_schedule);
        earliest(at_deadline, elapsed)
    }

    /// Whether the planned evaluation is due at `now_ms`.
    pub fn due(&self, now_ms: u64) -> bool {
        !self.in_flight
            && !self.is_held()
            && self.planned.is_some_and(|planned| planned.evaluation.at_ms <= now_ms)
    }

    /// The operator opened the item at `now_ms`.
    pub fn hold(&mut self, now_ms: u64) {
        if self.held_since_ms.is_none() {
            self.held_since_ms = Some(now_ms);
        }
    }

    /// The operator left the item at `now_ms`. The caller re-plans.
    pub fn release(&mut self, now_ms: u64) {
        if let Some(since) = self.held_since_ms.take() {
            self.held_total_ms = self.held_total_ms.saturating_add(now_ms.saturating_sub(since));
        }
    }

    /// The planned evaluation started at `now_ms`.
    pub fn start(&mut self) {
        self.in_flight = true;
    }

    /// The evaluation `planned`, fired `fired_at` into the elapsed schedule
    /// ([`Self::elapsed_at`] at its fire time), ended. `delivered`: it
    /// delivered a decision, so nothing is planned again. Otherwise the caller
    /// re-plans.
    pub fn finished(&mut self, fired_at: Duration, planned: PlannedEvaluation, delivered: bool) {
        self.in_flight = false;
        self.evaluated_position = Some(fired_at);
        if let Some(deadline) = planned.deadline {
            self.evaluated_deadlines.push(deadline.deadline_ms);
        }
        if delivered {
            self.delivered = true;
            self.planned = None;
        }
    }

    /// The evaluation `planned` ended in a decision that ends the
    /// scheduler's work on the wait and is recorded on the item as
    /// `disposition` (FM-AREQ55): a delivered answer, a reframe or a
    /// pass-on. Like a delivery, nothing is planned again.
    pub fn disposed(
        &mut self,
        fired_at: Duration,
        planned: PlannedEvaluation,
        disposition: InboxManagerDisposition,
    ) {
        self.finished(fired_at, planned, true);
        self.disposition = Some(disposition);
    }

    /// What the Manager did with the item, once it acted on it.
    pub fn disposition(&self) -> Option<&InboxManagerDisposition> {
        self.disposition.as_ref()
    }
}

/// What an [`ItemTimer`] keeps across a restart (`specs/Manager-Agent.md`
/// § The evaluation scheduler, "Across a restart"): what it already
/// evaluated, how long the item was held and since when it is held now,
/// whether a decision was delivered, and what the Manager did with the item
/// (FM-AREQ55), which the inbox serves on it. What is planned is not kept: it is
/// planned again from this.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TimerRecord {
    pub held_total_ms: u64,
    /// When the hold under way began, if the item is held.
    pub held_since_ms: Option<u64>,
    pub evaluated_position: Option<Duration>,
    pub evaluated_deadlines: Vec<u64>,
    pub delivered: bool,
    /// What the Manager did with the item.
    pub disposition: Option<InboxManagerDisposition>,
}

impl ItemTimer {
    /// The timer's record, to keep across a restart.
    pub fn record(&self) -> TimerRecord {
        TimerRecord {
            held_total_ms: self.held_total_ms,
            held_since_ms: self.held_since_ms,
            evaluated_position: self.evaluated_position,
            evaluated_deadlines: self.evaluated_deadlines.clone(),
            delivered: self.delivered,
            disposition: self.disposition.clone(),
        }
    }

    /// Take up `record`, kept by this item's timer before a restart. A hold
    /// under way then is a hold still: it ends at the next release, so the
    /// time down counts as held. The caller re-plans.
    pub fn resume(&mut self, record: TimerRecord) {
        self.held_total_ms = record.held_total_ms;
        self.held_since_ms = record.held_since_ms;
        self.evaluated_position = record.evaluated_position;
        self.evaluated_deadlines = record.evaluated_deadlines;
        self.delivered = record.delivered;
        self.disposition = record.disposition;
    }
}

impl ItemTimer {
    /// The evaluation `planned` ended without reaching a decision on this
    /// wait ([`EvaluationOutcome::NotEvaluated`]). Its point is not used up:
    /// the same plan stands, not before `retry_at_ms`, so a failure that
    /// repeats does not refire at once. A hold or a re-plan replaces it.
    pub fn interrupted(&mut self, planned: PlannedEvaluation, retry_at_ms: u64) {
        self.in_flight = false;
        if !self.delivered {
            let mut retry = planned;
            retry.evaluation.at_ms = retry.evaluation.at_ms.max(retry_at_ms);
            self.planned = Some(retry);
        }
    }
}

/// The earlier of two plans; a tie goes to the deadline, as in
/// [`evaluation_at`].
fn earliest(
    a: Option<PlannedEvaluation>,
    b: Option<PlannedEvaluation>,
) -> Option<PlannedEvaluation> {
    match (a, b) {
        (Some(a), Some(b)) if b.evaluation.at_ms < a.evaluation.at_ms => Some(b),
        (Some(a), Some(b)) if b.evaluation.at_ms == a.evaluation.at_ms => {
            Some(if b.deadline.is_some() { b } else { a })
        }
        (Some(a), _) => Some(a),
        (None, b) => b,
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// What the timer knows of the session's cache, from the server's estimate:
/// `warm` is the estimate's state now (an `expiring` cache is not warm), the
/// stake is measured against the inbox's boost threshold.
pub fn cache_deadline(warmth: &CacheWarmth, selector: &SelectorConfig) -> Option<CacheDeadline> {
    let deadline = warmth.deadline?;
    let lifetime = Duration::from_secs(warmth.ttl_secs?);
    Some(CacheDeadline {
        deadline_ms: u64::try_from(deadline.timestamp_millis()).ok()?,
        lifetime,
        confidence: match warmth.confidence {
            WarmthConfidence::Exact => DeadlineConfidence::Exact,
            WarmthConfidence::Estimated => DeadlineConfidence::Estimated,
            WarmthConfidence::Learned => DeadlineConfidence::Learned,
        },
        warm: warmth.state == WarmthState::Warm,
        stake_qualifies: ah_inbox::stake_qualifies(warmth.stake, selector),
    })
}

/// What a re-plan on a new estimate looks at: the estimate's moves from
/// `warm` to `expiring` are timed, and judging warmth only at planning means
/// they must not re-plan the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineBasis {
    deadline_ms: u64,
    lifetime: Duration,
    confidence: DeadlineConfidence,
    stake_qualifies: bool,
    /// The cache is warm or expiring, not cold or invalidated.
    alive: bool,
}

impl DeadlineBasis {
    /// The basis of an estimate; `None` without a deadline.
    pub fn of(warmth: &CacheWarmth, selector: &SelectorConfig) -> Option<Self> {
        let deadline = cache_deadline(warmth, selector)?;
        Some(Self {
            deadline_ms: deadline.deadline_ms,
            lifetime: deadline.lifetime,
            confidence: deadline.confidence,
            stake_qualifies: deadline.stake_qualifies,
            alive: matches!(warmth.state, WarmthState::Warm | WarmthState::Expiring),
        })
    }
}

// ---------------------------------------------------------------------------
// Evaluating

/// What the Manager made of an item at its evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvaluationOutcome {
    /// A decision was delivered to the session, with what it records on the
    /// item: `answered` for an answer or a product decision delivered here,
    /// nothing for a `continue` or a decision another server delivered.
    Delivered(Option<InboxManagerDisposition>),
    /// The Manager reframed the item or passed it on (FM-AREQ55): nothing
    /// was delivered, the scheduler's work on the wait ends as after a
    /// delivery, and the disposition is recorded on the item.
    Disposed(InboxManagerDisposition),
    /// The Manager decided and nothing was delivered: the boundary or the
    /// held rule deferred it. The point is used up, and the item is planned
    /// at its next one. Why, for the log.
    Deferred(String),
    /// The evaluation did not reach a decision on this wait: the Manager or
    /// the store failed, the operator opened the item, or the wait changed
    /// under it. The point is not used up: the item is retried
    /// ([`EVALUATION_RETRY`] later, or when it is released). Why, for the log.
    NotEvaluated(String),
}

/// Decides an item and carries the decision out (module docs).
pub(crate) struct ManagerItemEvaluator {
    state: AppState,
    framework: DecisionFramework<Arc<dyn ManagerLlm>>,
    curve: AutonomyCurve,
    /// The items the operator has open: checked again just before a
    /// delivery, since the operator may open an item while the Manager
    /// decides it.
    holds: EvaluationHolds,
    /// Whom it claims items as ([`SchedulerClaimant::wire`]).
    claimant: String,
}

/// When an evaluation runs: the server's time it fired at, how far into the
/// item's elapsed schedule, when the evaluation's wait for the Manager ends
/// (the claim it took expires), and, for another server's item, when the
/// claim taken there lapses on that server unless renewed.
#[derive(Debug, Clone, Copy)]
struct Evaluating {
    now_ms: u64,
    elapsed: Duration,
    claim_expires_at_ms: u64,
    remote_lease_ms: Option<u64>,
}

/// What an evaluation reads of the session it decides about: from this
/// server's store, or from the item's owning server.
struct Subject {
    session: ah_rest_api_contract::Session,
    events: Vec<SessionEvent>,
}

/// The session's consent, read before its item is claimed or its Manager
/// asked ([`ManagerItemEvaluator::consent`]), and what that read of the
/// session the evaluation goes on with.
struct Consent {
    /// The boundary the session's `manager` block grants
    /// ([`session_boundary`]).
    boundary: ConsentBoundary,
    read: SessionRead,
}

/// What reading a session's consent read of it, so that the evaluation does
/// not read it again.
enum SessionRead {
    /// This server's own session: its row and history.
    Local(Subject),
    /// A feedback request that names no session (q6, q7): no session to
    /// read. The Manager answers it for the user named here (its task's
    /// creator, or the deployment owner), whose own budget the turn is charged
    /// to (`specs/Spend-Circuit-Breakers.md` § "The Manager's own budget").
    Task(String),
    /// Another server's session: the owner's session when the consent was
    /// read from it (the item carried no `manager`), else nothing yet.
    Remote(Option<ah_rest_api_contract::Session>),
}

/// The boundary a session's `manager` block grants (`specs/Manager-Agent.md`
/// § The evaluation scheduler, "Which boundary"; B34, operator decision
/// 2026-11-26, relayed by fm-mgr: consent is the session's `--auto-answer`
/// configuration). A block whose set names a category of the Manager's
/// boundary compiles as [`consent_boundary_from_categories`] compiles it.
/// A session with no block, or one whose set names none (`none`, or only
/// `safety-prompts`, which is no boundary flag), consents to nothing: not
/// even `continue`, which the compiled set always allows.
pub(crate) fn session_boundary(
    manager: Option<&ah_rest_api_contract::ManagerRequest>,
) -> ConsentBoundary {
    let categories = manager
        .map(ah_rest_api_contract::ManagerRequest::effective_auto_answer)
        .unwrap_or_default();
    let boundary = consent_boundary_from_categories(&categories);
    let consents = boundary.allow_async_feedback
        || boundary.allow_answer_blocking
        || boundary.allow_answer_permission
        || boundary.allow_product_decision;
    if consents {
        boundary
    } else {
        ConsentBoundary {
            allow_continue: false,
            ..boundary
        }
    }
}

/// Whether `boundary` lets the Manager carry out anything at a wait of
/// `kind` (`gate` being what a held session waits on), by the rule every
/// evaluation obeys ([`deadline_step`]): a session held on its question
/// receives only the answer the gate's flag permits
/// ([`ConsentBoundary::for_gate`]: `questions` for a question,
/// `permissions` for a permission gate); an ended turn may take any action
/// the boundary allows, `continue` among them; the other kinds are never a
/// decision for the Manager. An item no permitted action covers is not
/// evaluated: it is left to the operator.
pub(crate) fn boundary_covers(
    boundary: &ConsentBoundary,
    kind: InboxItemKind,
    gate: QuestionGate,
) -> bool {
    match kind {
        InboxItemKind::EndedTurn => [
            ManagerActionKind::Continue,
            ManagerActionKind::ContinueWhileAskingAsync,
            ManagerActionKind::AnswerBlockingQuestion,
            ManagerActionKind::MakeProductDecision,
        ]
        .into_iter()
        .any(|action| boundary.allows(action)),
        InboxItemKind::BlockedQuestion | InboxItemKind::PermissionGate => {
            boundary.for_gate(Some(gate)).allows(ManagerActionKind::AnswerBlockingQuestion)
        }
        // An async feedback request, one the session sent and kept working
        // past, is covered by `feedback` (q7, approved 2026-12-10).
        InboxItemKind::AsyncFeedback => boundary.allow_async_feedback,
        // An expired login goes to credential rotation, not to an answer.
        InboxItemKind::LoginRequest
        | InboxItemKind::LoginExpired
        | InboxItemKind::ApprovalRequest
        | InboxItemKind::BudgetApprovalRequired
        // A sudo or egress gate, an AREQ's approval and a terminal handed
        // to a person are a person's decisions, as an approval is.
        | InboxItemKind::SecurityApproval
        | InboxItemKind::AreqApproval
        | InboxItemKind::InteractiveCommand
        // A call's verdict is what the user said; only the user confirms it.
        | InboxItemKind::CallVerdict
        // A rough note is the user's own; only the user reviews it.
        | InboxItemKind::UnreviewedNote => false,
    }
}

fn claim_ms(claim: &ah_rest_api_contract::InboxClaim) -> u64 {
    unix_ms(claim.expires_at)
}

/// Where an item is claimed and its decision delivered when that is not this
/// server's own claims ([`ManagerItemEvaluator::remote_site`]).
#[derive(Debug, Clone)]
enum RemoteSite {
    /// A connected server, by its catalog name ([`WaitingItem::server`]):
    /// its claim route and its `manager-decision` route.
    Server(String),
    /// The origin of a direct session this server holds by upload, reached
    /// down its reverse stream (`claimItem`, `releaseClaim`,
    /// `managerDecision`).
    Origin { org_id: String, device_id: String },
}

impl std::fmt::Display for RemoteSite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server(server) => f.write_str(server),
            Self::Origin { device_id, .. } => write!(f, "the session's origin {device_id}"),
        }
    }
}

/// A relayed claim's answer as the claim route's: `200` with the claim, `409`
/// with the claim another holds; any other answer (the item is not waiting
/// there, the session is not sent here) is an error.
fn origin_claim_outcome(
    answer: ah_rest_api_contract::DaemonDiffAnswer,
) -> anyhow::Result<InboxClaimOutcome> {
    let claim = || {
        serde_json::from_value::<ah_rest_api_contract::InboxClaim>(answer.body.clone())
            .map_err(|error| anyhow::anyhow!("the origin's claim could not be read: {error}"))
    };
    match answer.status {
        200 => Ok(InboxClaimOutcome::Claimed(claim()?)),
        409 => Ok(InboxClaimOutcome::Held(claim()?)),
        status => Err(anyhow::anyhow!(
            "the origin answered the claim {status}: {}",
            answer.body
        )),
    }
}

/// A relayed decision's answer as the `manager-decision` route's: `200` is
/// the owner's verdict, `409` its refusal; any other answer is an error.
fn origin_decision_answer(
    answer: ah_rest_api_contract::DaemonDiffAnswer,
) -> Result<ManagerDecisionAnswer, String> {
    let unreadable =
        |error: serde_json::Error| format!("the origin's answer could not be read: {error}");
    match answer.status {
        200 => serde_json::from_value(answer.body)
            .map(ManagerDecisionAnswer::Answered)
            .map_err(unreadable),
        409 => serde_json::from_value(answer.body)
            .map(ManagerDecisionAnswer::Refused)
            .map_err(unreadable),
        status => Err(format!("the origin answered {status}: {}", answer.body)),
    }
}

/// What an evaluation made, and how long the Manager's decision took when it
/// was asked for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Evaluated {
    pub outcome: EvaluationOutcome,
    /// The decision's duration; `None` when the evaluation ended before the
    /// Manager was asked (the session was gone, the park named no request),
    /// which is not a decision time and must not shape the fire margin.
    pub decision_time: Option<Duration>,
}

impl ManagerItemEvaluator {
    /// An evaluator over the server's state and the setup's LLM.
    pub(crate) fn new(state: AppState, setup: &ManagerEvaluationSetup) -> Self {
        Self {
            state,
            framework: DecisionFramework::new(
                PromptAssembler::new(AhLib::embedded()),
                setup.llm.clone(),
            ),
            curve: setup.curve,
            holds: setup.holds.clone(),
            claimant: setup.claimant.wire(),
        }
    }

    /// The fleet connection an item of `server` is read and claimed over.
    fn upstream(
        &self,
        server: &str,
    ) -> anyhow::Result<Arc<dyn crate::fleet_upstream::FleetUpstream>> {
        self.state.config.fleet_upstream.get().ok_or_else(|| {
            anyhow::anyhow!("this server has no fleet connection to reach '{server}' over")
        })
    }

    /// Where `item`'s claim is taken and its decision delivered when that is
    /// not this server's own claims: its owning server for another server's
    /// item, or, for this server's direct session (held by upload), the
    /// session's origin, down its reverse stream (`specs/Manager-Agent.md`
    /// § The evaluation scheduler, "Sessions on other servers": "The claim
    /// of a direct session's item is taken at the session's origin"). So
    /// the origin's own scheduler and this one never both decide the item.
    /// `None` for an item claimed and delivered here.
    async fn remote_site(&self, item: &WaitingItem) -> anyhow::Result<Option<RemoteSite>> {
        if let Some(server) = item.server.as_deref() {
            return Ok(Some(RemoteSite::Server(server.to_string())));
        }
        let (org_id, _) = crate::inbox::default_inbox_scope(&self.state);
        let direct = crate::handlers::direct_sessions::direct_session_in_org(
            &self.state,
            &org_id,
            item.session(),
        )
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        Ok(direct.map(|direct| RemoteSite::Origin {
            org_id,
            device_id: direct.origin_device_id,
        }))
    }

    /// Claim `item` at `site`, within [`crate::inbox::FLEET_INBOX_TIMEOUT`].
    async fn claim_on(
        &self,
        site: &RemoteSite,
        item: &WaitingItem,
    ) -> anyhow::Result<InboxClaimOutcome> {
        match site {
            RemoteSite::Server(server) => {
                let upstream = self.upstream(server)?;
                match tokio::time::timeout(
                    crate::inbox::FLEET_INBOX_TIMEOUT,
                    upstream.claim_item(server, &item.id, &self.claimant),
                )
                .await
                {
                    Ok(Ok(outcome)) => Ok(outcome),
                    Ok(Err(error)) => Err(anyhow::anyhow!(
                        crate::error::ServerError::from(error).to_string()
                    )),
                    Err(_) => Err(anyhow::anyhow!(
                        "'{server}' did not answer the claim in time"
                    )),
                }
            }
            RemoteSite::Origin { org_id, device_id } => {
                match tokio::time::timeout(
                    crate::inbox::FLEET_INBOX_TIMEOUT,
                    self.state.daemon_channels.request_claim_item(
                        org_id,
                        device_id,
                        item.session(),
                        &item.id,
                        &self.claimant,
                    ),
                )
                .await
                {
                    Ok(Ok(answer)) => origin_claim_outcome(answer),
                    Ok(Err(error)) => Err(anyhow::anyhow!("{site}: {error}")),
                    Err(_) => Err(anyhow::anyhow!("{site} did not answer the claim in time")),
                }
            }
        }
    }

    /// Release this scheduler's own claim on `item` at `site`; another
    /// claimant's claim there is left alone (the owner ends the item's other
    /// claims). Best effort: a claim that is not released lapses there.
    async fn release_on(&self, site: &RemoteSite, session_id: &str, item_id: &str) {
        let released = match site {
            RemoteSite::Server(server) => {
                let Ok(upstream) = self.upstream(server) else {
                    return;
                };
                matches!(
                    tokio::time::timeout(
                        crate::inbox::FLEET_INBOX_TIMEOUT,
                        upstream.release_item_claim(server, item_id, &self.claimant),
                    )
                    .await,
                    Ok(Ok(()))
                )
            }
            RemoteSite::Origin { org_id, device_id } => matches!(
                tokio::time::timeout(
                    crate::inbox::FLEET_INBOX_TIMEOUT,
                    self.state.daemon_channels.request_release_claim(
                        org_id,
                        device_id,
                        session_id,
                        item_id,
                        &self.claimant,
                    ),
                )
                .await,
                Ok(Ok(answer)) if answer.status == 204
            ),
        };
        if !released {
            tracing::warn!(item = %item_id, %site, "evaluation scheduler: could not release its claim where the item is claimed; it lapses there");
        }
    }

    /// Keep the claim on `item` that `site` holds for this scheduler,
    /// taken at `taken_ms` and lapsing at `expires_ms` unless renewed: renew
    /// it halfway between each taking and its lapse, for as long as the
    /// evaluation runs, on this server's clock. Returns only when the claim
    /// is lost (another claimant holds the item there, or it could not be
    /// renewed before it lapsed), with why.
    async fn keep_claim_on(
        &self,
        site: &RemoteSite,
        item: &WaitingItem,
        mut taken_ms: u64,
        mut expires_ms: u64,
    ) -> String {
        let clock = self.state.cache_warmth.clock();
        loop {
            let wait = (expires_ms.saturating_sub(taken_ms) / 2).max(MIN_RENEWAL_WAIT_MS);
            clock.sleep_until(at_ms(taken_ms.saturating_add(wait))).await;
            let asked_at = unix_ms(clock.now());
            match self.claim_on(site, item).await {
                Ok(InboxClaimOutcome::Claimed(claim)) => {
                    taken_ms = asked_at;
                    expires_ms = claim_ms(&claim);
                }
                Ok(InboxClaimOutcome::Held(held)) => {
                    return format!("the claim on {site} was taken by {}", held.claimant);
                }
                Err(error) => {
                    // Asked again halfway to the lapse, a second later at
                    // the soonest.
                    taken_ms = asked_at;
                    if unix_ms(clock.now()) >= expires_ms {
                        return format!(
                            "the claim on {site} could not be renewed before it lapsed: {error}"
                        );
                    }
                    tracing::warn!(item = %item.id, %site, %error, "evaluation scheduler: could not renew its claim where the item is claimed; retrying");
                }
            }
        }
    }

    /// The consent of the session `item` is about: its `manager` block,
    /// from this server's row for its own item, and for another server's
    /// as its owner stores it, on the item when the owner's inbox served it,
    /// else on the session the owner answers now, once per evaluation
    /// (`specs/Manager-Agent.md` § The evaluation scheduler, "Sessions on
    /// other servers", "Consent"). Read before the item is claimed and
    /// before the Manager is asked. `Err` (why, for the log) when the
    /// session is gone or cannot be read: the evaluation did not decide.
    async fn consent(&self, item: &WaitingItem) -> Result<Consent, String> {
        // A feedback request that names no session: its task creator's
        // default auto-answer set is its consent (q7), and covers it only
        // when the set holds `feedback` or `all`.
        if item.session_id.is_none() {
            let Some(task_id) = item.task_id.as_deref() else {
                return Err("the item names no session and no task".into());
            };
            let tenant = ah_local_db::TenantContext::default();
            return match crate::manager_consent::task_default_set(&self.state, &tenant, task_id)
                .await
            {
                Ok(Some((user, allows))) => Ok(Consent {
                    boundary: ConsentBoundary {
                        allow_continue: false,
                        allow_async_feedback: allows,
                        allow_answer_blocking: false,
                        allow_answer_permission: false,
                        allow_product_decision: false,
                    },
                    read: SessionRead::Task(user),
                }),
                Ok(None) => Err("the task is gone".into()),
                Err(error) => Err(format!("failed: {error}")),
            };
        }
        let Some(server) = item.server.as_deref() else {
            return match self.state.session_store.get_session(item.session()).await {
                Ok(Some(stored)) => Ok(Consent {
                    boundary: session_boundary(stored.manager_request.as_ref()),
                    read: SessionRead::Local(Subject {
                        session: stored.session,
                        events: stored.events,
                    }),
                }),
                Ok(None) => Err("the session is gone".into()),
                Err(error) => Err(format!("failed: {error}")),
            };
        };
        if let Some(manager) = item.manager.as_ref() {
            return Ok(Consent {
                boundary: session_boundary(Some(manager)),
                read: SessionRead::Remote(None),
            });
        }
        let session = self
            .upstream(server)
            .map_err(|error| format!("the owning server could not be read: {error}"))?
            .session(server, item.session())
            .await
            .map_err(|error| {
                format!(
                    "the owning server could not be read: {}",
                    crate::error::ServerError::from(error)
                )
            })?;
        Ok(Consent {
            boundary: session_boundary(session.manager.as_ref()),
            read: SessionRead::Remote(Some(session)),
        })
    }

    /// The session `item` is about, with its history: from this server's
    /// store for its own item (as [`Self::consent`] read it), from the
    /// owning server for another server's (`specs/Manager-Agent.md` § The
    /// evaluation scheduler, "What the owner supplies").
    async fn subject(&self, item: &WaitingItem, read: SessionRead) -> anyhow::Result<Subject> {
        let session = match read {
            SessionRead::Local(subject) => return Ok(subject),
            SessionRead::Remote(session) => session,
            SessionRead::Task(_) => {
                anyhow::bail!("an item of no session has no session to read")
            }
        };
        let server = item.server.as_deref().unwrap_or_default();
        let upstream = self.upstream(server)?;
        let read = |error: crate::fleet_upstream::FleetUpstreamError| {
            anyhow::anyhow!(crate::error::ServerError::from(error).to_string())
        };
        let history = upstream.session_history(server, item.session());
        let (mut session, events) = match session {
            Some(session) => (session, history.await),
            None => {
                let (session, events) =
                    tokio::join!(upstream.session(server, item.session()), history);
                (session.map_err(read)?, events)
            }
        };
        // The Manager's turn runs, and spends, here: it is admitted against
        // this server's caps, in its default organization, not against the
        // owner's organization, which this server's database does not hold.
        session.org_id = None;
        Ok(Subject {
            session,
            events: events.map_err(read)?,
        })
    }

    /// The operator's recent answers to `item`'s session, from this server's
    /// feedback store. `None` for another server's session, whose answers
    /// that server's store holds, and when the store could not be read: the
    /// answers inform a draft, so a failed read leaves them out rather than
    /// failing the evaluation.
    async fn operator_answers(
        &self,
        item: &WaitingItem,
        session: &ah_rest_api_contract::Session,
    ) -> Option<Vec<OperatorAnswer>> {
        if item.server.is_some() {
            return None;
        }
        let read = async {
            let tenant = crate::spend_dispatch::session_tenant(session)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            Ok::<_, anyhow::Error>(
                read_operator_answers(
                    &self.state.db,
                    &tenant,
                    item.session(),
                    DEFAULT_OPERATOR_ANSWERS,
                )
                .await?,
            )
        };
        match read.await {
            Ok(answers) => Some(answers),
            Err(error) => {
                tracing::warn!(
                    session = %item.session(),
                    %error,
                    "the operator's answers to the session could not be read"
                );
                None
            }
        }
    }

    /// Evaluate `item` at `now_ms`, `elapsed` into its elapsed schedule,
    /// as `planned`, until `cancel` is cancelled: the user answered the
    /// item's session or stopped the Manager on it, or the item left the
    /// inbox (`specs/Manager-Agent.md` § The evaluation scheduler, "The
    /// user's send wins"). A cancelled evaluation drops the Manager's turn
    /// (an LLM request ends, a spawned Manager session is ended), delivers
    /// nothing, and releases its claim.
    pub(crate) async fn evaluate(
        &self,
        item: &WaitingItem,
        planned: PlannedEvaluation,
        now_ms: u64,
        elapsed: Duration,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Evaluated {
        let mut decision_time = None;
        // No double decisions: the item is claimed before it is decided, and
        // an item another Manager holds is passed over, to be retried like
        // any evaluation that did not decide (`specs/Manager-Agent.md` § The
        // evaluation scheduler). The claim is released when the evaluation
        // ends, delivered, deferred or not.
        // Another server's item is claimed on that server, where a claim
        // stops its own scheduler and every other one; a claim held here
        // would stop no one ("Sessions on other servers").
        let claims = &self.state.config.inbox_claims;
        // The user's send and stop are heard here as well as in the run
        // loop, which may be busy reading the merged inbox when they come
        // (a fleet server's read can take seconds): the evaluation ends at
        // once, not after that read (review of FM25 S7). Subscribed before
        // the claim, so a send that ends the claim is not missed.
        let mut cancellations = claims.cancellations();
        let not_evaluated = |why: String| Evaluated {
            outcome: EvaluationOutcome::NotEvaluated(why),
            decision_time: None,
        };
        // Consent comes first (B34, operator decision 2026-11-26, relayed by
        // fm-mgr): an item whose session's `--auto-answer` set permits the
        // Manager nothing at a wait of its kind is not evaluated. It is not
        // claimed, the Manager is not asked, and it is left to the operator.
        // Its point is used up like a deferral's, so the timer plans the
        // item's next point instead of retrying it a minute later.
        let consent = match self.consent(item).await {
            Ok(consent) => consent,
            Err(why) => return not_evaluated(why),
        };
        if !boundary_covers(&consent.boundary, item.kind, question_gate(item)) {
            return Evaluated {
                outcome: EvaluationOutcome::Deferred(
                    "not_consented: the session's --auto-answer set does not cover the item".into(),
                ),
                decision_time: None,
            };
        }
        // An item this server already delivered a decision for, from another
        // server's scheduler or its own, is still listed until the session's
        // recorder reports it resumed; it is not decided again
        // (`specs/REST-Service/API.md` § Deliver a Manager decision, "An item
        // already answered").
        let site = match self.remote_site(item).await {
            Ok(site) => site,
            Err(error) => {
                return not_evaluated(format!("could not tell where the item is claimed: {error}"));
            }
        };
        if site.is_none() && claims.decisions().answered(&item.id, item.request_id.as_deref()) {
            return not_evaluated("a decision was delivered to the item already".into());
        }
        // An item the operator holds (the user answered it, or stopped the
        // Manager on it) is theirs: its point is used up, as a deferral's,
        // and the item is not retried a minute later.
        let operators = |held: &str| Evaluated {
            outcome: EvaluationOutcome::Deferred(format!("the operator holds the item{held}")),
            decision_time: None,
        };
        let evaluating = match &site {
            None => match claims.claim(&item.id, &self.claimant, now_ms) {
                Ok(claim) => {
                    // The inbox stream's readers see the Manager composing.
                    self.state.inbox.change_signal().notify_waiters();
                    Evaluating {
                        now_ms,
                        elapsed,
                        claim_expires_at_ms: claim.expires_at_ms,
                        remote_lease_ms: None,
                    }
                }
                Err(held) if held.claimant == crate::inbox_claims::OPERATOR_CLAIMANT => {
                    return operators("");
                }
                Err(held) => return not_evaluated(format!("claimed by {}", held.claimant)),
            },
            Some(site) => match self.claim_on(site, item).await {
                // The owner's claim is a lease, renewed while the Manager
                // decides; the wait for the Manager is this server's own
                // claim lifetime, as for its own items.
                Ok(InboxClaimOutcome::Claimed(claim)) => Evaluating {
                    now_ms,
                    elapsed,
                    claim_expires_at_ms: now_ms.saturating_add(millis(claims.lifetime())),
                    remote_lease_ms: Some(claim_ms(&claim)),
                },
                Ok(InboxClaimOutcome::Held(held))
                    if held.claimant == crate::inbox_claims::OPERATOR_CLAIMANT =>
                {
                    return operators(&format!(" on {site}"));
                }
                Ok(InboxClaimOutcome::Held(held)) => {
                    return not_evaluated(format!("claimed by {} on {site}", held.claimant));
                }
                Err(error) => {
                    return not_evaluated(format!(
                        "the claim could not be taken on {site}: {error}"
                    ));
                }
            },
        };
        let session_cancelled = async {
            loop {
                match cancellations.recv().await {
                    Ok(session_id) if item.session_id.as_deref() == Some(session_id.as_str()) => {
                        return;
                    }
                    // Another session's; or fallen behind, which the run loop
                    // makes good by checking the operator's holds.
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        std::future::pending::<()>().await;
                    }
                }
            }
        };
        let cancelled = || {
            Ok(EvaluationOutcome::NotEvaluated(
                "cancelled: the user answered or stopped the Manager, or the item left the inbox"
                    .into(),
            ))
        };
        let evaluated = tokio::select! {
            biased;
            () = cancel.cancelled() => cancelled(),
            () = session_cancelled => cancelled(),
            evaluated = self.try_evaluate(
                item,
                planned,
                evaluating,
                site.as_ref(),
                consent,
                &mut decision_time,
            ) => evaluated,
        };
        let outcome = match evaluated {
            Ok(outcome) => outcome,
            Err(error) => EvaluationOutcome::NotEvaluated(format!("failed: {error}")),
        };
        match &site {
            None => {
                if claims.release(&item.id, &self.claimant) {
                    self.state.inbox.change_signal().notify_waiters();
                }
            }
            Some(site) => self.release_on(site, item.session(), &item.id).await,
        }
        Evaluated {
            outcome,
            decision_time,
        }
    }

    async fn try_evaluate(
        &self,
        item: &WaitingItem,
        planned: PlannedEvaluation,
        evaluating: Evaluating,
        site: Option<&RemoteSite>,
        consent: Consent,
        decision_time: &mut Option<Duration>,
    ) -> anyhow::Result<EvaluationOutcome> {
        let Evaluating {
            now_ms,
            elapsed,
            claim_expires_at_ms,
            remote_lease_ms,
        } = evaluating;
        // A feedback request that names no session has no session to read:
        // its Manager is shown the request alone, and its turn is charged to
        // its user's own budget.
        let (subject, own_budget_of) = match consent.read {
            SessionRead::Task(user) => (None, Some(user)),
            read => match self.subject(item, read).await {
                Ok(subject) => (Some(subject), None),
                Err(error) if item.server.is_some() => {
                    return Ok(EvaluationOutcome::NotEvaluated(format!(
                        "the owning server could not be read: {error}"
                    )));
                }
                Err(error) => return Err(error),
            },
        };
        // For another server's item the consent is the session's `manager`
        // block as its owner stores it ([`Self::consent`]).
        let consent = match item.kind {
            InboxItemKind::AsyncFeedback => feedback_answer_boundary(&consent.boundary),
            _ => consent.boundary,
        };
        let recent = subject
            .as_ref()
            .map(|subject| recent_messages(&subject.events))
            .unwrap_or_default();
        // A session held on its question is waiting on a blocking RPC: any
        // message delivered to it is taken as the reply.
        let held = matches!(
            item.kind,
            InboxItemKind::BlockedQuestion | InboxItemKind::PermissionGate
        );
        let decision_point = match item.kind {
            InboxItemKind::EndedTurn => {
                DecisionPoint::turn_end(recent.last().cloned().unwrap_or_default(), recent)
            }
            InboxItemKind::BlockedQuestion | InboxItemKind::PermissionGate => {
                let Some(request_id) = item.request_id.clone() else {
                    return Ok(EvaluationOutcome::Deferred(
                        "the park names no request to answer".into(),
                    ));
                };
                DecisionPoint::parked_on(
                    question_gate(item),
                    request_id,
                    item.question.clone().unwrap_or_default(),
                    recent,
                )
            }
            // An async feedback request is a question the Manager answers
            // as it answers one the session is held on (FM-AREQ55's
            // auto-answer row), though the session is not held: its answer
            // goes to the request, not into the session as a reply.
            InboxItemKind::AsyncFeedback => {
                // Another server's request is answered by that server's own
                // scheduler, where the request is held; only a held wait's
                // decision crosses the substrate.
                if item.server.is_some() {
                    return Ok(EvaluationOutcome::Deferred(
                        "another server's feedback request is answered there".into(),
                    ));
                }
                let Some(request_id) = item.request_id.clone() else {
                    return Ok(EvaluationOutcome::Deferred(
                        "the item names no request to answer".into(),
                    ));
                };
                DecisionPoint::parked_on(
                    QuestionGate::Question,
                    request_id,
                    item.question.clone().unwrap_or_default(),
                    recent,
                )
            }
            // An approval is a person's decision (APR-AREQ2): no agent, the
            // Manager included, approves a request an agent raised.
            // A budget approval needs a person's `spend.approve` authority
            // (`specs/Spend-Circuit-Breakers.md` § "Authority Check").
            InboxItemKind::LoginRequest
            | InboxItemKind::LoginExpired
            | InboxItemKind::ApprovalRequest
            | InboxItemKind::BudgetApprovalRequired
            // A sudo or egress gate, an AREQ's approval and a terminal handed
            // to a person are a person's decisions, as an approval is.
            | InboxItemKind::SecurityApproval
            | InboxItemKind::AreqApproval
            | InboxItemKind::InteractiveCommand
            | InboxItemKind::CallVerdict
            | InboxItemKind::UnreviewedNote => {
                return Ok(EvaluationOutcome::Deferred(
                    "not a decision for the Manager".into(),
                ));
            }
        };
        // The server does not know where a session's specs are, so the
        // Manager is given no spec root (`specs/Manager-Agent.md` § The
        // evaluation scheduler, "What the Manager is shown").
        let mut context = DecisionContext::with_curve(String::new(), self.curve);
        context.spec_root = None;
        // The Draft answer's two read inputs (`specs/Manager-Agent-Invocations.md`
        // § Draft answer), from the session's record and the feedback store.
        if let Some(subject) = &subject {
            context.session_status = Some(session_status_of(&subject.session));
            context.operator_answers = self.operator_answers(item, &subject.session).await;
        }
        // The Manager turn is a dispatch into the session's campaign, admitted
        // against every spend cap of its hierarchy before the Manager is asked
        // (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 1). A refused
        // turn defers the item: nothing is asked or delivered, and a top-up
        // lets a later evaluation run. An admitted turn's context carries the
        // campaign's soft spend warning (item 2).
        let admitted = match (subject, own_budget_of) {
            (Some(subject), _) => {
                let admitter = crate::spend_dispatch::ManagerTurnAdmitter::new(
                    self.state.clone(),
                    subject.session,
                );
                ah_manager_agent::spend::DispatchAdmitter::admit(&admitter, "manager.evaluate")
                    .await
            }
            // An item of no session: the Manager's own budget of its user
            // (`specs/Spend-Circuit-Breakers.md` § "The Manager's own budget").
            (None, Some(user)) => {
                let admitter = crate::spend_dispatch::ManagerOwnTurnAdmitter::new(
                    self.state.clone(),
                    ah_local_db::TenantContext::default(),
                    user,
                );
                ah_manager_agent::spend::DispatchAdmitter::admit(&admitter, "manager.evaluate")
                    .await
            }
            (None, None) => {
                return Ok(EvaluationOutcome::NotEvaluated(
                    "the item has neither a session nor a user to charge".into(),
                ));
            }
        };
        match admitted {
            Ok(warning) => context.spend_warning = warning,
            Err(ah_manager_agent::ToolError::BudgetExhausted { detail }) => {
                return Ok(EvaluationOutcome::Deferred(format!(
                    "budget_exhausted: {detail}"
                )));
            }
            Err(error) => {
                return Ok(EvaluationOutcome::NotEvaluated(format!(
                    "the spend caps could not be read: {error}"
                )));
            }
        }
        let entered_ms = u64::try_from(item.entered_at.timestamp_millis()).unwrap_or_default();
        // The bias is the curve's at the elapsed schedule's time, which a
        // hold does not advance.
        let shown_now = entered_ms.saturating_add(millis(elapsed));
        // Only a question is an outstanding request: an ended turn's park
        // carries the stop hook's id, which is not a request to answer.
        if let Some(request_id) = item.request_id.as_ref().filter(|_| held) {
            context.outstanding_requests.push(OutstandingRequest::opened(
                request_id.clone(),
                item.question.clone().unwrap_or_default(),
                entered_ms,
                shown_now,
                &self.curve,
            ));
        }
        context.recompute_bias(shown_now);
        context.cache_deadline = planned.deadline.map(|deadline| DeadlineEvaluation {
            remaining: Duration::from_millis(deadline.deadline_ms.saturating_sub(now_ms)),
            lifetime: deadline.lifetime,
            confidence: deadline.confidence,
        });
        let deciding = Instant::now();
        // The scheduler waits for the Manager's reply for exactly the claim
        // lifetime (`manager.claim-lifetime`; operator decision,
        // 2026-11-12): until the claim it took expires, on the same server
        // clock the claim is measured on, so the two cannot disagree. At
        // expiry the evaluation is cancelled and retried as one that did not
        // decide. Dropping the Manager's future ends it: an LLM request ends,
        // and a spawned Manager session is ended
        // (`crate::manager_session::SessionSpawnManagerLlm`).
        let clock = self.state.cache_warmth.clock();
        let claim_expiry = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
            i64::try_from(claim_expires_at_ms).unwrap_or(i64::MAX),
        )
        .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC);
        // A claim on the owning server is kept while the Manager decides.
        let kept = async {
            match (site, remote_lease_ms) {
                (Some(site), Some(lease)) => self.keep_claim_on(site, item, now_ms, lease).await,
                _ => std::future::pending().await,
            }
        };
        let decided = tokio::select! {
            biased;
            decided = self.framework.decide(&decision_point, &context, &consent) => decided,
            () = clock.sleep_until(claim_expiry) => {
                return Ok(EvaluationOutcome::NotEvaluated(
                    "the Manager did not reply within the claim lifetime".into(),
                ));
            }
            lost = kept => return Ok(EvaluationOutcome::NotEvaluated(lost)),
        };
        *decision_time = Some(deciding.elapsed());
        // A Manager that asked the operator instead of deciding defers: its
        // questions wait in the inbox, and the item keeps its schedule
        // rather than being retried a minute later.
        if let Err(DecisionError::Llm(ManagerLlmError::Deferred(why))) = &decided {
            return Ok(EvaluationOutcome::Deferred(why.clone()));
        }
        let mut outcome = decided?;
        // `deadline_step`'s rule holds at every evaluation, elapsed or at a
        // deadline: only what the boundary allowed is carried out, and a
        // session held on its question receives nothing but an answer, since
        // whatever reaches it is taken as its reply
        // (`specs/Agent-Question-Automation.md` § Delivering to a held
        // question). For a session not held it is the boundary's verdict.
        match deadline_step(&outcome.consent, held) {
            DeadlineStep::Deliver(action) => outcome.consent = ConsentDecision::Act(*action),
            DeadlineStep::Nothing if held && outcome.may_act() => {
                return Ok(EvaluationOutcome::Deferred(
                    "a session held on its question receives only an answer".into(),
                ));
            }
            DeadlineStep::Nothing => {
                return Ok(EvaluationOutcome::Deferred(
                    "the boundary deferred it".into(),
                ));
            }
        }
        let decided_at = u64::try_from(self.state.cache_warmth.clock().now().timestamp_millis())
            .unwrap_or_default();
        // The operator may have opened the item while the Manager decided:
        // an open item is not acted on (the hold), whatever was decided.
        // Opened in-process, or on a surface whose viewing heartbeat for the
        // item's session is live now.
        let viewed =
            self.holds.viewed_until(item.session()).is_some_and(|until| until > decided_at);
        if self.holds.is_held(&item.id) || viewed {
            return Ok(EvaluationOutcome::NotEvaluated(
                "the operator opened the item".into(),
            ));
        }
        // The claim may have lapsed while the Manager decided (it lasts
        // `manager.claim-lifetime`, measured on the server's clock) and
        // another Manager taken the item: then it is theirs
        // to decide, and delivering too would decide the wait twice.
        // On the owning server the claim is asked for again: renewed if it
        // is still this scheduler's, refused if another took it.
        let claim_held = match site {
            None => self
                .state
                .config
                .inbox_claims
                .holder(&item.id, decided_at)
                .is_some_and(|claim| claim.claimant == self.claimant),
            Some(site) => {
                matches!(
                    self.claim_on(site, item).await,
                    Ok(InboxClaimOutcome::Claimed(_))
                )
            }
        };
        if !claim_held {
            return Ok(EvaluationOutcome::NotEvaluated(
                "the claim lapsed while the Manager decided".into(),
            ));
        }
        // The operator may have answered while the Manager decided: their
        // answer ends the timeline, so deliver only to the same wait.
        if !self.still_waiting(item).await {
            return Ok(EvaluationOutcome::NotEvaluated(
                "the session no longer waits on this item".into(),
            ));
        }
        // Another server's session is delivered by that server, its owner:
        // only the decision crosses (`POST
        // /api/v1/sessions/{id}/manager-decision` there), never a delivery
        // here, where the session is not held ("Sessions on other servers",
        // "Only the decision crosses the substrate").
        // A direct session held here by upload is delivered by its origin,
        // down its reverse stream, where its claim was taken.
        let ConsentDecision::Act(action) = &outcome.consent else {
            return Ok(EvaluationOutcome::Deferred(
                "the boundary deferred it".into(),
            ));
        };
        let at = at_ms(decided_at);
        if let Some(site) = site {
            return Ok(self.deliver_on(site, item, action).await);
        }
        // A reframe or a pass-on sends nothing into the session; it is
        // recorded on the item, and the scheduler's work on the wait ends
        // (FM-AREQ55).
        if matches!(
            action.kind(),
            ManagerActionKind::Reframe | ManagerActionKind::PassOn
        ) {
            return Ok(
                match self.disposition_without_delivery(item, action, at).await {
                    Some(disposition) => EvaluationOutcome::Disposed(disposition),
                    None => EvaluationOutcome::Deferred("nothing to record".into()),
                },
            );
        }
        // An async feedback request is answered through the request, as an
        // operator answers it, recorded as the Manager's: the session is not
        // held, so nothing is delivered into it as a reply, and no resume is
        // recorded for a session that never paused.
        if item.kind == InboxItemKind::AsyncFeedback {
            return Ok(self.answer_feedback(item, action, at).await);
        }
        // Only a session's item is delivered into a session: an item of no
        // session is an async feedback request, answered above.
        let Some(status) = item.status.clone() else {
            return Ok(EvaluationOutcome::NotEvaluated(
                "the item has no session to deliver into".into(),
            ));
        };
        // Recorded beside the decisions other servers' schedulers deliver
        // here, so that none of them answers the item again while it is
        // still listed, and so that none is delivering to it now.
        let operation_id = format!("local-{}", uuid::Uuid::new_v4().simple());
        let decision = crate::inbox_claims::DecisionFor {
            session_id: item.session(),
            operation_id: &operation_id,
            item_id: &item.id,
            request_id: item.request_id.as_deref(),
            claimant: &self.claimant,
        };
        let ledger = self.state.config.inbox_claims.decisions();
        if ledger.begin(&decision) != crate::inbox_claims::DecisionBegun::Fresh {
            return Ok(EvaluationOutcome::NotEvaluated(
                "a decision was delivered to the item already".into(),
            ));
        }
        let delivered = deliver_manager_decision(
            self.state.session_store.clone(),
            self.state.task_controller.clone(),
            self.state.db.pool().clone(),
            ah_local_db::TenantContext::default(),
            item.session(),
            status,
            &decision_point,
            &outcome,
        )
        .await;
        if let Err(error) = delivered {
            ledger.abandon(&decision);
            return Err(anyhow::anyhow!("delivery: {error}"));
        }
        ledger.delivered(
            &decision,
            ah_rest_api_contract::ManagerDecisionDeliveryResponse {
                session_id: item.session().to_string(),
                item_id: item.id.clone(),
                operation_id: operation_id.clone(),
                outcome: ManagerDecisionOutcome::Delivered,
                reason: None,
            },
        );
        Ok(EvaluationOutcome::Delivered(disposition_for(
            action,
            at,
            &self.claimant,
            None,
        )))
    }

    /// Answer `item`'s async feedback request with the Manager's `action`,
    /// through the path an operator's answer takes (validated, recorded and
    /// delivered to the session), recorded as the Manager's (q7). An answer
    /// the request's type cannot carry faithfully, or one the request
    /// refuses, leaves the item to the operator.
    async fn answer_feedback(
        &self,
        item: &WaitingItem,
        action: &ah_manager_agent::decision::ManagerAction,
        at: chrono::DateTime<chrono::Utc>,
    ) -> EvaluationOutcome {
        if action.kind() != ManagerActionKind::AnswerBlockingQuestion {
            return EvaluationOutcome::Deferred(
                "an async feedback request takes only an answer".into(),
            );
        }
        let Some(id) = item.request_id.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
            return EvaluationOutcome::Deferred("the item names no feedback request".into());
        };
        let tenant = ah_local_db::TenantContext::default();
        let record =
            match ah_local_db::FeedbackRequestStore::for_database(self.state.db.as_ref(), &tenant)
                .get(ah_local_db::FeedbackRequestId(id))
                .await
            {
                Ok(Some(record)) => record,
                Ok(None) => return EvaluationOutcome::NotEvaluated("the request is gone".into()),
                Err(error) => {
                    return EvaluationOutcome::NotEvaluated(format!(
                        "the request could not be read: {error}"
                    ));
                }
            };
        let Some(response) = crate::handlers::feedback::manager_response_for(
            &record,
            action.answer.as_deref().unwrap_or_default(),
        ) else {
            return EvaluationOutcome::Deferred(
                "the Manager's answer does not fit the request's type".into(),
            );
        };
        match crate::handlers::feedback::answer_as_manager(
            &self.state,
            &record.task_id,
            id,
            response,
        )
        .await
        {
            Ok(_) => {
                EvaluationOutcome::Delivered(disposition_for(action, at, &self.claimant, None))
            }
            // A request answered meanwhile, or one whose answer it refuses,
            // stays with the operator.
            Err(error) => EvaluationOutcome::NotEvaluated(format!(
                "the request refused the Manager's answer: {error}"
            )),
        }
    }

    /// What a reframe or a pass-on of `item`, decided at `at`, records on
    /// it. A reframe names the request the server finds reframing the item
    /// (the newest whose `reframes` names it) rather than the one the
    /// Manager's reply names, and that request's session as the Manager
    /// that decided: the server raised the request as the Manager session
    /// its credential names. Otherwise the deciding Manager is this
    /// scheduler's claimant, since the Manager's reply does not say which of
    /// its sessions made it.
    async fn disposition_without_delivery(
        &self,
        item: &WaitingItem,
        action: &ah_manager_agent::decision::ManagerAction,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Option<InboxManagerDisposition> {
        let reframed = match action.kind() {
            ManagerActionKind::Reframe => self.reframed_request(item).await,
            _ => None,
        };
        let request = reframed.as_ref().map(|record| record.id.0.to_string());
        let fork = reframed
            .and_then(|record| record.session_id)
            .unwrap_or_else(|| self.claimant.clone());
        disposition_for(action, at, &fork, request.as_deref())
    }

    /// The newest feedback request whose `reframes` names `item`: the
    /// reframed question the Manager's fork created for it.
    async fn reframed_request(
        &self,
        item: &WaitingItem,
    ) -> Option<ah_local_db::FeedbackRequestRecord> {
        let tenant = ah_local_db::TenantContext::default();
        let store =
            ah_local_db::FeedbackRequestStore::for_database(self.state.db.as_ref(), &tenant);
        let filter = ah_local_db::FeedbackRequestFilter {
            reframes_item_id: Some(item.id.clone()),
            limit: Some(1),
            ..ah_local_db::FeedbackRequestFilter::default()
        };
        match store.list(&filter).await {
            Ok(records) => records.into_iter().next(),
            Err(error) => {
                tracing::warn!(item = %item.id, %error, "evaluation scheduler: could not read the item's reframed question; recording the Manager's");
                None
            }
        }
    }
}

/// The boundary the Manager decides an async feedback request under (q7):
/// it may answer it when `feedback` is consented, as a question it is held on
/// under `questions`, and do nothing else with it. A request the session is
/// not held on is never a reason to steer, continue or decide for the session.
fn feedback_answer_boundary(boundary: &ConsentBoundary) -> ConsentBoundary {
    ConsentBoundary {
        allow_continue: false,
        allow_async_feedback: false,
        allow_answer_blocking: boundary.allow_async_feedback,
        allow_answer_permission: false,
        allow_product_decision: false,
    }
}

/// Whether `item`'s feedback request is still pending: an operator's answer,
/// its expiry or its withdrawal ends it, and then nothing is delivered.
async fn pending_feedback(state: &AppState, item: &WaitingItem) -> bool {
    let Some(id) = item.request_id.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
        return false;
    };
    let tenant = ah_local_db::TenantContext::default();
    match ah_local_db::FeedbackRequestStore::for_database(state.db.as_ref(), &tenant)
        .get(ah_local_db::FeedbackRequestId(id))
        .await
    {
        Ok(Some(record)) => {
            record.is_pending() && !crate::feedback_channels::is_past_expiry(&record)
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(item = %item.id, %error, "the feedback request could not be read");
            false
        }
    }
}

/// What the Manager's decision `action`, carried out at `at` by the Manager
/// session `fork_session_id`, records on the item (FM-AREQ55).
///
/// A delivered answer or product decision is `answered`; a reframe is
/// `reframed`, naming `reframed_request_id` (the request the server found
/// reframing the item) or else the request the Manager named; a pass-on is
/// `passed_on`. A `continue`, with or without an async question, records
/// nothing. The reason is the action's `reason`, else its `rationale`.
pub(crate) fn disposition_for(
    action: &ah_manager_agent::decision::ManagerAction,
    at: chrono::DateTime<chrono::Utc>,
    fork_session_id: &str,
    reframed_request_id: Option<&str>,
) -> Option<InboxManagerDisposition> {
    use ah_rest_api_contract::ManagerDispositionKind;
    let kind = match action.kind() {
        ManagerActionKind::Continue | ManagerActionKind::ContinueWhileAskingAsync => return None,
        ManagerActionKind::AnswerBlockingQuestion | ManagerActionKind::MakeProductDecision => {
            ManagerDispositionKind::Answered
        }
        ManagerActionKind::Reframe => ManagerDispositionKind::Reframed,
        ManagerActionKind::PassOn => ManagerDispositionKind::PassedOn,
    };
    let reframed_request_id = (kind == ManagerDispositionKind::Reframed)
        .then(|| {
            reframed_request_id
                .map(str::to_string)
                .or_else(|| action.reframed_request_id.clone())
        })
        .flatten();
    Some(InboxManagerDisposition {
        kind,
        at,
        fork_session_id: fork_session_id.to_string(),
        reason: action.reason.clone().or_else(|| action.rationale.clone()).unwrap_or_default(),
        spec_refs: action.spec_refs.clone(),
        sources: action.sources.clone(),
        reframed_request_id,
    })
}

/// What a session held on `item` waits on. A permission gate is one, and so
/// is a pending question no question event explains (a native agent's own
/// permission prompt reaches the server that way): it may be a gate, so
/// answering it needs the `permissions` category
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
fn question_gate(item: &WaitingItem) -> QuestionGate {
    question_gate_of(item.kind, item.question.is_some())
}

/// [`question_gate`] of an item of `kind` that does (`has_question`) or does
/// not carry its question's text; shared with a Manager session's own claim
/// ([`crate::manager_consent::act_for_item`]), so the two read an item alike.
pub(crate) fn question_gate_of(kind: InboxItemKind, has_question: bool) -> QuestionGate {
    match kind {
        InboxItemKind::BlockedQuestion if has_question => QuestionGate::Question,
        _ => QuestionGate::Permission,
    }
}

impl ManagerItemEvaluator {
    /// Whether `item` is still the wait its session is in: the same wait
    /// (its id), still of the kind the decision was made for (a wait refines
    /// in place, so an ended turn that turned out to be a question keeps its
    /// id, and a turn-end steer must not reach the question), parked on the
    /// same request, and not ended by
    /// the session's status, as the inbox's own listing reads it
    /// ([`crate::inbox::status_ends_wait`]).
    async fn still_waiting(&self, item: &WaitingItem) -> bool {
        if let Some(server) = item.server.as_deref() {
            return self.still_waiting_on(server, item).await;
        }
        let state = &self.state;
        // An async feedback request waits while it is pending: the session's
        // own wait is not what it waits on.
        if item.kind == InboxItemKind::AsyncFeedback {
            return pending_feedback(state, item).await;
        }
        let waiting = state
            .inbox
            .waiting(item.session(), || async {
                crate::handlers::sessions::load_session_history(
                    state.session_store.as_ref(),
                    state.config.recordings_dir.as_deref(),
                    item.session(),
                    "evaluation_still_waiting",
                )
                .await
            })
            .await;
        let Some(waiting) = waiting.filter(|waiting| {
            waiting.item_id(item.session()) == item.id
                && waiting.kind == item.kind
                // A second question inside the same wait (a new request the
                // agent parked on) keeps the item's id and kind; an answer
                // decided for the first must not release the second.
                && waiting.request_id == item.request_id
        }) else {
            return false;
        };
        match state.session_store.get_session(item.session()).await {
            Ok(Some(stored)) => {
                !crate::inbox::status_ends_wait(waiting.kind, &stored.session.status)
            }
            // A session that is gone, or cannot be read, is not delivered to.
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(session_id = %item.session(), %error, "evaluation scheduler: could not re-read the session before delivery");
                false
            }
        }
    }
}

impl ManagerItemEvaluator {
    /// Send the Manager's decision `action` about `item` to its owning
    /// server `server`, which checks the claim, the wait and the session's
    /// own consent, and delivers (`specs/REST-Service/API.md` § Deliver a
    /// Manager decision). The owner's verdict is the evaluation's outcome: a
    /// delivery is [`EvaluationOutcome::Delivered`], a deferral for the
    /// session's consent [`EvaluationOutcome::Deferred`]. A refusal (`409
    /// claim_not_held` or `no_longer_waiting`) and a failure to reach the
    /// owner are an evaluation that did not decide on this wait
    /// ([`EvaluationOutcome::NotEvaluated`]): nothing was delivered, and the
    /// item is retried no sooner than [`EVALUATION_RETRY`] later, if it still
    /// waits.
    ///
    /// The delivery's operation id is the wait's own ([`remote_operation_id`]),
    /// so a decision sent again for the same wait after an answer was lost is
    /// delivered at most once. Nothing here depends on where the Manager
    /// session ran: only the decision is sent.
    async fn deliver_on(
        &self,
        site: &RemoteSite,
        item: &WaitingItem,
        action: &ah_manager_agent::decision::ManagerAction,
    ) -> EvaluationOutcome {
        let Some(action) = crate::handlers::manager_decision::wire_action(action) else {
            return EvaluationOutcome::Deferred(format!(
                "a {} of another server's item is not carried out here",
                action.action.as_str()
            ));
        };
        let delivery = ManagerDecisionDelivery {
            item_id: item.id.clone(),
            request_id: item.request_id.clone(),
            kind: crate::inbox::wire_kind(item.kind),
            action,
            claimant: self.claimant.clone(),
            operation_id: Some(remote_operation_id(item)),
        };
        // A relaying hub waits up to its own answer timeout for the origin.
        let within =
            crate::daemon_channel::DAEMON_ANSWER_TIMEOUT + crate::inbox::FLEET_INBOX_TIMEOUT;
        let answered: Result<ManagerDecisionAnswer, String> = match site {
            RemoteSite::Server(server) => {
                let upstream = match self.upstream(server) {
                    Ok(upstream) => upstream,
                    Err(error) => return EvaluationOutcome::NotEvaluated(error.to_string()),
                };
                match tokio::time::timeout(
                    within,
                    upstream.deliver_manager_decision(server, item.session(), &delivery),
                )
                .await
                {
                    Ok(Ok(answer)) => Ok(answer),
                    Ok(Err(error)) => Err(crate::error::ServerError::from(error).to_string()),
                    Err(_) => Err("no answer in time".to_string()),
                }
            }
            // The origin makes the claim, wait and consent checks itself, as
            // the hub's own route would relay them (`managerDecision`).
            RemoteSite::Origin { org_id, device_id } => match tokio::time::timeout(
                within,
                self.state.daemon_channels.request_manager_decision(
                    org_id,
                    device_id,
                    item.session(),
                    delivery,
                ),
            )
            .await
            {
                Ok(Ok(answer)) => origin_decision_answer(answer),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("no answer in time".to_string()),
            },
        };
        match answered {
            Ok(ManagerDecisionAnswer::Answered(answer)) => match answer.outcome {
                ManagerDecisionOutcome::Delivered => {
                    tracing::info!(item = %item.id, %site, operation = %answer.operation_id, "evaluation scheduler: the owning server delivered the decision");
                    EvaluationOutcome::Delivered(None)
                }
                ManagerDecisionOutcome::Deferred => EvaluationOutcome::Deferred(format!(
                    "{site} deferred it: {}",
                    answer.reason.as_deref().unwrap_or("no reason given")
                )),
            },
            Ok(ManagerDecisionAnswer::Refused(refused)) => EvaluationOutcome::NotEvaluated(
                format!("{site} refused the decision: {}", refused.code),
            ),
            Err(error) => EvaluationOutcome::NotEvaluated(format!(
                "the decision could not be delivered to {site}: {error}"
            )),
        }
    }

    /// [`Self::still_waiting`] for another server's item, read from its
    /// owner's inbox: it lists the same item id, of the same kind, parked on
    /// the same request. An owner that cannot be read is not delivered to.
    async fn still_waiting_on(&self, server: &str, item: &WaitingItem) -> bool {
        let Ok(upstream) = self.upstream(server) else {
            return false;
        };
        match tokio::time::timeout(crate::inbox::FLEET_INBOX_TIMEOUT, upstream.inbox(server)).await
        {
            Ok(Ok(inbox)) => inbox.items.iter().any(|listed| {
                listed.id == item.id
                    && crate::inbox::inbox_kind(listed.kind) == item.kind
                    && listed.request_id == item.request_id
                    // An item no session raised is never one the scheduler holds.
                    && listed.session.as_ref().is_some_and(|session| {
                        !crate::inbox::status_ends_wait(item.kind, &session.status)
                    })
            }),
            Ok(Err(error)) => {
                tracing::warn!(item = %item.id, %server, error = %crate::error::ServerError::from(error), "evaluation scheduler: could not re-read the owner's inbox before delivery");
                false
            }
            Err(_) => false,
        }
    }
}

/// The agent's latest messages, oldest first.
fn recent_messages(events: &[SessionEvent]) -> Vec<String> {
    let mut recent: Vec<String> = events
        .iter()
        .rev()
        .filter_map(|event| match event {
            SessionEvent::Thought(thought) => Some(
                String::from_utf8_lossy(&thought.thought).chars().take(MESSAGE_CHARS).collect(),
            ),
            _ => None,
        })
        .take(RECENT_MESSAGES)
        .collect();
    recent.reverse();
    recent
}

// ---------------------------------------------------------------------------
// The runner

/// A waiting item and its timer.
struct Tracked {
    item: WaitingItem,
    timer: ItemTimer,
    basis: Option<DeadlineBasis>,
    /// Whether an in-process [`EvaluationHold`] held the item at the last
    /// read, so a release can tell a hold that ended with a viewing lease
    /// from one that ended later.
    held_in_process: bool,
    /// The deadline as the estimate read when [`Self::basis`] last changed.
    /// Warmth is judged at planning (module docs), and only a change of the
    /// basis is a new planning: every other re-plan (a release from a hold,
    /// an evaluation that deferred) plans on this, not on the estimate as it
    /// reads now, which inside the reach margin reads `expiring` and would
    /// drop the deadline the item was planned on.
    judged: Option<CacheDeadline>,
}

impl Tracked {
    /// Start tracking `item`, evaluated under `mode`, resuming `record`
    /// when its timer kept one before a restart, and plan it.
    fn new(
        item: WaitingItem,
        mode: AutoAnswerTiming,
        record: Option<TimerRecord>,
        schedule: &Schedule,
        selector: &SelectorConfig,
    ) -> Self {
        let mut timer = ItemTimer::new(unix_ms(item.entered_at), mode);
        if let Some(record) = record {
            timer.resume(record);
        }
        let judged = deadline_of(&item, selector);
        timer.plan(schedule, judged);
        Self {
            basis: basis_of(&item, selector),
            item,
            timer,
            held_in_process: false,
            judged,
        }
    }

    /// A new reading of the item from the inbox. Its estimate is judged
    /// again, and the item re-planned, only when the estimate's basis
    /// changed and no evaluation is running; the evaluation's end re-plans,
    /// and the next reading takes the change.
    fn observe(&mut self, item: WaitingItem, schedule: &Schedule, selector: &SelectorConfig) {
        let basis = basis_of(&item, selector);
        self.item = item;
        if basis != self.basis && !self.timer.in_flight {
            self.basis = basis;
            self.judged = deadline_of(&self.item, selector);
            self.timer.plan(schedule, self.judged);
        }
    }

    /// Re-plan on the deadline judged at the last planning.
    fn replan(&mut self, schedule: &Schedule) {
        self.timer.plan(schedule, self.judged);
    }
}

/// An evaluation running: its item's session, and what cancels it.
struct Running {
    session_id: String,
    cancel: tokio_util::sync::CancellationToken,
}

/// An evaluation that ended: the item, the plan it fired on, when, how long
/// it took, and what it made.
struct Finished {
    item_id: String,
    planned: PlannedEvaluation,
    /// Where on the item's elapsed schedule it fired.
    fired_at: Duration,
    evaluated: Evaluated,
}

/// Sends its [`Finished`] when dropped: at the end of the evaluation, or
/// while a panic unwinds it.
struct FinishedReport {
    tx: tokio::sync::mpsc::UnboundedSender<Finished>,
    finished: Option<Finished>,
}

impl Drop for FinishedReport {
    fn drop(&mut self) {
        if let Some(finished) = self.finished.take() {
            let _ = self.tx.send(finished);
        }
    }
}

/// Whether the evaluation scheduler runs, and when it does not, why: the
/// `evaluation` field of `GET /api/v1/manager/status`
/// (`specs/REST-Service/API.md` § Manager Status; operator decision,
/// 2026-11-12: the operator sees the reason in the status, not only in the
/// log).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct EvaluationStatus {
    /// Whether the scheduler runs.
    pub running: bool,
    /// Why it does not; absent while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<EvaluationStatusReason>,
}

/// Why the evaluation scheduler does not run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct EvaluationStatusReason {
    /// `no_manager_agent`, `manager_agent_invalid`,
    /// `manager_agent_not_installed` or `manager_session_unavailable`.
    pub code: String,
    /// The agent the reason is about, as `--agent` spells it, when there is
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The text the server logs.
    pub message: String,
}

impl EvaluationStatusReason {
    fn new(code: &str, agent: Option<String>, message: String) -> Self {
        Self {
            code: code.to_string(),
            agent,
            message: format!("{message}; no item is evaluated"),
        }
    }
}

/// Why the server's configuration gives it no Manager agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerAgentUnresolved {
    /// The configuration was read, and resolves to no usable agent.
    NoAgent(ah_core::agent_selection::NoManagerAgent),
    /// The configuration could not be read: a layer did not load, or set
    /// `manager.agent` or `manager.model` to a value of the wrong type.
    /// Reported as `manager_agent_invalid`, with the loader's message.
    Unreadable(String),
}

/// Whether this server's evaluation scheduler runs: it does when a Manager
/// is installed ([`ManagerEvaluationSlot`]). Otherwise the reason is what the
/// server's configuration resolved `manager.agent` to
/// ([`ServerConfig::manager_agent`](crate::config::ServerConfig::manager_agent)):
/// no agent, an agent `--agent` does not accept, or one whose CLI is not
/// installed. An agent that resolves is still no Manager while the server
/// was not told where its Manager sessions are made from
/// ([`ServerConfig::manager_spawn`](crate::config::ServerConfig::manager_spawn)),
/// or its Manager could not be started.
pub fn evaluation_status(state: &AppState) -> EvaluationStatus {
    use ah_core::agent_selection::NoManagerAgent;
    if state.config.manager_evaluation.get().is_some() {
        return EvaluationStatus {
            running: true,
            reason: None,
        };
    }
    let reason = match &state.config.manager_agent {
        Some(Err(ManagerAgentUnresolved::Unreadable(error))) => EvaluationStatusReason::new(
            "manager_agent_invalid",
            None,
            format!("the `[manager]` configuration could not be read: {error}"),
        ),
        Some(Err(ManagerAgentUnresolved::NoAgent(
            no_agent @ NoManagerAgent::NoDefaultAgent(_),
        ))) => EvaluationStatusReason::new("no_manager_agent", None, no_agent.to_string()),
        Some(Err(ManagerAgentUnresolved::NoAgent(no_agent @ NoManagerAgent::Invalid(_)))) => {
            EvaluationStatusReason::new("manager_agent_invalid", None, no_agent.to_string())
        }
        Some(Err(ManagerAgentUnresolved::NoAgent(
            no_agent @ NoManagerAgent::NotInstalled { agent },
        ))) => EvaluationStatusReason::new(
            "manager_agent_not_installed",
            Some(agent.cli_arg().to_string()),
            no_agent.to_string(),
        ),
        Some(Ok(choice)) => EvaluationStatusReason::new(
            "manager_session_unavailable",
            Some(choice.agent.cli_arg().to_string()),
            if let Some(why) = state.config.manager_evaluation.refusal() {
                format!(
                    "`manager.agent` resolves to {}, but its Manager could not be started: {why}",
                    choice.agent.cli_arg()
                )
            } else {
                format!(
                    "`manager.agent` resolves to {}, but this server was not told where to make \
                     its Manager sessions from",
                    choice.agent.cli_arg()
                )
            },
        ),
        None => EvaluationStatusReason::new(
            "manager_session_unavailable",
            None,
            "this server was started without a Manager configuration".to_string(),
        ),
    };
    EvaluationStatus {
        running: false,
        reason: Some(reason),
    }
}

/// Start the scheduler when the server was given a Manager; `None`
/// otherwise, after logging why ([`evaluation_status`]).
pub fn start_evaluation_scheduler(state: &AppState) -> Option<tokio::task::JoinHandle<()>> {
    let Some(setup) = state.config.manager_evaluation.get() else {
        if let Some(reason) = evaluation_status(state).reason {
            // A configuration the operator can fix is a warning, and so is a
            // Manager that could not be started; a server that was not told
            // where to make Manager sessions from is how every daemon runs
            // until that is wired, which no operator can act on.
            if reason.code == "manager_session_unavailable"
                && state.config.manager_evaluation.refusal().is_none()
            {
                tracing::info!(
                    code = %reason.code,
                    agent = reason.agent.as_deref().unwrap_or(""),
                    "the evaluation scheduler does not run: {}",
                    reason.message
                );
            } else {
                tracing::warn!(
                    code = %reason.code,
                    agent = reason.agent.as_deref().unwrap_or(""),
                    "the evaluation scheduler does not run: {}",
                    reason.message
                );
            }
        }
        return None;
    };
    // The host's `manager.acting-lifetime` and `manager.acting-bias` over
    // the installed setup's defaults.
    let setup = match state.config.manager_schedule.as_deref() {
        Some(configured) => configured.apply(setup),
        None => setup,
    };
    tracing::info!(
        acting_lifetime = ?setup.acting_lifetime,
        acting_bias = setup.acting_bias,
        "the evaluation scheduler starts"
    );
    let evaluator = Arc::new(ManagerItemEvaluator::new(state.clone(), &setup));
    Some(tokio::spawn(run(state.clone(), setup, evaluator)))
}

async fn run(state: AppState, setup: ManagerEvaluationSetup, evaluator: Arc<ManagerItemEvaluator>) {
    let mut tracked = HashMap::<String, Tracked>::new();
    // The items being evaluated, kept apart from their timers: an item that
    // leaves the inbox and comes back under the same id mid-evaluation gets a
    // new timer, which must not fire a second evaluation of the same wait.
    // Each with its session and what cancels it.
    let mut evaluating = HashMap::<String, Running>::new();
    // The user's send and stop cancel the evaluations of their session
    // ("The user's send wins").
    let mut cancellations = state.config.inbox_claims.cancellations();
    let mut times = DecisionTimes::default();
    let (finished_tx, mut finished_rx) = tokio::sync::mpsc::unbounded_channel::<Finished>();
    let mut estimates = state.cache_warmth.subscribe();
    // The records the timers kept before a restart, taken up by each item's
    // new timer (`sync`); those of items no longer waiting are deleted after
    // the first read.
    let mut resumed = load_records(&state).await;
    loop {
        // Subscribe before reading, so a change during the read wakes the
        // next wait.
        let changed = state.inbox.changed();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let holds_changed = setup.holds.changed();
        tokio::pin!(holds_changed);
        holds_changed.as_mut().enable();

        let schedule = Schedule {
            curve: setup.curve,
            acting_bias: setup.acting_bias,
            acting_lifetime: setup.acting_lifetime,
            decision_p90: times.p90(),
        };
        let selector = state.inbox.settings().selector.clone();
        let clock = state.cache_warmth.clock();
        // Due-ness is judged at the time the inbox was read, never at a later
        // reading of the clock: an answer that lands after the read must not
        // let a stale "waiting" fire at a time the read never saw. The next
        // iteration, woken by the answer, cancels the item. When the inbox
        // cannot be read nothing fires: the timers hold a snapshot that may
        // list items already answered, and the read is retried.
        // The merged inbox: this server's items and every connected
        // server's ("Sessions on other servers").
        let mut degraded = Vec::new();
        // HHP-M1: each read of the inbox is timed as `evaluation_scheduler`.
        let read = match ah_hub_metrics::time_job(
            ah_hub_metrics::Job::EvaluationScheduler,
            crate::inbox::scheduler_inbox_items(&state),
        )
        .await
        {
            Ok(inbox) => {
                tracing::debug!(
                    items = inbox.items.len(),
                    remote = inbox.items.iter().filter(|item| item.server.is_some()).count(),
                    degraded = ?inbox.degraded,
                    "evaluation scheduler: read the inbox"
                );
                // An item that left the inbox ends its claim: the operator's
                // answer ends the item and the claim with it. Only the items
                // this read covers are judged; claims on items outside its
                // scope are left to lapse. An item of a server that could not
                // be read has not left: it keeps its claim and its record.
                let mut left: Vec<(String, Option<String>)> = tracked
                    .iter()
                    .filter(|(id, entry)| inbox.has_left(id, entry.item.server.as_deref()))
                    .map(|(id, entry)| (id.clone(), entry.item.server.clone()))
                    .collect();
                // A record kept before a restart does not say whose item it
                // was. While a server is degraded, the record of an item no
                // read lists is kept unless its session is this server's own.
                let mut kept = std::collections::HashSet::new();
                for id in resumed.keys().filter(|id| !tracked.contains_key(*id)) {
                    if !inbox.has_left(id, None) {
                        continue;
                    }
                    let own = match id.rsplit_once('@') {
                        Some((session, _)) => {
                            matches!(state.session_store.get_session(session).await, Ok(Some(_)))
                        }
                        None => true,
                    };
                    if inbox.degraded.is_empty() || own {
                        left.push((id.clone(), None));
                    } else {
                        kept.insert(id.clone());
                    }
                }
                for (left, server) in &left {
                    // An evaluation of an item that left decides nothing.
                    if let Some(evaluation) = evaluating.get(left) {
                        evaluation.cancel.cancel();
                    }
                    match server {
                        None => state.config.inbox_claims.end(left),
                        // On another server only this scheduler's own claim is
                        // released; the owner ends the item's other claims.
                        Some(server) => {
                            let evaluator = evaluator.clone();
                            let site = RemoteSite::Server(server.clone());
                            let left = left.clone();
                            tokio::spawn(async move {
                                let session =
                                    left.rsplit_once('@').map_or("", |(session, _)| session);
                                evaluator.release_on(&site, session, &left).await;
                            });
                        }
                    }
                    // Its wait ended: its record goes with it.
                    delete_record(&state, left).await;
                }
                state.config.inbox_claims.prune_lapsed(unix_ms(inbox.read_at));
                let read_at = inbox.read_at;
                degraded = inbox.degraded;
                sync(
                    &mut tracked,
                    &mut resumed,
                    inbox.items,
                    &degraded,
                    &state,
                    &schedule,
                    &selector,
                )
                .await;
                resumed.retain(|id, _| kept.contains(id));
                Some(unix_ms(read_at))
            }
            Err(error) => {
                tracing::warn!(%error, "evaluation scheduler: could not read the inbox; retrying");
                None
            }
        };
        let now_ms = read.unwrap_or_default();
        for (id, entry) in tracked.iter_mut().filter(|_| read.is_some()) {
            let viewed_until = setup.holds.viewed_until(entry.item.session());
            let viewed = viewed_until.is_some_and(|until| until > now_ms);
            let in_process = setup.holds.is_held(id);
            let held = in_process || viewed;
            if held && !entry.timer.is_held() {
                entry.timer.hold(now_ms);
                store_record(&state, &entry.item, entry.timer.record()).await;
            } else if !held && entry.timer.is_held() {
                // A viewing lease that ran out before this read released the
                // item when it ran out, not when the scheduler woke to see it:
                // the elapsed schedule resumes from the lease's end. An
                // in-process hold is not timed: one that held the item at the
                // last read releases it at this read, as it always has.
                let released_at = if entry.held_in_process {
                    now_ms
                } else {
                    viewed_until.map_or(now_ms, |until| until.min(now_ms))
                };
                entry.timer.release(released_at);
                entry.replan(&schedule);
                store_record(&state, &entry.item, entry.timer.record()).await;
            }
            entry.held_in_process = in_process;
        }
        if read.is_some() {
            setup.holds.prune_viewing(now_ms);
        }
        // Nothing is evaluated for a server that could not be read: what it
        // holds is unknown until it is read again.
        let reachable = |entry: &Tracked| {
            entry.item.server.as_ref().is_none_or(|server| !degraded.contains(server))
        };
        for (id, entry) in tracked.iter_mut().filter(|_| read.is_some()) {
            if !entry.timer.due(now_ms) || evaluating.contains_key(id) || !reachable(entry) {
                continue;
            }
            let Some(planned) = entry.timer.planned() else {
                continue;
            };
            entry.timer.start();
            let cancel = tokio_util::sync::CancellationToken::new();
            evaluating.insert(
                id.clone(),
                Running {
                    session_id: entry.item.session().to_string(),
                    cancel: cancel.clone(),
                },
            );
            let elapsed = entry.timer.elapsed_at(now_ms);
            // Kept as evaluated before it runs: a server that stops while the
            // Manager decides, or after it delivered, does not decide this
            // point again when it restarts. An evaluation that reaches no
            // decision writes the record back as it was.
            let mut used_up = entry.timer.record();
            used_up.evaluated_position = Some(elapsed);
            if let Some(deadline) = planned.deadline {
                used_up.evaluated_deadlines.push(deadline.deadline_ms);
            }
            store_record(&state, &entry.item, used_up).await;
            let item = entry.item.clone();
            let item_id = id.clone();
            let evaluator = evaluator.clone();
            let finished_tx = finished_tx.clone();
            tracing::info!(
                item = %item_id,
                session_id = %item.session(),
                reason = ?planned.evaluation.reason,
                "evaluation scheduler: evaluating"
            );
            // The report is sent when it is dropped, at the evaluation's end
            // or while a panic unwinds it, so the item is never left in
            // flight for good.
            let mut report = FinishedReport {
                tx: finished_tx,
                finished: Some(Finished {
                    item_id,
                    planned,
                    fired_at: elapsed,
                    evaluated: Evaluated {
                        outcome: EvaluationOutcome::NotEvaluated("the evaluation panicked".into()),
                        decision_time: None,
                    },
                }),
            };
            tokio::spawn(async move {
                let evaluated = evaluator.evaluate(&item, planned, now_ms, elapsed, cancel).await;
                if let Some(finished) = report.finished.as_mut() {
                    finished.evaluated = evaluated;
                }
            });
        }
        // After a failed read only the retry wakes the loop: a planned time
        // already past would otherwise return at once and spin. An item whose
        // earlier evaluation is still running (it re-entered the inbox under
        // the same id) waits for that evaluation's end, which wakes the loop.
        let next_evaluation = tracked
            .iter()
            .filter(|_| read.is_some())
            .filter(|(id, _)| !evaluating.contains_key(*id))
            .map(|(_, entry)| entry)
            .filter(|entry| reachable(entry))
            .filter(|entry| !entry.timer.is_held() && !entry.timer.in_flight)
            .filter_map(|entry| entry.timer.planned())
            .map(|planned| planned.evaluation.at_ms)
            .min();
        // A held item whose viewing lease runs out is released then, which
        // nothing else would wake the loop for.
        let next_lease_end = tracked
            .values()
            .filter(|_| read.is_some())
            .filter(|entry| entry.timer.is_held())
            .filter_map(|entry| setup.holds.viewed_until(entry.item.session()))
            .min();
        let next = next_evaluation
            .into_iter()
            .chain(next_lease_end)
            .min()
            .and_then(|at_ms| i64::try_from(at_ms).ok())
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis);
        tokio::select! {
            () = async {
                match next {
                    Some(at) => clock.sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {}
            () = async {
                if read.is_some() {
                    std::future::pending::<()>().await;
                }
                tokio::time::sleep(INBOX_READ_RETRY).await;
            } => {}
            // A connected server's items change without waking this server,
            // so while one is connected the inbox is read again every poll.
            // A server can join after this wait began (a daemon's scheduler
            // starts before its hub connection is up, and an upstream is
            // installed after the server starts). Its membership is checked
            // on the same period, without waking the loop, so the first poll
            // follows a join by at most one period instead of waiting for
            // something of this server's own to change. A server that never
            // joins a fleet pays one timer per period and is never woken.
            () = async {
                let connected = || {
                    state
                        .config
                        .fleet_upstream
                        .get()
                        .is_some_and(|upstream| !upstream.servers().is_empty())
                };
                if connected() {
                    tokio::time::sleep(FLEET_INBOX_POLL).await;
                    return;
                }
                loop {
                    tokio::time::sleep(FLEET_INBOX_POLL).await;
                    if connected() {
                        return;
                    }
                }
            } => {}
            _ = estimates.recv() => {}
            () = &mut changed => {}
            () = &mut holds_changed => {}
            cancelled = cancellations.recv() => {
                match cancelled {
                    Ok(session_id) => {
                        for evaluation in evaluating.values() {
                            if evaluation.session_id == session_id {
                                evaluation.cancel.cancel();
                            }
                        }
                    }
                    // Fallen behind: an evaluation whose item the operator
                    // holds now is cancelled.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let now_ms = unix_ms(clock.now());
                        for (id, evaluation) in &evaluating {
                            let operators = state
                                .config
                                .inbox_claims
                                .holder(id, now_ms)
                                .is_some_and(|claim| {
                                    claim.claimant == crate::inbox_claims::OPERATOR_CLAIMANT
                                });
                            if operators {
                                evaluation.cancel.cancel();
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                }
            }
            Some(done) = finished_rx.recv() => {
                evaluating.remove(&done.item_id);
                // Only a decision the Manager made is a decision time.
                if let Some(took) = done.evaluated.decision_time {
                    times.record(took);
                }
                let Some(entry) = tracked.get_mut(&done.item_id) else {
                    continue;
                };
                let schedule = Schedule { decision_p90: times.p90(), ..schedule };
                match &done.evaluated.outcome {
                    EvaluationOutcome::Delivered(None) => {
                        entry.timer.finished(done.fired_at, done.planned, true);
                        store_record(&state, &entry.item, entry.timer.record()).await;
                    }
                    // What the Manager did with the item is kept with its
                    // record, which the inbox serves on the item.
                    EvaluationOutcome::Delivered(Some(disposition))
                    | EvaluationOutcome::Disposed(disposition) => {
                        tracing::info!(item = %done.item_id, kind = ?disposition.kind, "evaluation scheduler: recorded the Manager's disposition");
                        entry.timer.disposed(done.fired_at, done.planned, disposition.clone());
                        store_record(&state, &entry.item, entry.timer.record()).await;
                        state.inbox.change_signal().notify_waiters();
                    }
                    EvaluationOutcome::Deferred(why) => {
                        tracing::info!(item = %done.item_id, %why, "evaluation scheduler: deferred");
                        entry.timer.finished(done.fired_at, done.planned, false);
                        entry.replan(&schedule);
                        store_record(&state, &entry.item, entry.timer.record()).await;
                    }
                    EvaluationOutcome::NotEvaluated(why) => {
                        tracing::warn!(item = %done.item_id, %why, "evaluation scheduler: not evaluated; retrying");
                        let retry_at = unix_ms(clock.now()).saturating_add(millis(EVALUATION_RETRY));
                        entry.timer.interrupted(done.planned, retry_at);
                        store_record(&state, &entry.item, entry.timer.record()).await;
                    }
                }
            }
        }
    }
}

/// Bring the timers in step with the inbox: an item that left it is
/// cancelled (it was answered or dismissed), a new one is planned, and one
/// whose estimate changed (beyond its timed moves) is re-planned.
async fn sync(
    tracked: &mut HashMap<String, Tracked>,
    resumed: &mut HashMap<String, TimerRecord>,
    items: Vec<WaitingItem>,
    degraded: &[String],
    state: &AppState,
    schedule: &Schedule,
    selector: &SelectorConfig,
) {
    let waiting: std::collections::HashSet<String> =
        items.iter().map(|item| item.id.clone()).collect();
    // An item of a server that could not be read keeps its timer.
    tracked.retain(|id, entry| {
        waiting.contains(id)
            || entry.item.server.as_ref().is_some_and(|server| degraded.contains(server))
    });
    for item in items {
        // The Manager cannot log in for the operator. A wait refines in
        // place, so an item already tracked as an ended turn that turned out
        // to be a login request keeps its id: its timer is dropped here.
        if matches!(
            item.kind,
            InboxItemKind::LoginRequest
                | InboxItemKind::LoginExpired
                | InboxItemKind::ApprovalRequest
                // A person's decisions, which the Manager never makes.
                | InboxItemKind::SecurityApproval
                | InboxItemKind::AreqApproval
                | InboxItemKind::InteractiveCommand
                | InboxItemKind::CallVerdict
                | InboxItemKind::UnreviewedNote
        ) || managers_own_wait(&item)
        {
            let was_tracked = tracked.remove(&item.id).is_some();
            if resumed.remove(&item.id).is_some() || was_tracked {
                delete_record(state, &item.id).await;
            }
            continue;
        }
        match tracked.get_mut(&item.id) {
            Some(entry) => entry.observe(item, schedule, selector),
            None => {
                let mode = timing_mode(state, &item).await;
                let record = resumed.remove(&item.id);
                tracked.insert(
                    item.id.clone(),
                    Tracked::new(item, mode, record, schedule, selector),
                );
            }
        }
    }
}

/// Whether `item` is a wait of the Manager's own sessions that the scheduler
/// leaves to the operator (`specs/Manager-Agent.md` § The Manager's own
/// waits): any question, permission prompt or login of theirs. A Manager
/// session's ended turn is evaluated like any other's (operator ruling,
/// 2026-11-12); while an evaluation reads it as its session's reply, the
/// session holds it claimed.
fn managers_own_wait(item: &WaitingItem) -> bool {
    item.manager_role.is_some() && item.kind != InboxItemKind::EndedTurn
}

// ---------------------------------------------------------------------------
// Across a restart (`specs/Manager-Agent.md` § The evaluation scheduler,
// "Across a restart"): each item's [`TimerRecord`], kept in
// `manager_item_evaluations` by the item's id. A record that cannot be
// written or read is logged: the scheduler goes on with what it has in
// memory, as it did before records were kept.

/// Every record kept before this start, by item id.
async fn load_records(state: &AppState) -> HashMap<String, TimerRecord> {
    match ah_local_db::ManagerItemEvaluations::all(state.db.pool()).await {
        Ok(records) => records
            .into_iter()
            .map(|record| {
                let timer = TimerRecord {
                    held_total_ms: record.held_total_ms,
                    held_since_ms: record.held_since_ms,
                    evaluated_position: record.evaluated_position_ms.map(Duration::from_millis),
                    evaluated_deadlines: record.evaluated_deadlines,
                    delivered: record.delivered,
                    // A disposition this build cannot read is dropped, not
                    // the record: the scheduler still knows the wait is done.
                    disposition: record
                        .disposition
                        .and_then(|json| serde_json::from_str(&json).ok()),
                };
                (record.item_id, timer)
            })
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "evaluation scheduler: could not read its records");
            HashMap::new()
        }
    }
}

/// Keep `record` as `item`'s.
async fn store_record(state: &AppState, item: &WaitingItem, record: TimerRecord) {
    let stored = ah_local_db::ManagerItemEvaluationRecord {
        item_id: item.id.clone(),
        session_id: item.session().to_string(),
        held_total_ms: record.held_total_ms,
        held_since_ms: record.held_since_ms,
        evaluated_position_ms: record.evaluated_position.map(millis),
        evaluated_deadlines: record.evaluated_deadlines,
        delivered: record.delivered,
        disposition: record
            .disposition
            .and_then(|disposition| serde_json::to_string(&disposition).ok()),
    };
    let (org_id, _) = crate::inbox::default_inbox_scope(state);
    if let Err(error) =
        ah_local_db::ManagerItemEvaluations::upsert(state.db.pool(), &org_id, &stored).await
    {
        tracing::warn!(%error, item = %stored.item_id, "evaluation scheduler: could not keep its record");
    }
}

/// Forget the record of `item_id`, whose wait ended.
async fn delete_record(state: &AppState, item_id: &str) {
    if let Err(error) = ah_local_db::ManagerItemEvaluations::delete(state.db.pool(), item_id).await
    {
        tracing::warn!(%error, item = %item_id, "evaluation scheduler: could not delete its record");
    }
}

fn deadline_of(item: &WaitingItem, selector: &SelectorConfig) -> Option<CacheDeadline> {
    item.warmth.as_ref().and_then(|warmth| cache_deadline(warmth, selector))
}

fn basis_of(item: &WaitingItem, selector: &SelectorConfig) -> Option<DeadlineBasis> {
    item.warmth.as_ref().and_then(|warmth| DeadlineBasis::of(warmth, selector))
}

/// The session's `--auto-answer-timing`; `elapsed` when it stored none. For
/// another server's item it is the session's `manager` block as its owner
/// stores it: on the item when the owner's inbox served it, else read from
/// the owner (its `GET /api/v1/sessions/{id}`) once, when the scheduler
/// starts tracking the item.
async fn timing_mode(state: &AppState, item: &WaitingItem) -> AutoAnswerTiming {
    // A feedback request that names no session takes the default timing
    // (`specs/Manager-Agent.md` § The evaluation scheduler, q7).
    if item.session_id.is_none() {
        return AutoAnswerTiming::default();
    }
    if let Some(server) = item.server.as_deref() {
        if let Some(manager) = item.manager.as_ref() {
            return manager.auto_answer_timing.unwrap_or_default();
        }
        let Some(upstream) = state.config.fleet_upstream.get() else {
            return AutoAnswerTiming::default();
        };
        return match upstream.session(server, item.session()).await {
            Ok(session) => session
                .manager
                .and_then(|manager| manager.auto_answer_timing)
                .unwrap_or_default(),
            Err(error) => {
                let error = crate::error::ServerError::from(error);
                tracing::warn!(session_id = %item.session(), %server, %error, "evaluation scheduler: could not read the session's timing mode from its server");
                AutoAnswerTiming::default()
            }
        };
    }
    let session_id = item.session();
    match state.session_store.get_session(session_id).await {
        Ok(Some(stored)) => stored
            .manager_request
            .and_then(|manager| manager.auto_answer_timing)
            .unwrap_or_default(),
        Ok(None) => AutoAnswerTiming::default(),
        Err(error) => {
            tracing::warn!(%session_id, %error, "evaluation scheduler: could not read the session's timing mode");
            AutoAnswerTiming::default()
        }
    }
}

fn unix_ms(at: chrono::DateTime<chrono::Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).unwrap_or_default()
}

/// The operation id a decision about `item` is delivered under on its
/// owning server: one per wait (its item id, kind and request), the same
/// for every evaluation of it, so the owner delivers a decision for one wait
/// at most once whichever evaluation sent it.
fn remote_operation_id(item: &WaitingItem) -> String {
    let key = format!(
        "manager-decision\0{}\0{}\0{}",
        item.id,
        item.kind.as_str(),
        item.request_id.as_deref().unwrap_or_default()
    );
    format!(
        "mgr-{}",
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, key.as_bytes()).simple()
    )
}

fn at_ms(ms: u64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(i64::try_from(ms).unwrap_or(i64::MAX))
        .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
}

#[cfg(test)]
#[path = "evaluation_scheduler_tests.rs"]
mod tests;
