// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-user rollups (Platform-Analytics **PM0**, OSS-side pure model).
//!
//! The base [`crate::rollup`] model hard-codes the three canonical Session
//! Analytics tiers (`session → project → global`) via [`crate::store::Scope`].
//! Platform-Analytics PM0 adds a **parallel, per-user** grouping that lives here
//! rather than being welded into [`crate::store::Scope`]: a per-user view exists
//! only in the commercial platform (it needs the authenticated
//! `session_id → user_id` join that OSS deployments do not have), so the OSS
//! substrate stays three-tier and this module layers the extra grouping on top.
//!
//! Two derivations, both **pure** (no I/O) so they are exhaustively unit-testable
//! and reused verbatim by the platform `ah-platform-analytics` crate:
//!
//! - [`roll_up_tokens_by_user`] groups the [`crate::store::Metric::Tokens`]
//!   counters (the exact counters the `tokens_and_models` derivation in
//!   [`crate::processor`] writes) by the owning user, so a user's token total is
//!   the SUM of their sessions' tokens — the same summation the store's
//!   project/global counter rollup uses, just keyed by user.
//! - [`roll_up_activity_by_user`] groups per-session
//!   [`crate::activity::SessionActivity`] reconstructions by user and reuses
//!   [`crate::rollup::average_activity`] VERBATIM, so the per-user activity
//!   averages are computed by exactly the same code as the project/global tier
//!   (no divergent second implementation to drift).
//!
//! Both roll the per-user results up to an org tier (via a `user_id → org_id`
//! map) and a global tier, mirroring the base model's project → global rollup.

use crate::activity::SessionActivity;
use crate::rollup::{ActivityAverages, average_activity};
use crate::store::{AnalyticsStore, Metric};
use std::collections::BTreeMap;

/// Maps a session id to the platform user that owns it (its task's
/// `created_by_user_id`). Sessions with no attributed user map to `None` and are
/// counted only in the global tier — never in any user's or org's total.
pub type UserMembership = BTreeMap<String, Option<String>>;

/// Maps a user id to the org (tenant) they belong to, used to roll per-user
/// totals up to the org tier. A user absent from this map contributes to the
/// global tier only.
pub type UserOrgMembership = BTreeMap<String, String>;

/// Token totals by direction for one grouping (a user, an org, or globally).
///
/// The three directions mirror the `Metric::Tokens` counter buckets the
/// processor writes (`input` / `output` / `cached`, see
/// [`crate::processor`]'s `tokens_and_models` derivation).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenTotals {
    /// Input (prompt) tokens.
    pub input: u64,
    /// Output (completion) tokens.
    pub output: u64,
    /// Cached (prompt-cache read) tokens.
    pub cached: u64,
}

impl TokenTotals {
    /// The grand total across all directions.
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output).saturating_add(self.cached)
    }

    /// Fold another bucket's tokens into this one (used when summing a user's
    /// sessions, or an org's users).
    fn add(&mut self, other: &TokenTotals) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cached = self.cached.saturating_add(other.cached);
    }

    /// Add a single `(bucket, value)` counter reading to the right direction.
    /// Unknown bucket labels are ignored (forward-compatible with future token
    /// dimensions the platform layer does not yet total).
    fn add_bucket(&mut self, bucket: &str, value: u64) {
        match bucket {
            "input" => self.input = self.input.saturating_add(value),
            "output" => self.output = self.output.saturating_add(value),
            "cached" => self.cached = self.cached.saturating_add(value),
            _ => {}
        }
    }
}

/// Per-user token totals rolled up to org and global tiers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserTokenRollup {
    /// Totals per user, keyed by user id.
    pub per_user: BTreeMap<String, TokenTotals>,
    /// Totals per org, keyed by org id (sum of the org's users' totals).
    pub per_org: BTreeMap<String, TokenTotals>,
    /// Installation-wide totals (sum over EVERY session's tokens, including
    /// sessions with no attributed user).
    pub global: TokenTotals,
}

/// Roll up per-session token counters to per-user, per-org, and global totals.
///
/// Reads the [`Metric::Tokens`] counters at the [`Scope::Session`] tier from
/// `store` (exactly what [`crate::processor`] writes), attributes each session's
/// tokens to its owning user via `users`, then sums users into orgs via `orgs`.
/// The global tier sums EVERY session's tokens regardless of attribution, so it
/// always reconciles with the base model's `Scope::Global` token counter.
pub fn roll_up_tokens_by_user(
    store: &AnalyticsStore,
    users: &UserMembership,
    orgs: &UserOrgMembership,
) -> UserTokenRollup {
    let mut per_user: BTreeMap<String, TokenTotals> = BTreeMap::new();
    let mut global = TokenTotals::default();

    for counter in store.counters() {
        if counter.metric != Metric::Tokens {
            continue;
        }
        let session_id = match counter.scope.as_session_id() {
            Some(id) => id,
            // Only the session tier carries the raw per-session tokens; higher
            // tiers (if any were pre-computed) are skipped to avoid double count.
            None => continue,
        };
        // Global is the sum over all sessions, attributed or not.
        global.add_bucket(&counter.bucket, counter.value);

        if let Some(Some(user_id)) = users.get(session_id) {
            per_user
                .entry(user_id.clone())
                .or_default()
                .add_bucket(&counter.bucket, counter.value);
        }
    }

    // Sum users into their orgs.
    let mut per_org: BTreeMap<String, TokenTotals> = BTreeMap::new();
    for (user_id, totals) in &per_user {
        if let Some(org_id) = orgs.get(user_id) {
            per_org.entry(org_id.clone()).or_default().add(totals);
        }
    }

    UserTokenRollup {
        per_user,
        per_org,
        global,
    }
}

/// Per-user activity averages rolled up to org and global tiers.
#[derive(Debug, Clone, PartialEq)]
pub struct UserActivityRollup {
    /// Averages per user, keyed by user id.
    pub per_user: BTreeMap<String, ActivityAverages>,
    /// Averages per org, keyed by org id (over all of the org's users'
    /// sessions).
    pub per_org: BTreeMap<String, ActivityAverages>,
    /// Installation-wide averages (over every session).
    pub global: ActivityAverages,
}

/// Roll up per-session activity to per-user, per-org, and global averages,
/// reusing [`average_activity`] verbatim for every tier.
///
/// A session with no attributed user contributes to the global average only.
/// The org tier re-groups the SAME per-session activities (not the per-user
/// averages) so an org average is a true per-session mean, not a mean of means.
pub fn roll_up_activity_by_user(
    activities: &BTreeMap<String, SessionActivity>,
    users: &UserMembership,
    orgs: &UserOrgMembership,
) -> UserActivityRollup {
    // Group per-session activities by user and (via the user→org map) by org.
    let mut by_user: BTreeMap<String, Vec<&SessionActivity>> = BTreeMap::new();
    let mut by_org: BTreeMap<String, Vec<&SessionActivity>> = BTreeMap::new();
    for (session_id, activity) in activities {
        if let Some(Some(user_id)) = users.get(session_id) {
            by_user.entry(user_id.clone()).or_default().push(activity);
            if let Some(org_id) = orgs.get(user_id) {
                by_org.entry(org_id.clone()).or_default().push(activity);
            }
        }
    }

    let per_user = by_user
        .into_iter()
        .map(|(user_id, acts)| (user_id, average_activity(acts)))
        .collect();
    let per_org = by_org
        .into_iter()
        .map(|(org_id, acts)| (org_id, average_activity(acts)))
        .collect();
    let global = average_activity(activities.values());

    UserActivityRollup {
        per_user,
        per_org,
        global,
    }
}

/// The mean human-response latency (seconds) each user achieved over the feedback
/// requests THEY answered, rolled up to org and global tiers.
///
/// Response time is attributed to the RESPONDER
/// ([`crate::feedback::FeedbackRecord::responder_user_id`]), never the task
/// owner, per PM0. Only human-answered requests contribute (via
/// [`crate::feedback::FeedbackRecord::human_response_secs`]); non-responses are
/// ignored here exactly as [`crate::feedback::summarize`] ignores them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserResponseRollup {
    /// Mean response seconds per responding user.
    pub per_user: BTreeMap<String, f64>,
    /// Mean response seconds per org (over all the org's users' answers).
    pub per_org: BTreeMap<String, f64>,
    /// Installation-wide mean response seconds.
    pub global: Option<f64>,
}

/// Compute the per-user / per-org / global mean human-response latency from a set
/// of feedback records, attributing each answered request to its responder.
pub fn roll_up_response_time_by_user<'a>(
    records: impl IntoIterator<Item = &'a crate::feedback::FeedbackRecord>,
    orgs: &UserOrgMembership,
) -> UserResponseRollup {
    // (sum_secs, count) accumulators so a mean is computed once at the end.
    let mut per_user: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut per_org: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut global: (u64, u64) = (0, 0);

    for r in records {
        // Only human-answered requests carry a latency; this also naturally
        // filters Manager-resolved / expired / withdrawn / pending non-responses.
        let Some(secs) = r.human_response_secs() else {
            continue;
        };
        global.0 = global.0.saturating_add(secs);
        global.1 += 1;

        if let Some(user_id) = &r.responder_user_id {
            let e = per_user.entry(user_id.clone()).or_default();
            e.0 = e.0.saturating_add(secs);
            e.1 += 1;
            if let Some(org_id) = orgs.get(user_id) {
                let o = per_org.entry(org_id.clone()).or_default();
                o.0 = o.0.saturating_add(secs);
                o.1 += 1;
            }
        }
    }

    let mean = |(sum, count): (u64, u64)| (count > 0).then(|| sum as f64 / count as f64);
    UserResponseRollup {
        per_user: per_user.into_iter().filter_map(|(k, v)| mean(v).map(|m| (k, m))).collect(),
        per_org: per_org.into_iter().filter_map(|(k, v)| mean(v).map(|m| (k, m))).collect(),
        global: mean(global),
    }
}

/// Convenience: read a single user's token totals out of `store` given the
/// session→user map (the platform token-attribution test's inner assertion).
pub fn user_token_totals(
    store: &AnalyticsStore,
    user_id: &str,
    users: &UserMembership,
) -> TokenTotals {
    let mut totals = TokenTotals::default();
    for counter in store.counters() {
        if counter.metric != Metric::Tokens {
            continue;
        }
        if let Some(session_id) = counter.scope.as_session_id() {
            if users.get(session_id) == Some(&Some(user_id.to_string())) {
                totals.add_bucket(&counter.bucket, counter.value);
            }
        }
    }
    totals
}

/// The global token total (sum over every session), used to reconcile the
/// per-user rollup against an independent authority (the platform usage ledger).
pub fn global_token_totals(store: &AnalyticsStore) -> TokenTotals {
    let mut totals = TokenTotals::default();
    for counter in store.counters() {
        if counter.metric == Metric::Tokens {
            if let Some(_id) = counter.scope.as_session_id() {
                totals.add_bucket(&counter.bucket, counter.value);
            }
        }
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Interval;
    use crate::feedback::{FeedbackRecord, FeedbackStatus};
    use crate::store::Scope;

    fn users() -> UserMembership {
        // s1,s2 → alice; s3 → bob; s4 → unattributed.
        let mut m = UserMembership::new();
        m.insert("s1".into(), Some("alice".into()));
        m.insert("s2".into(), Some("alice".into()));
        m.insert("s3".into(), Some("bob".into()));
        m.insert("s4".into(), None);
        m
    }

    fn orgs() -> UserOrgMembership {
        // alice,bob both in org-1.
        let mut m = UserOrgMembership::new();
        m.insert("alice".into(), "org-1".into());
        m.insert("bob".into(), "org-1".into());
        m
    }

    #[test]
    fn tokens_sum_per_user_org_and_global() {
        let mut store = AnalyticsStore::new();
        store.add_counter(Scope::Session("s1".into()), Metric::Tokens, "input", 100);
        store.add_counter(Scope::Session("s1".into()), Metric::Tokens, "output", 40);
        store.add_counter(Scope::Session("s2".into()), Metric::Tokens, "input", 200);
        store.add_counter(Scope::Session("s3".into()), Metric::Tokens, "input", 50);
        store.add_counter(Scope::Session("s3".into()), Metric::Tokens, "cached", 5);
        // Unattributed session still counts globally.
        store.add_counter(Scope::Session("s4".into()), Metric::Tokens, "input", 7);

        let r = roll_up_tokens_by_user(&store, &users(), &orgs());
        // alice = s1(100+40) + s2(200) → input 300, output 40, total 340.
        let alice = r.per_user.get("alice").expect("alice");
        assert_eq!(alice.input, 300);
        assert_eq!(alice.output, 40);
        assert_eq!(alice.total(), 340);
        // bob = s3 → input 50, cached 5, total 55.
        let bob = r.per_user.get("bob").expect("bob");
        assert_eq!(bob.input, 50);
        assert_eq!(bob.cached, 5);
        assert_eq!(bob.total(), 55);
        // org-1 = alice + bob = 340 + 55 = 395.
        assert_eq!(r.per_org.get("org-1").expect("org-1").total(), 395);
        // global = 340 + 55 + s4(7) = 402.
        assert_eq!(r.global.total(), 402);
        // The convenience accessors agree with the rollup.
        assert_eq!(user_token_totals(&store, "alice", &users()), *alice);
        assert_eq!(global_token_totals(&store).total(), 402);
    }

    #[test]
    fn activity_averages_per_user_org_and_global() {
        let mut activities = BTreeMap::new();
        // s1 (alice): non-idle 40, idle 20, turns [10,30].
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
        // s2 (alice): non-idle 20, idle 0, turns [20].
        activities.insert(
            "s2".to_string(),
            SessionActivity {
                turns: vec![Interval { start: 0, end: 20 }],
                idle: vec![],
                non_idle: vec![Interval { start: 0, end: 20 }],
            },
        );
        // s3 (bob): non-idle 100, idle 10, turns [100].
        activities.insert(
            "s3".to_string(),
            SessionActivity {
                turns: vec![Interval { start: 0, end: 100 }],
                idle: vec![Interval {
                    start: 100,
                    end: 110,
                }],
                non_idle: vec![Interval { start: 0, end: 100 }],
            },
        );

        let r = roll_up_activity_by_user(&activities, &users(), &orgs());
        // alice avg non-idle = (40+20)/2 = 30; avg idle = (20+0)/2 = 10;
        // avg turn = (10+30+20)/3 = 20.
        let alice = r.per_user.get("alice").expect("alice");
        assert_eq!(alice.avg_non_idle_secs, Some(30.0));
        assert_eq!(alice.avg_idle_secs, Some(10.0));
        assert_eq!(alice.avg_turn_secs, Some(20.0));
        assert_eq!(alice.session_count, 2);
        // bob: single session.
        let bob = r.per_user.get("bob").expect("bob");
        assert_eq!(bob.avg_non_idle_secs, Some(100.0));
        assert_eq!(bob.session_count, 1);
        // org-1 = alice's 2 + bob's 1 = 3 sessions.
        let org = r.per_org.get("org-1").expect("org-1");
        assert_eq!(org.session_count, 3);
        // avg non-idle over org = (40+20+100)/3 ≈ 53.333…
        assert!((org.avg_non_idle_secs.unwrap() - 160.0 / 3.0).abs() < 1e-9);
        // global includes s4 too — but s4 has no activity entry here, so global
        // is over the 3 present sessions.
        assert_eq!(r.global.session_count, 3);
    }

    #[test]
    fn response_time_attributed_to_responder() {
        let recs = vec![
            // alice answered two: 30s and 10s.
            FeedbackRecord {
                session_id: "s1".into(),
                created_at: 100,
                updated_at: 130,
                status: FeedbackStatus::Answered,
                responder_user_id: Some("alice".into()),
            },
            FeedbackRecord {
                session_id: "s3".into(), // bob's session, but ALICE answered it.
                created_at: 200,
                updated_at: 210,
                status: FeedbackStatus::Answered,
                responder_user_id: Some("alice".into()),
            },
            // bob answered one: 60s.
            FeedbackRecord {
                session_id: "s3".into(),
                created_at: 300,
                updated_at: 360,
                status: FeedbackStatus::Answered,
                responder_user_id: Some("bob".into()),
            },
            // Manager-resolved (excluded) and an expiry (non-response).
            FeedbackRecord {
                session_id: "s1".into(),
                created_at: 0,
                updated_at: 999,
                status: FeedbackStatus::ManagerResolved,
                responder_user_id: None,
            },
            FeedbackRecord {
                session_id: "s2".into(),
                created_at: 0,
                updated_at: 999,
                status: FeedbackStatus::Expired,
                responder_user_id: None,
            },
        ];
        let r = roll_up_response_time_by_user(&recs, &orgs());
        // alice mean = (30+10)/2 = 20 even though one was on bob's session.
        assert_eq!(r.per_user.get("alice"), Some(&20.0));
        // bob mean = 60.
        assert_eq!(r.per_user.get("bob"), Some(&60.0));
        // org-1 mean = (30+10+60)/3 ≈ 33.333…
        assert!((r.per_org.get("org-1").unwrap() - 100.0 / 3.0).abs() < 1e-9);
        // global mean = (30+10+60)/3 too.
        assert!((r.global.unwrap() - 100.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn empty_inputs_yield_empty_rollups() {
        let store = AnalyticsStore::new();
        let r = roll_up_tokens_by_user(&store, &UserMembership::new(), &UserOrgMembership::new());
        assert!(r.per_user.is_empty());
        assert!(r.per_org.is_empty());
        assert_eq!(r.global.total(), 0);

        let acts = BTreeMap::new();
        let ar = roll_up_activity_by_user(&acts, &UserMembership::new(), &UserOrgMembership::new());
        assert!(ar.per_user.is_empty());
        assert_eq!(ar.global.session_count, 0);

        let rr = roll_up_response_time_by_user(std::iter::empty(), &UserOrgMembership::new());
        assert!(rr.global.is_none());
    }
}
