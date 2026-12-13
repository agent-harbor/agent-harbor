// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remedies.md § Ranking: the open, not yet accepted remedies of every pool
//! in one order, the top `fleet.balance.remedies.offer-count` offered, and
//! the lifecycle events that bring the records there ([`rank`]).
//!
//! `release.*` remedies are ranked in a list of their own, and at most
//! [`RELEASE_OFFER_COUNT`] of them is offered beside the top offers: they
//! give capacity back and are listed apart, under "Going to waste"
//! (§ Near the practical limit, "Release remedies stand apart").
//!
//! The order, each key breaking the previous one's ties:
//!
//! 1. remedies that relieve their pool's bottleneck before those that do not
//!    (§ Ranking, rule 1, amended 2026-11-25: a free remedy that frees a
//!    resource other than the one in deficit "ranks after the remedies that
//!    relieve the bottleneck");
//! 2. cost class: free with no decision, free with a decision, then (while
//!    the operator binds the remedy's pool) free but needing the operator's
//!    time (amended 2026-11-24), then costing money. Cost class "orders the
//!    ways of growing the same capacity" (amended 2026-11-25): inside one
//!    pool and capacity kind, free always comes first. A costing remedy that
//!    the free ones of its pool and kind do not cover is "never held back":
//!    it ranks right after the worst of those free ones instead of after
//!    every free remedy of the fleet ([`cost_rank`]);
//! 3. the unverified penalty ([`super::kind::unverified_penalty`]): inside
//!    its cost class, an action whose last verified-or-unverified record in
//!    the pool ended `unverified` ranks after the unpenalised ones, so a free
//!    unverified remedy still ranks before a costing verified one;
//! 4. perishability: remedies that use perishable surplus first;
//! 5. throughput gained, `min(effect_sessions, deficit)`, larger first; 0
//!    for a remedy that does not relieve the bottleneck, and in a pool with
//!    no deficit;
//! 6. time to effect, shorter first. Rules 5 and 6 judge the same option,
//!    the one with the greatest throughput gained, ties going to the
//!    quicker;
//! 7. a stable tie-break: older first (`created_at`), then the id.
//!
//! The penalty's place, the per-pool-and-kind reading of "never holds
//! back", the separate list of releases, rule 3 in a pool with no deficit
//! and the one judged option are the choices agent-upgrades made on
//! 2026-12-10, not yet approved by the operator (Remedies.md § Ranking, "Choices made in
//! implementation, 2026-12-10"); relieving the bottleneck as the first key
//! for every pool stays provisional (agent-upgrades 2026-12-09; awaiting
//! the operator).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ah_rest_api_contract::fleet_remedies::{
    Remedy, RemedyCategory, RemedyId, RemedyOption, RemedyStatus,
};

use super::lifecycle::RemedyEvent;

/// Slack for comparing the free remedies' cover with a deficit, both
/// decimals of sessions.
const COVER_SLACK: f64 = 1e-9;

/// § Ranking, rule 1: what accepting a remedy costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CostClass {
    /// Free, and nobody needs to decide anything.
    FreeNoDecision,
    /// Free, but a person decides (an interview, approving a plan).
    FreeWithDecision,
    /// It costs money.
    Costing,
}

/// One remedy and what its kind and the balance model say about it.
#[derive(Debug, Clone, Copy)]
pub struct RankCandidate<'a> {
    /// The record; `proposed` or `offered`.
    pub remedy: &'a Remedy,
    /// Its cost class.
    pub cost: CostClass,
    /// Whether it needs the operator's time (an interview,
    /// `backlog.unblock`).
    pub needs_operator_time: bool,
    /// Whether it grows the resource that binds its pool. A remedy that
    /// frees another resource (reclaiming disk while CPU binds) does not.
    pub relieves_bottleneck: bool,
    /// Whether it uses perishable surplus before its deadline.
    pub perishable: bool,
    /// Its pool's `deficit_sessions`; `None` when the pool has none.
    pub pool_deficit: Option<f64>,
    /// Whether the operator binds its pool.
    pub operator_binds: bool,
    /// [`super::kind::unverified_penalty`] for its action and pool.
    pub penalised: bool,
}

impl RankCandidate<'_> {
    /// § Ranking, rule 3, for one option: `min(effect_sessions, deficit)`,
    /// never negative; 0 when the remedy does not relieve the bottleneck
    /// ("it gains nothing by rule 3") or its pool has no deficit (approved by
    /// agent-upgrades 2026-12-10: such a remedy ranks by rules 1, 2 and 4).
    fn gained(&self, option: &RemedyOption) -> f64 {
        match self.pool_deficit {
            Some(deficit) if self.relieves_bottleneck => {
                option.effect_sessions.min(deficit).max(0.0)
            }
            _ => 0.0,
        }
    }

    /// The one option rules 3 and 4 judge (approved by agent-upgrades
    /// 2026-12-10): the one with the greatest throughput gained, ties going
    /// to the quicker, so the two rules never mix two options. `None` only
    /// for a record without options, which `Remedy::validate` refuses.
    fn judged_option(&self) -> Option<&RemedyOption> {
        self.remedy.options.iter().max_by(|a, b| {
            self.gained(a)
                .total_cmp(&self.gained(b))
                .then_with(|| b.time_to_effect_seconds.cmp(&a.time_to_effect_seconds))
        })
    }

    /// § Ranking, rule 3: the throughput gained by the judged option.
    pub fn throughput(&self) -> f64 {
        self.judged_option().map_or(0.0, |option| self.gained(option))
    }

    /// § Ranking, rule 4: the judged option's time to effect.
    fn time_to_effect(&self) -> u64 {
        self.judged_option().map_or(u64::MAX, |option| option.time_to_effect_seconds)
    }
}

/// The outcome of [`rank`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranking {
    /// Every candidate, best first: the remedies, then the releases.
    pub order: Vec<RemedyId>,
    /// The offered ones: the first `offer-count` remedies and the first
    /// [`RELEASE_OFFER_COUNT`] releases.
    pub offered: Vec<RemedyId>,
    /// The events that bring the records there, in `order`: `RankedIn` for
    /// a `proposed` record in the top offers and `RankedOut` for an
    /// `offered` one that fell out (it keeps its id). Records already where
    /// they belong get none.
    pub events: Vec<(RemedyId, RemedyEvent)>,
}

/// A candidate [`rank`] cannot place.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RankError {
    /// Only `proposed` and `offered` records are ranked; an accepted one is
    /// no longer an offer, and a terminal one is over.
    #[error("{id} is {status}; only proposed and offered remedies are ranked")]
    NotRankable {
        /// The record.
        id: RemedyId,
        /// Its status.
        status: RemedyStatus,
    },
}

/// Ranks `candidates` and offers the top `offer_count` (Remedies.md
/// § Ranking; see the module documentation for the order).
pub fn rank(candidates: &[RankCandidate<'_>], offer_count: usize) -> Result<Ranking, RankError> {
    if let Some(candidate) = candidates.iter().find(|candidate| {
        !matches!(
            candidate.remedy.status,
            RemedyStatus::Proposed | RemedyStatus::Offered
        )
    }) {
        return Err(RankError::NotRankable {
            id: candidate.remedy.id.clone(),
            status: candidate.remedy.status,
        });
    }
    let free = free_remedies(candidates);
    let (releases, others): (Vec<&RankCandidate<'_>>, Vec<&RankCandidate<'_>>) = candidates
        .iter()
        .partition(|candidate| candidate.remedy.kind == RemedyCategory::Release);
    let mut ranking = Ranking {
        order: Vec::new(),
        offered: Vec::new(),
        events: Vec::new(),
    };
    for (mut list, count) in [(others, offer_count), (releases, RELEASE_OFFER_COUNT)] {
        list.sort_by(|a, b| compare(a, b, &free));
        for (position, candidate) in list.into_iter().enumerate() {
            let id = candidate.remedy.id.clone();
            let offer = position < count;
            if offer {
                ranking.offered.push(id.clone());
            }
            match (offer, candidate.remedy.status) {
                (true, RemedyStatus::Proposed) => {
                    ranking.events.push((id.clone(), RemedyEvent::RankedIn));
                }
                (false, RemedyStatus::Offered) => {
                    ranking.events.push((id.clone(), RemedyEvent::RankedOut));
                }
                _ => {}
            }
            ranking.order.push(id);
        }
    }
    Ok(ranking)
}

/// How many `release.*` remedies are offered, beside the top offer-count
/// of the others (agent-upgrades 2026-12-10, Remedies.md § Ranking).
pub const RELEASE_OFFER_COUNT: usize = 1;

/// A capacity: one kind of remedy in one pool ("the ways of growing the
/// same capacity", § Ranking rule 1).
type Capacity<'a> = (&'a str, RemedyCategory);

/// What rule 1 needs to know about one capacity's free remedies.
#[derive(Debug, Clone, Copy, Default)]
struct FreeRemedies {
    /// Whether they leave the pool's deficit uncovered: the sum of their
    /// throughput is below it.
    uncovered: bool,
    /// The worst (largest) cost ordinal among them; 0 when there are none.
    worst_rank: u8,
}

/// Each capacity's free remedies ([`FreeRemedies`]).
fn free_remedies<'a>(candidates: &[RankCandidate<'a>]) -> BTreeMap<Capacity<'a>, FreeRemedies> {
    let mut sums: BTreeMap<Capacity<'a>, (f64, Option<f64>, u8)> = BTreeMap::new();
    for candidate in candidates {
        let key = (candidate.remedy.pool.as_str(), candidate.remedy.kind);
        let entry = sums.entry(key).or_insert((0.0, candidate.pool_deficit, 0));
        if candidate.cost != CostClass::Costing {
            entry.0 += candidate.throughput();
            entry.2 = entry.2.max(free_rank(candidate));
        }
    }
    sums.into_iter()
        .map(|(key, (cover, deficit, worst_rank))| {
            let uncovered = deficit.is_some_and(|deficit| cover + COVER_SLACK < deficit);
            (
                key,
                FreeRemedies {
                    uncovered,
                    worst_rank,
                },
            )
        })
        .collect()
}

/// The cost ordinal of a free remedy: 0 with no decision, 1 with one, 2
/// when it needs the operator's time while the operator binds (amended
/// 2026-11-24: it "ranks after the free ones that do not").
fn free_rank(candidate: &RankCandidate<'_>) -> u8 {
    if candidate.needs_operator_time && candidate.operator_binds {
        2
    } else if candidate.cost == CostClass::FreeWithDecision {
        1
    } else {
        0
    }
}

/// The ordinal a costing remedy is held at once every free one is placed.
const COSTING_RANK: u8 = 3;

/// Rule 1's cost class as an ordinal, with the 2026-11-24 and 2026-11-25
/// amendments applied. A costing remedy ranks at [`COSTING_RANK`], after
/// every free one, unless the free remedies of its own capacity leave the
/// deficit uncovered; then it ranks right after the worst of those free
/// ones (the `costing` key of [`compare`] puts it after the free remedies
/// of that same ordinal), ahead of the other capacities' free remedies of a
/// worse ordinal. So inside one capacity free always comes first, and the
/// costing remedy is not held back behind the rest of the fleet's free
/// remedies. The capacity is the pool and the kind (approved by
/// agent-upgrades 2026-12-10, Remedies.md § Ranking).
fn cost_rank(candidate: &RankCandidate<'_>, free: &BTreeMap<Capacity<'_>, FreeRemedies>) -> u8 {
    if candidate.cost != CostClass::Costing {
        return free_rank(candidate);
    }
    let key = (candidate.remedy.pool.as_str(), candidate.remedy.kind);
    // `free_remedies` has an entry for every candidate's own capacity, its
    // costing ones included, so the lookup always finds one.
    match free.get(&key) {
        Some(capacity) if capacity.uncovered => capacity.worst_rank,
        _ => COSTING_RANK,
    }
}

fn compare(
    a: &RankCandidate<'_>,
    b: &RankCandidate<'_>,
    free: &BTreeMap<Capacity<'_>, FreeRemedies>,
) -> Ordering {
    let key = |c: &RankCandidate<'_>| {
        (
            !c.relieves_bottleneck,
            cost_rank(c, free),
            c.cost == CostClass::Costing,
            c.penalised,
            !c.perishable,
        )
    };
    key(a)
        .cmp(&key(b))
        .then_with(|| b.throughput().total_cmp(&a.throughput()))
        .then_with(|| a.time_to_effect().cmp(&b.time_to_effect()))
        .then_with(|| a.remedy.created_at.cmp(&b.remedy.created_at))
        .then_with(|| a.remedy.id.cmp(&b.remedy.id))
}
