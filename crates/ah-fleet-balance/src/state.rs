// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The binding resource, the state and its hysteresis, and the deficit
//! (Balance-Model.md, Binding resource and state; Deficits; Snapshot
//! additions, States, `deficit_sessions`, Hysteresis and numbers).

use std::collections::{BTreeMap, BTreeSet};

use ah_rest_api_contract::fleet_balance::BalanceState;
use chrono::{DateTime, Duration, Utc};

/// Slack for the tolerance comparison. The rule is `≤ T × (1 + tolerance)`,
/// equality included; supplies are decimals, so `T × 1.25` can land one ulp
/// either side of a supply the operator would call equal to it.
const EQUALITY_SLACK: f64 = 1e-9;

/// One of the four resources. The derived order is alphabetical, the order
/// a multi-resource state spells its names in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Resource {
    /// Backlog supply `B`.
    Backlog,
    /// Compute supply `C`.
    Compute,
    /// Inference supply `I`.
    Inference,
    /// Operator supply `O`.
    Operator,
}

/// A pool's four supplies. `operator` is `None` while the operator verdict
/// is `unknown`, and `backlog` is `None` while the server has no source of
/// ready work (Balance-Model.md, Backlog supply `B`, decided 2026-11-27).
/// An unknown supply takes no part in [`Supplies::throughput`],
/// [`classify`] or [`deficit_sessions`]: it is never read as 0. The pool's
/// state is `unknown` when the backlog is, and when the operator verdict is
/// while a source of the operator signals exists; with no such source an
/// unknown `O` leaves the state to the other three supplies (design choice
/// of agent-upgrades 2026-12-07, `OperatorInput::source_present`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Supplies {
    /// `C`.
    pub compute: f64,
    /// `I`.
    pub inference: f64,
    /// `B`, when known.
    pub backlog: Option<f64>,
    /// `O`, when known.
    pub operator: Option<f64>,
}

impl Supplies {
    /// The supplies present (known), alphabetically by resource.
    pub fn iter(&self) -> impl Iterator<Item = (Resource, f64)> + '_ {
        [
            (Resource::Backlog, self.backlog),
            (Resource::Compute, Some(self.compute)),
            (Resource::Inference, Some(self.inference)),
            (Resource::Operator, self.operator),
        ]
        .into_iter()
        .filter_map(|(r, s)| s.map(|s| (r, s)))
    }

    /// `T = min(C, I, B, O)` over the supplies present: an unknown `B` or
    /// `O` is left out, never counted as 0.
    pub fn throughput(&self) -> f64 {
        self.iter().map(|(_, s)| s).fold(f64::INFINITY, f64::min)
    }
}

/// The state the supplies imply, before `unknown` and hysteresis: the
/// resources within `T × (1 + tolerance)` bind; when every resource does,
/// none has meaningful slack and the state is `balanced`.
///
/// This one rule covers the spec table's `balanced`, `<resource>` and
/// `<r1>+<r2>…` rows: "the others exceed `T × (1 + tolerance)`" is exactly
/// "they are not within it".
pub fn classify(supplies: &Supplies, tolerance: f64) -> BalanceState {
    let limit = supplies.throughput() * (1.0 + tolerance) + EQUALITY_SLACK;
    let binding: BTreeSet<Resource> =
        supplies.iter().filter(|(_, s)| *s <= limit).map(|(r, _)| r).collect();
    if binding.len() == supplies.iter().count() {
        BalanceState::Balanced
    } else {
        state_of(&binding)
    }
}

/// The state naming exactly `binding`. Every non-empty proper subset of the
/// four resources has one spelling (alphabetical, joined by `+`); the empty
/// and the full set have no resource to name and are `balanced`.
pub fn state_of(binding: &BTreeSet<Resource>) -> BalanceState {
    use Resource::*;
    let has = |r| binding.contains(&r);
    match (has(Backlog), has(Compute), has(Inference), has(Operator)) {
        (true, false, false, false) => BalanceState::Backlog,
        (false, true, false, false) => BalanceState::Compute,
        (false, false, true, false) => BalanceState::Inference,
        (false, false, false, true) => BalanceState::Operator,
        (true, true, false, false) => BalanceState::BacklogCompute,
        (true, false, true, false) => BalanceState::BacklogInference,
        (true, false, false, true) => BalanceState::BacklogOperator,
        (false, true, true, false) => BalanceState::ComputeInference,
        (false, true, false, true) => BalanceState::ComputeOperator,
        (false, false, true, true) => BalanceState::InferenceOperator,
        (true, true, true, false) => BalanceState::BacklogComputeInference,
        (true, true, false, true) => BalanceState::BacklogComputeOperator,
        (true, false, true, true) => BalanceState::BacklogInferenceOperator,
        (false, true, true, true) => BalanceState::ComputeInferenceOperator,
        (false, false, false, false) | (true, true, true, true) => BalanceState::Balanced,
    }
}

/// The resources a state names; empty for `balanced` and `unknown`.
pub fn binding_resources(state: BalanceState) -> BTreeSet<Resource> {
    use Resource::*;
    let names: &[Resource] = match state {
        BalanceState::Balanced | BalanceState::Unknown => &[],
        BalanceState::Backlog => &[Backlog],
        BalanceState::Compute => &[Compute],
        BalanceState::Inference => &[Inference],
        BalanceState::Operator => &[Operator],
        BalanceState::BacklogCompute => &[Backlog, Compute],
        BalanceState::BacklogInference => &[Backlog, Inference],
        BalanceState::BacklogOperator => &[Backlog, Operator],
        BalanceState::ComputeInference => &[Compute, Inference],
        BalanceState::ComputeOperator => &[Compute, Operator],
        BalanceState::InferenceOperator => &[Inference, Operator],
        BalanceState::BacklogComputeInference => &[Backlog, Compute, Inference],
        BalanceState::BacklogComputeOperator => &[Backlog, Compute, Operator],
        BalanceState::BacklogInferenceOperator => &[Backlog, Inference, Operator],
        BalanceState::ComputeInferenceOperator => &[Compute, Inference, Operator],
    };
    names.iter().copied().collect()
}

/// `deficit_sessions` for the reported `state` from the current supplies:
/// the supply of the next resource to bind (the smallest supply the state
/// does not name) minus `throughput`, floored at 0; `None` exactly for
/// `balanced` and `unknown`.
///
/// A pool with ready work and no executors follows the same rule
/// (Balance-Model.md, Capacity pools, decided by the operator 2026-11-27):
/// its deficit is the whole demand only when the backlog is the next
/// resource to bind; when inference or the operator is smaller (10 ready
/// macOS items, no macOS executor, the pool's inference share 4), it is 4,
/// so `throughput + deficit_sessions` stays the popup's "next limit".
///
/// For one binding resource this is the Deficits formula,
/// `min(supply of the other resources) − supply_r`, over the known supplies
/// only. When the reported state names every resource still present (the
/// operator's supply has become unknown under a held `…+operator` state),
/// there is no next resource and the deficit is 0: the schema requires a
/// number for every other state. An unknown backlog never reaches here
/// under a held state: the model reports `unknown` at once for it
/// ([`crate::BalanceModel::snapshot`]).
pub fn deficit_sessions(state: BalanceState, supplies: &Supplies) -> Option<f64> {
    if !state.has_deficit() {
        return None;
    }
    let binding = binding_resources(state);
    let next = supplies
        .iter()
        .filter(|(r, _)| !binding.contains(r))
        .map(|(_, s)| s)
        .fold(f64::INFINITY, f64::min);
    if next.is_finite() {
        Some((next - supplies.throughput()).max(0.0))
    } else {
        Some(0.0)
    }
}

/// The `fleet.balance.window` hysteresis, per pool: a new state is reported
/// only after it has held for the window, and until then the previous state
/// stands.
///
/// The clock is the `now` of each observation. A pool's first observation is
/// reported at once: there is no previous state to stand, and reporting a
/// placeholder (`unknown`) for a window after every restart would raise and
/// clear conditions for nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct StateHysteresis {
    window: Duration,
    pools: BTreeMap<String, Held>,
}

#[derive(Debug, Clone, PartialEq)]
struct Held {
    reported: BalanceState,
    /// A different state seen since, and since when it has held without
    /// interruption.
    candidate: Option<(BalanceState, DateTime<Utc>)>,
}

impl StateHysteresis {
    /// Hysteresis over `window`. A zero window reports every state at once.
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            pools: BTreeMap::new(),
        }
    }

    /// Records the `current` state of `pool` at `now` and returns the state
    /// to report.
    ///
    /// The candidate state must hold without interruption: a third state, or
    /// a return to the reported one, restarts or clears it. An observation
    /// earlier than the candidate's start (a clock stepped back) does not
    /// count as time held.
    pub fn observe(
        &mut self,
        pool: &str,
        current: BalanceState,
        now: DateTime<Utc>,
    ) -> BalanceState {
        let window = self.window;
        let held = self.pools.entry(pool.to_string()).or_insert(Held {
            reported: current,
            candidate: None,
        });
        if current == held.reported {
            held.candidate = None;
            return held.reported;
        }
        let since = match held.candidate {
            Some((state, since)) if state == current => since,
            _ => now,
        };
        if now - since >= window {
            held.reported = current;
            held.candidate = None;
        } else {
            held.candidate = Some((current, since));
        }
        held.reported
    }

    /// The state reported for `pool`, if it has been observed.
    pub fn reported(&self, pool: &str) -> Option<BalanceState> {
        self.pools.get(pool).map(|h| h.reported)
    }

    /// Forgets the pools not in `present`, so a pool that comes back starts
    /// afresh.
    pub fn retain<'a>(&mut self, present: impl IntoIterator<Item = &'a str>) {
        let present: BTreeSet<&str> = present.into_iter().collect();
        self.pools.retain(|pool, _| present.contains(pool.as_str()));
    }
}
