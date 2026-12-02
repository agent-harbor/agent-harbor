// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Expiry-weighted ordering at the remote proxy host (`MAS-AREQ7`,
//! `specs/Account-Selection-Test-Strategy.md` § Expiry-weighted ordering,
//! SEL-T-518, SEL-T-519 and SEL-T-520).
//!
//! # Mocks
//!
//! None. The test runs the real proxy selection
//! (`llm_api_proxy::remote::selection::candidate_order_explained`) over real
//! registry [`Account`] values and a real [`LimitBook`] that records the
//! Anthropic unified limit headers of responses (`observe_headers`), the same
//! way the proxy host reads its limit telemetry. The local launcher's call
//! (`ah_credentials::select_assignments_with_repo_policy`, the entry point
//! `select_via_policy` of `ah-cli` calls) runs on the same candidates. The
//! fixtures are invented; `Account` values are in-memory and carry no
//! credential.
//!
//! The local launcher's own fallback for an every-account-at-the-cap launch
//! stays `PolicyFallbackMostRecentlyUsed` (`specs/Credentials-Management.md`),
//! which the proxy's `load_fallback` mirrors in kind only, so the parity check
//! covers the ranking both sites share: the scored selection.

use std::collections::HashSet;

use ah_credentials::remote_policy::{PortableRepoConstraint, PortableRepoLlmPolicy};
use ah_credentials::routing::ConfiguredAccount;
use ah_credentials::{
    Account, AccountCandidate, LiveSessionCounts, LoadFallbackDecider, OverdueBoostSettings,
    PolicyWeights, RotationState, candidates_with_live_counts, reset_ordering_decided,
    select_assignments_with_repo_policy,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::remote::selection::{
    LimitBook, OrderInputs, RankedAccount, SelectionReason, SelectionSettings,
    candidate_order_explained,
};

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

/// A recorded fleet: the registry accounts, the limit book that read their
/// weekly windows, and the live load.
struct Fleet {
    accounts: Vec<Account>,
    book: LimitBook,
    live: LiveSessionCounts,
    cap: u32,
}

impl Fleet {
    /// `(name, weekly reset in hours or None for no reading, percent used)`.
    fn record(accounts: &[(&str, Option<i64>, u32)], cap: u32) -> Self {
        let book = LimitBook::default();
        for (name, reset_in_hours, used_percent) in accounts {
            let Some(hours) = reset_in_hours else {
                continue;
            };
            let reset = (NOW_SECS + hours * HOUR).to_string();
            let utilization = format!("{:.2}", f64::from(*used_percent) / 100.0);
            let recorded = book.observe_headers(
                AgentSoftware::Claude,
                name,
                [
                    ("anthropic-ratelimit-unified-7d-status", "allowed"),
                    (
                        "anthropic-ratelimit-unified-7d-utilization",
                        utilization.as_str(),
                    ),
                    ("anthropic-ratelimit-unified-7d-reset", reset.as_str()),
                ],
                NOW_SECS * 1000,
            );
            assert!(
                !recorded.is_empty(),
                "the weekly headers of {name} were not read"
            );
        }
        Self {
            accounts: accounts
                .iter()
                .map(|(name, _, _)| Account::new((*name).to_string(), AgentSoftware::Claude))
                .collect(),
            book,
            live: LiveSessionCounts::new(),
            cap,
        }
    }

    fn load(mut self, name: &str, sessions: u32) -> Self {
        self.live.insert(name.to_string(), sessions);
        self
    }

    fn order(
        &self,
        policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> Vec<RankedAccount> {
        let weights = SelectionSettings {
            max_concurrent_per_account: self.cap,
            ..SelectionSettings::default()
        }
        .weights();
        let limited = HashSet::new();
        let snapshots = self.book.snapshots();
        let rotation = RotationState::default();
        candidate_order_explained(&OrderInputs {
            agent: AgentSoftware::Claude,
            accounts: &self.accounts,
            policy,
            default_account: None,
            session_affinity: None,
            session_affinity_live: false,
            native_session_affinity: None,
            forked_from_affinity: None,
            associated_account: None,
            exclude: &[],
            alternates_only: false,
            live: &self.live,
            limited: &limited,
            limits: &snapshots,
            weights: &weights,
            overdue: &OverdueBoostSettings::default(),
            rotation: &rotation,
            now: now(),
        })
        .expect("order")
    }

    /// What the local launcher's entry point picks on the same inputs, and
    /// its decision reason (did the reset ordering decide it).
    fn local_pick(
        &self,
        policy: &ah_credentials::config::EffectiveRepoLlmPolicy,
    ) -> Option<(String, bool)> {
        let weights = PolicyWeights {
            max_concurrent_per_account: self.cap,
            ..PolicyWeights::default()
        };
        let candidates: Vec<AccountCandidate> =
            candidates_with_live_counts(&self.accounts, &self.live, &self.book.snapshots());
        let rotation = RotationState::default();
        let picked = select_assignments_with_repo_policy(
            &candidates,
            1,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
            policy,
        )
        .expect("permitted")
        .into_iter()
        .next()
        .map(|assignment| assignment.account_name)?;
        let decided = reset_ordering_decided(
            &candidates,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
            Some(policy),
            &picked,
        );
        Some((picked, decided))
    }
}

fn names(order: &[RankedAccount]) -> Vec<&str> {
    order.iter().map(|ranked| ranked.name.as_str()).collect()
}

/// A policy permitting every account of `fleet`, preferring `preferred`.
fn policy(fleet: &Fleet, preferred: &[&str]) -> ah_credentials::config::EffectiveRepoLlmPolicy {
    PortableRepoLlmPolicy {
        repositories: vec![PortableRepoConstraint {
            id: "governed".into(),
            allowed_providers: None,
            account_sets: vec![fleet.accounts.iter().map(|a| a.name.clone()).collect()],
        }],
        preferred_accounts: preferred.iter().map(|name| (*name).to_string()).collect(),
    }
    .evaluate(&fleet.accounts.iter().map(ConfiguredAccount::from_account).collect::<Vec<_>>())
    .expect("permitted")
}

/// SEL-T-518, SEL-T-519 and SEL-T-520 (`MAS-AREQ7`, `MAS-CON1`, `MAS-INV7`,
/// `SEL-P-L22`):
///
/// * 518: with a cap of 1, the account with the earliest weekly reset leads;
///   when it is at the cap the next reset takes the session, and so on, so
///   load spills in reset order; the accounts at the cap are the load
///   fallback, in reset order too.
/// * 519: among the least-loaded accounts the load fallback breaks the tie by
///   preference tier, then earliest weekly reset, then name; an account with
///   no weekly reading ranks after the ones with a reset, a less-loaded
///   account still outranks a sooner reset, an account with no unspent quota
///   has no reset that counts, and the decision reason says when the reset
///   decided. The `selection_reason` stays `load_fallback`.
/// * 520: the local launcher's entry point and the proxy host's give the same
///   account on the same fixture, with and without a preference tier, and the
///   proxy's reason is `policy`.
///
/// Falsified by MUT-91 (the name before the weekly reset in the tie-break).
#[test]
fn test_load_fallback_ties_break_by_tier_then_reset_then_name() {
    // Invented fixture. Names run against reset order on purpose: `zed`
    // resets first, `amy` last, so a name-first order cannot pass.
    let fleet = |cap| {
        Fleet::record(
            &[
                ("zed", Some(3), 40),
                ("mid", Some(40), 10),
                ("amy", Some(100), 10),
            ],
            cap,
        )
    };

    // ---- SEL-T-518: spill in reset order ----
    let idle = fleet(1);
    let order = idle.order(None);
    assert_eq!(
        names(&order),
        ["zed", "mid", "amy"],
        "reset order when all are free"
    );
    assert!(order.iter().all(|ranked| ranked.reason == SelectionReason::Policy));

    let order = fleet(1).load("zed", 1).order(None);
    assert_eq!(
        names(&order)[..2],
        ["mid", "amy"],
        "zed at the cap: mid takes it"
    );
    assert_eq!(order[2].name, "zed");
    assert_eq!(order[2].reason, SelectionReason::LoadFallback);

    let order = fleet(1).load("zed", 1).load("mid", 1).order(None);
    assert_eq!(
        names(&order),
        ["amy", "zed", "mid"],
        "zed and mid at the cap: amy, then reset order"
    );
    assert_eq!(order[0].reason, SelectionReason::Policy);
    assert_eq!(order[1].reason, SelectionReason::LoadFallback);
    assert_eq!(order[1].decided_by, Some(LoadFallbackDecider::WeeklyReset));

    // ---- SEL-T-519: the tie-break of the load fallback ----
    // Every account at the cap with equal load: the weekly reset decides,
    // not the name; the reason stays `load_fallback` and says so.
    let full = || fleet(1).load("zed", 1).load("mid", 1).load("amy", 1);
    let order = full().order(None);
    assert_eq!(names(&order), ["zed", "mid", "amy"]);
    assert!(order.iter().all(|ranked| ranked.reason == SelectionReason::LoadFallback));
    assert_eq!(order[0].decided_by, Some(LoadFallbackDecider::WeeklyReset));

    // Less load beats an earlier reset: the reset only breaks ties.
    let order = fleet(2).load("zed", 3).load("mid", 3).load("amy", 2).order(None);
    assert_eq!(names(&order)[0], "amy");
    assert_eq!(order[0].decided_by, Some(LoadFallbackDecider::Load));

    // A configured preference tier ranks above the reset ordering.
    let preferred = full();
    let order = preferred.order(Some(&policy(&preferred, &["amy"])));
    assert_eq!(
        names(&order),
        ["amy", "zed", "mid"],
        "tier first, then reset"
    );
    assert_eq!(order[0].decided_by, Some(LoadFallbackDecider::Tier));

    // No weekly reading: ranks after the accounts with a reset, whatever
    // the name; two without one fall back to the name.
    let no_reading = Fleet::record(
        &[
            ("aaa", None, 0),
            ("bbb", None, 0),
            ("zed", Some(3), 40),
            ("mid", Some(40), 10),
        ],
        1,
    )
    .load("aaa", 1)
    .load("bbb", 1)
    .load("zed", 1)
    .load("mid", 1);
    let order = no_reading.order(None);
    assert_eq!(names(&order), ["zed", "mid", "aaa", "bbb"]);
    assert_eq!(order[2].decided_by, Some(LoadFallbackDecider::Name));

    // No unspent weekly quota (99 % used, under the floor): no reset counts,
    // so the account is neither favoured nor excluded.
    let spent = Fleet::record(&[("aaa", Some(1), 99), ("zed", Some(3), 40)], 1)
        .load("aaa", 1)
        .load("zed", 1);
    assert_eq!(names(&spent.order(None)), ["zed", "aaa"]);

    // The rank is a permutation: it adds and refuses nobody (MAS-INV28).
    let mut all = names(&full().order(None)).into_iter().map(str::to_string).collect::<Vec<_>>();
    all.sort();
    assert_eq!(all, ["amy", "mid", "zed"]);

    // ---- SEL-T-520: the same decision and reason from the local launcher and the host ----
    // `spent`: `zed` has used 95 % of its week and resets in 40 h, `amy` has
    // used 10 % and resets in 100 h. The other score terms prefer `amy` (far
    // more quota per hour left); the overdue boost lifts `zed`, the earlier
    // reset that still holds unspent quota, over it. Boost off, `amy` wins.
    let spent = || Fleet::record(&[("zed", Some(40), 95), ("amy", Some(100), 10)], 2);
    // `(fixture, configured preference, the account both sites bind, whether
    // the reset ordering decided it)`. In the `fleet` fixtures the other
    // terms already prefer the earliest reset, so the boost changes nothing
    // and decides nothing; a configured tier outranks the boost and decides
    // alone.
    for (fixture, preferred, expected, reset_decided) in [
        (fleet(1), None, "zed", false),
        (fleet(1).load("zed", 1), None, "mid", false),
        (fleet(1).load("zed", 1).load("mid", 1), None, "amy", false),
        (fleet(1), Some("amy"), "amy", false),
        (fleet(1).load("zed", 1), Some("mid"), "mid", false),
        (spent(), None, "zed", true),
        (spent(), Some("amy"), "amy", false),
        (spent().load("zed", 2), None, "amy", false),
    ] {
        let tokens: Vec<&str> = preferred.into_iter().collect();
        let permitted = policy(&fixture, &tokens);
        let proxy = fixture.order(Some(&permitted));
        let local = fixture.local_pick(&permitted);
        let context = format!("{preferred:?} {proxy:?}");
        assert_eq!(
            local,
            Some((expected.to_string(), reset_decided)),
            "local launcher: {context}"
        );
        assert_eq!(proxy[0].name, expected, "proxy host: {context}");
        assert_eq!(proxy[0].reason, SelectionReason::Policy, "{context}");
        assert_eq!(proxy[0].decided_by, None, "{context}");
        assert_eq!(proxy[0].reset_ordering_decided, reset_decided, "{context}");
    }
}
