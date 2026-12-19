// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic cross-host clock-skew normalization.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §4.2.
//!
//! Priority tiers:
//! 1. Explicit host offset map (`host -> clock_skew_ms`).
//! 2. Causal difference-constraint solver over parent→child spawn edges:
//!    for every parent `P` on `host_P` spawning child `C` on `host_C` at
//!    `t_spawn` (parent clock) with child starting at `t_child_start` (child clock),
//!    enforces `t_child_start + skew(host_C) >= t_spawn + skew(host_P)`
//!    with `skew(anchor_host) = 0` (the root manager's host) and minimal L1
//!    deviation from 0 for every free host.
//! 3. Fallback: `clock_skew_ms = 0` when hosts are already causally consistent.

use std::collections::BTreeMap;

use crate::ingest::{IngestedSession, RawSpawnLink};
use crate::manifest::SessionRole;

/// Errors raised when clock-skew constraints are mathematically infeasible.
#[derive(Debug, thiserror::Error)]
pub enum ClockSkewError {
    #[error(
        "causal clock-skew constraints contain a negative cycle (contradictory timestamps or explicit offsets across hosts)"
    )]
    InfeasibleConstraints,
}

/// One causal ordering constraint between two hosts:
/// `skew[parent_host] - skew[child_host] <= child_raw_start_ms - parent_spawn_raw_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CausalConstraint {
    pub parent_host: String,
    pub child_host: String,
    /// `child_raw_start_ms - parent_spawn_raw_ms` (may be negative if child clock lags).
    pub slack_ms: i64,
}

/// Output of the deterministic clock-skew solver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSkewSolution {
    pub anchor_host: String,
    /// Per-host offset (`clock_skew_ms`) to ADD to raw host timestamps.
    pub host_skews_ms: BTreeMap<String, i64>,
}

impl ClockSkewSolution {
    /// Apply a host's skew offset to a raw millisecond timestamp safely.
    #[inline]
    pub fn normalize_ms(&self, host: &str, raw_ms: u64) -> u64 {
        let skew = self.host_skews_ms.get(host).copied().unwrap_or(0);
        apply_skew_ms(raw_ms, skew)
    }
}

/// Safely add a signed millisecond skew offset to an unsigned millisecond timestamp.
#[inline]
pub fn apply_skew_ms(raw_ms: u64, skew_ms: i64) -> u64 {
    if skew_ms >= 0 {
        raw_ms.saturating_add(skew_ms as u64)
    } else {
        raw_ms.saturating_sub(skew_ms.unsigned_abs())
    }
}

/// Solve per-host `clock_skew_ms` for a set of ingested sessions.
pub fn solve_clock_skew(
    sessions: &[IngestedSession],
    spawn_links: &[RawSpawnLink],
    explicit_host_skews: &BTreeMap<String, i64>,
) -> Result<ClockSkewSolution, ClockSkewError> {
    if sessions.is_empty() {
        return Ok(ClockSkewSolution {
            anchor_host: String::new(),
            host_skews_ms: explicit_host_skews.clone(),
        });
    }

    let mut host_list: Vec<String> = Vec::new();
    let mut host_idx: BTreeMap<String, usize> = BTreeMap::new();
    for s in sessions {
        if !host_idx.contains_key(&s.host) {
            let idx = host_list.len();
            host_list.push(s.host.clone());
            host_idx.insert(s.host.clone(), idx);
        }
    }
    for h in explicit_host_skews.keys() {
        if !host_idx.contains_key(h) {
            let idx = host_list.len();
            host_list.push(h.clone());
            host_idx.insert(h.clone(), idx);
        }
    }
    // Canonical deterministic ordering of hosts.
    host_list.sort();
    host_idx.clear();
    for (i, h) in host_list.iter().enumerate() {
        host_idx.insert(h.clone(), i);
    }

    let anchor_host = pick_anchor_host(sessions);
    let session_by_id: BTreeMap<&str, &IngestedSession> =
        sessions.iter().map(|s| (s.session_id.as_str(), s)).collect();

    // Build causal constraints across distinct hosts.
    let mut constraints: Vec<CausalConstraint> = Vec::new();
    for link in spawn_links {
        let Some(parent) = session_by_id.get(link.parent_session_id.as_str()) else {
            continue;
        };
        let Some(child) = session_by_id.get(link.child_session_id.as_str()) else {
            continue;
        };
        if parent.host == child.host {
            continue;
        }
        let slack_ms = (child.raw_started_at_ms as i128 - link.spawn_raw_ts_ms as i128)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        constraints.push(CausalConstraint {
            parent_host: parent.host.clone(),
            child_host: child.host.clone(),
            slack_ms,
        });
    }

    solve_difference_constraints(&host_list, &anchor_host, &constraints, explicit_host_skews)
}

/// Choose the deterministic anchor host: the root manager's host (or earliest
/// root session's host, breaking ties lexicographically by session_id).
fn pick_anchor_host(sessions: &[IngestedSession]) -> String {
    // 1. Prefer root manager (`role == Manager` and `parent_session_id.is_none()`).
    let mut managers: Vec<&IngestedSession> = sessions
        .iter()
        .filter(|s| s.role == SessionRole::Manager && s.parent_session_id.is_none())
        .collect();
    managers.sort_by(|a, b| {
        a.raw_started_at_ms
            .cmp(&b.raw_started_at_ms)
            .then(a.session_id.cmp(&b.session_id))
    });
    if let Some(m) = managers.first() {
        return m.host.clone();
    }

    // 2. Otherwise earliest root session (no parent).
    let mut roots: Vec<&IngestedSession> =
        sessions.iter().filter(|s| s.parent_session_id.is_none()).collect();
    roots.sort_by(|a, b| {
        a.raw_started_at_ms
            .cmp(&b.raw_started_at_ms)
            .then(a.session_id.cmp(&b.session_id))
    });
    if let Some(r) = roots.first() {
        return r.host.clone();
    }

    // 3. Fallback: earliest session overall.
    let mut all: Vec<&IngestedSession> = sessions.iter().collect();
    all.sort_by(|a, b| {
        a.raw_started_at_ms
            .cmp(&b.raw_started_at_ms)
            .then(a.session_id.cmp(&b.session_id))
    });
    all[0].host.clone()
}

/// Core difference-constraint solver using all-pairs shortest paths (Floyd-Warshall)
/// + sequential minimal-L1 projection toward 0.
///
/// Each constraint `skew[P] - skew[C] <= slack` is represented as a directed
/// edge `C -> P` with weight `slack` in the standard difference-constraint
/// convention `x[v] - x[u] <= w(u, v)`.
pub fn solve_difference_constraints(
    hosts: &[String],
    anchor_host: &str,
    constraints: &[CausalConstraint],
    explicit_skews: &BTreeMap<String, i64>,
) -> Result<ClockSkewSolution, ClockSkewError> {
    let n = hosts.len();
    let idx_of: BTreeMap<&str, usize> =
        hosts.iter().enumerate().map(|(i, h)| (h.as_str(), i)).collect();

    const INF: i128 = i128::MAX / 4;
    let mut dist = vec![vec![INF; n]; n];
    for (i, row) in dist.iter_mut().enumerate() {
        row[i] = 0;
    }

    // Add causal constraints: skew[P] - skew[C] <= slack  <=>  edge C -> P with weight slack.
    for c in constraints {
        let Some(&u) = idx_of.get(c.child_host.as_str()) else {
            continue;
        };
        let Some(&v) = idx_of.get(c.parent_host.as_str()) else {
            continue;
        };
        let w = i128::from(c.slack_ms);
        if w < dist[u][v] {
            dist[u][v] = w;
        }
    }

    // Pin explicit host offsets AND anchor_host = 0 (unless anchor itself is overridden).
    let mut fixed: Vec<Option<i64>> = vec![None; n];
    if let Some(&anchor_idx) = idx_of.get(anchor_host) {
        fixed[anchor_idx] = Some(explicit_skews.get(anchor_host).copied().unwrap_or(0));
    }
    for (h, &val) in explicit_skews {
        if let Some(&i) = idx_of.get(h.as_str()) {
            fixed[i] = Some(val);
        }
    }

    // Encode equality constraints between all initially fixed hosts:
    // x[j] - x[i] <= fixed[j] - fixed[i]  and  x[i] - x[j] <= fixed[i] - fixed[j].
    let fixed_indices: Vec<usize> =
        fixed.iter().enumerate().filter_map(|(i, v)| v.map(|_| i)).collect();
    for &i in &fixed_indices {
        let vi = i128::from(fixed[i].unwrap());
        for &j in &fixed_indices {
            if i == j {
                continue;
            }
            let vj = i128::from(fixed[j].unwrap());
            let w = vj - vi;
            if w < dist[i][j] {
                dist[i][j] = w;
            }
        }
    }

    // Compute transitive closure via Floyd-Warshall and detect any negative cycle.
    floyd_warshall(&mut dist, INF)?;

    // Sequentially fix each remaining free host to the value in its exact
    // feasible interval [lower, upper] closest to 0 (minimal L1 deviation).
    for h in 0..n {
        if fixed[h].is_some() {
            continue;
        }
        let mut lower: i128 = -INF;
        let mut upper: i128 = INF;
        for (f, val_opt) in fixed.iter().enumerate() {
            let Some(vf) = val_opt else { continue };
            let vf = i128::from(*vf);
            // x[h] - x[f] <= dist[f][h]  =>  x[h] <= vf + dist[f][h]
            if dist[f][h] < INF {
                upper = upper.min(vf + dist[f][h]);
            }
            // x[f] - x[h] <= dist[h][f]  =>  x[h] >= vf - dist[h][f]
            if dist[h][f] < INF {
                lower = lower.max(vf - dist[h][f]);
            }
        }
        if lower > upper {
            return Err(ClockSkewError::InfeasibleConstraints);
        }
        let chosen = 0i128.clamp(lower, upper) as i64;
        fixed[h] = Some(chosen);

        // Tighten equality edges between newly fixed `h` and previously fixed
        // nodes, then update shortest paths incrementally via `h`.
        let vh = i128::from(chosen);
        for (f, val_opt) in fixed.iter().enumerate() {
            if f == h {
                continue;
            }
            let Some(vf) = val_opt else { continue };
            let vf = i128::from(*vf);
            dist[f][h] = dist[f][h].min(vh - vf);
            dist[h][f] = dist[h][f].min(vf - vh);
        }
        // Incremental relaxation through `h` and any fixed neighbor keeps `dist` exact.
        floyd_warshall(&mut dist, INF)?;
    }

    let mut host_skews_ms = BTreeMap::new();
    for (i, h) in hosts.iter().enumerate() {
        host_skews_ms.insert(h.clone(), fixed[i].unwrap_or(0));
    }

    Ok(ClockSkewSolution {
        anchor_host: anchor_host.to_owned(),
        host_skews_ms,
    })
}

fn floyd_warshall(dist: &mut [Vec<i128>], inf: i128) -> Result<(), ClockSkewError> {
    let n = dist.len();
    for k in 0..n {
        let row_k = dist[k].clone();
        for row_i in dist.iter_mut() {
            let dik = row_i[k];
            if dik >= inf {
                continue;
            }
            for (cell, &dkj) in row_i.iter_mut().zip(row_k.iter()) {
                if dkj >= inf {
                    continue;
                }
                let cand = dik + dkj;
                if cand < *cell {
                    *cell = cand;
                }
            }
        }
    }
    for (i, row) in dist.iter().enumerate() {
        if row[i] < 0 {
            return Err(ClockSkewError::InfeasibleConstraints);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consistent_hosts_stay_at_zero_skew() {
        let hosts = vec!["fleet-01".into(), "fleet-02".into()];
        let constraints = vec![CausalConstraint {
            parent_host: "fleet-01".into(),
            child_host: "fleet-02".into(),
            slack_ms: 150,
        }];
        let sol = solve_difference_constraints(&hosts, "fleet-01", &constraints, &BTreeMap::new())
            .unwrap();
        assert_eq!(sol.host_skews_ms["fleet-01"], 0);
        assert_eq!(sol.host_skews_ms["fleet-02"], 0);
    }

    #[test]
    fn lagging_child_host_is_shifted_minimally_forward() {
        let hosts = vec!["fleet-01".into(), "fleet-02".into()];
        let constraints = vec![CausalConstraint {
            parent_host: "fleet-01".into(),
            child_host: "fleet-02".into(),
            slack_ms: -4200,
        }];
        let sol = solve_difference_constraints(&hosts, "fleet-01", &constraints, &BTreeMap::new())
            .unwrap();
        assert_eq!(sol.host_skews_ms["fleet-01"], 0);
        assert_eq!(sol.host_skews_ms["fleet-02"], 4200);
    }

    #[test]
    fn explicit_override_takes_priority() {
        let hosts = vec!["fleet-01".into(), "fleet-02".into()];
        let mut explicit = BTreeMap::new();
        explicit.insert("fleet-02".into(), 5000);
        let constraints = vec![CausalConstraint {
            parent_host: "fleet-01".into(),
            child_host: "fleet-02".into(),
            slack_ms: -4200,
        }];
        let sol =
            solve_difference_constraints(&hosts, "fleet-01", &constraints, &explicit).unwrap();
        assert_eq!(sol.host_skews_ms["fleet-01"], 0);
        assert_eq!(sol.host_skews_ms["fleet-02"], 5000);
    }
}
