// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session → project → global rollups.
//!
//! Implements the M0 FOUNDATION (store) rollup model from
//! `specs/Public/Session-Analytics.md` §"Aggregation Tiers": counters **sum**
//! across the contained sessions; time series are stored per session and
//! **re-bucketed** (union) when aggregated to project/global, so a project
//! heatmap is the union of its sessions' series. This is the `GROUP BY`/replay
//! rollup the spec prescribes rather than a bespoke time-series engine.
//!
//! It also computes the M0 activity averages (average session non-idle time,
//! average turn time, average idle time) per project and globally, from the
//! per-session [`crate::activity::SessionActivity`] reconstructions.

use crate::activity::SessionActivity;
use crate::store::{AnalyticsStore, Counter, SamplePoint, Scope};
use std::collections::BTreeMap;

/// Maps a session id to the project it belongs to. Sessions with no project map
/// to `None` and are included only in the global tier.
pub type ProjectMembership = BTreeMap<String, Option<String>>;

/// Re-scope a session-tier record to a target scope. Counters keep their value
/// (summed by the store's upsert); samples keep their timestamp/value (union).
fn rescope_counter(counter: &Counter, scope: Scope) -> Counter {
    Counter {
        scope,
        metric: counter.metric.clone(),
        bucket: counter.bucket.clone(),
        value: counter.value,
    }
}

fn rescope_sample(sample: &SamplePoint, scope: Scope) -> SamplePoint {
    SamplePoint {
        scope,
        metric: sample.metric.clone(),
        bucket: sample.bucket.clone(),
        timestamp: sample.timestamp,
        value: sample.value,
    }
}

/// Roll a session-tier store up to a store that also contains the project and
/// global tiers. The session-tier records are preserved; project/global tiers
/// are added by summing counters (per metric+bucket) and unioning samples.
pub fn roll_up(session_store: &AnalyticsStore, membership: &ProjectMembership) -> AnalyticsStore {
    let mut out = AnalyticsStore::new();

    // Preserve session-tier records verbatim.
    for c in session_store.counters() {
        out.add_counter(c.scope.clone(), c.metric.clone(), c.bucket.clone(), c.value);
    }
    for s in session_store.samples() {
        out.add_sample(s.clone());
    }

    // Project + global tiers.
    for c in session_store.counters() {
        let session_id = match c.scope.as_session_id() {
            Some(id) => id,
            None => continue,
        };
        if let Some(Some(project)) = membership.get(session_id) {
            let rc = rescope_counter(&c, Scope::Project(project.clone()));
            out.add_counter(rc.scope, rc.metric, rc.bucket, rc.value);
        }
        let gc = rescope_counter(&c, Scope::Global);
        out.add_counter(gc.scope, gc.metric, gc.bucket, gc.value);
    }
    for s in session_store.samples() {
        let session_id = match s.scope.as_session_id() {
            Some(id) => id,
            None => continue,
        };
        if let Some(Some(project)) = membership.get(session_id) {
            out.add_sample(rescope_sample(s, Scope::Project(project.clone())));
        }
        out.add_sample(rescope_sample(s, Scope::Global));
    }

    out
}

/// The activity averages for one tier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActivityAverages {
    /// Number of sessions contributing.
    pub session_count: u64,
    /// Mean non-idle (active) seconds per session.
    pub avg_non_idle_secs: Option<f64>,
    /// Mean turn duration in seconds, averaged over all turns in the tier.
    pub avg_turn_secs: Option<f64>,
    /// Mean idle seconds per session.
    pub avg_idle_secs: Option<f64>,
}

impl ActivityAverages {
    fn empty() -> Self {
        Self {
            session_count: 0,
            avg_non_idle_secs: None,
            avg_turn_secs: None,
            avg_idle_secs: None,
        }
    }
}

/// Compute activity averages over a set of per-session activity reconstructions.
///
/// - Average session non-idle time and average idle time are means **per
///   session**.
/// - Average turn time is the mean **per turn** across all sessions (turns from
///   short and long sessions weigh equally, per the spec's "averaged over
///   turns" wording).
pub fn average_activity<'a>(
    activities: impl IntoIterator<Item = &'a SessionActivity>,
) -> ActivityAverages {
    let mut session_count = 0u64;
    let mut total_non_idle = 0u64;
    let mut total_idle = 0u64;
    let mut total_turn_secs = 0u64;
    let mut total_turns = 0u64;

    for a in activities {
        session_count += 1;
        total_non_idle += a.non_idle_secs();
        total_idle += a.idle_secs();
        for turn in &a.turns {
            total_turn_secs += turn.duration_secs();
            total_turns += 1;
        }
    }

    if session_count == 0 {
        return ActivityAverages::empty();
    }

    ActivityAverages {
        session_count,
        avg_non_idle_secs: Some(total_non_idle as f64 / session_count as f64),
        avg_turn_secs: (total_turns > 0).then(|| total_turn_secs as f64 / total_turns as f64),
        avg_idle_secs: Some(total_idle as f64 / session_count as f64),
    }
}

/// Compute activity averages per project and globally from per-session
/// activities keyed by session id, using the project membership map.
pub struct ActivityRollup {
    /// Per-project averages, keyed by project id.
    pub per_project: BTreeMap<String, ActivityAverages>,
    /// Installation-wide averages.
    pub global: ActivityAverages,
}

/// Roll up activity averages to project + global tiers.
pub fn roll_up_activity(
    activities: &BTreeMap<String, SessionActivity>,
    membership: &ProjectMembership,
) -> ActivityRollup {
    // Group activities by project.
    let mut by_project: BTreeMap<String, Vec<&SessionActivity>> = BTreeMap::new();
    for (session_id, activity) in activities {
        if let Some(Some(project)) = membership.get(session_id) {
            by_project.entry(project.clone()).or_default().push(activity);
        }
    }

    let per_project = by_project
        .into_iter()
        .map(|(project, acts)| (project, average_activity(acts)))
        .collect();

    let global = average_activity(activities.values());

    ActivityRollup {
        per_project,
        global,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Interval;
    use crate::store::Metric;

    fn membership() -> ProjectMembership {
        let mut m = ProjectMembership::new();
        m.insert("s1".into(), Some("proj-a".into()));
        m.insert("s2".into(), Some("proj-a".into()));
        m.insert("s3".into(), Some("proj-b".into()));
        m
    }

    #[test]
    fn counters_sum_across_tiers() {
        let mut store = AnalyticsStore::new();
        store.add_counter(Scope::Session("s1".into()), Metric::Tokens, "input", 100);
        store.add_counter(Scope::Session("s2".into()), Metric::Tokens, "input", 200);
        store.add_counter(Scope::Session("s3".into()), Metric::Tokens, "input", 50);

        let rolled = roll_up(&store, &membership());
        // proj-a = s1 + s2 = 300
        assert_eq!(
            rolled.counter(&Scope::Project("proj-a".into()), &Metric::Tokens, "input"),
            300
        );
        assert_eq!(
            rolled.counter(&Scope::Project("proj-b".into()), &Metric::Tokens, "input"),
            50
        );
        // global = 350
        assert_eq!(
            rolled.counter(&Scope::Global, &Metric::Tokens, "input"),
            350
        );
        // session tier preserved
        assert_eq!(
            rolled.counter(&Scope::Session("s1".into()), &Metric::Tokens, "input"),
            100
        );
    }

    #[test]
    fn samples_rebucket_across_tiers() {
        let mut store = AnalyticsStore::new();
        store.add_sample(SamplePoint {
            scope: Scope::Session("s1".into()),
            metric: Metric::ContextOccupancy,
            bucket: "role=research".into(),
            timestamp: 1,
            value: 0.3,
        });
        store.add_sample(SamplePoint {
            scope: Scope::Session("s2".into()),
            metric: Metric::ContextOccupancy,
            bucket: "role=research".into(),
            timestamp: 2,
            value: 0.6,
        });
        let rolled = roll_up(&store, &membership());
        let proj_samples: Vec<_> = rolled
            .samples()
            .filter(|s| s.scope == Scope::Project("proj-a".into()))
            .collect();
        // union of s1 + s2 series = 2 points at proj-a
        assert_eq!(proj_samples.len(), 2);
        let global_samples: Vec<_> =
            rolled.samples().filter(|s| s.scope == Scope::Global).collect();
        assert_eq!(global_samples.len(), 2);
    }

    #[test]
    fn activity_averages_per_project_and_global() {
        let mut activities = BTreeMap::new();
        // s1 (proj-a): non-idle 40, idle 20, turns [10, 30]
        activities.insert(
            "s1".to_string(),
            SessionActivity {
                turns: vec![
                    Interval { start: 0, end: 10 },
                    Interval { start: 30, end: 60 },
                ],
                idle: vec![Interval { start: 10, end: 30 }],
                non_idle: vec![
                    Interval { start: 0, end: 10 },
                    Interval { start: 30, end: 60 },
                ],
            },
        );
        // s2 (proj-a): non-idle 20, idle 0, turns [20]
        activities.insert(
            "s2".to_string(),
            SessionActivity {
                turns: vec![Interval { start: 0, end: 20 }],
                idle: vec![],
                non_idle: vec![Interval { start: 0, end: 20 }],
            },
        );
        let r = roll_up_activity(&activities, &membership());
        let a = r.per_project.get("proj-a").expect("proj-a");
        // avg non-idle = (40 + 20)/2 = 30
        assert_eq!(a.avg_non_idle_secs, Some(30.0));
        // avg idle = (20 + 0)/2 = 10
        assert_eq!(a.avg_idle_secs, Some(10.0));
        // avg turn = (10 + 30 + 20)/3 = 20
        assert_eq!(a.avg_turn_secs, Some(20.0));
        // global has 2 sessions
        assert_eq!(r.global.session_count, 2);
        assert_eq!(r.global.avg_non_idle_secs, Some(30.0));
    }
}
