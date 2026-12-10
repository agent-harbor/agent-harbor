// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account depletion policy (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Depletion policy (CLD-AREQ10)"): which account the launcher drains.
//!
//! [`choose_account`] is one pure function. Its rules, in order (CLD-AREQ10
//! as amended 2026-12-10, CLD-AREQ17):
//!
//! 1. **Usable**: a passing preflight no older than the maximum age, and not
//!    waiting on its limit ([`crate::usage::waiting_on_limit`]).
//! 2. **Under its cap**: fewer running sessions than the account's cap, so
//!    several accounts drain at once.
//! 3. **Fresh readings**: a usable account under its cap whose reading is
//!    missing, older than 15 minutes, lacks a window or has a window that
//!    rolled over makes the answer [`Decision::Refresh`]; a stale reading is
//!    never assumed.
//! 4. **Headroom**: both windows above the account's floor. An account
//!    **draining a grant** (it holds a banked reset that expires within the
//!    drain horizon) keeps a floor of 0: it is drained into its limit,
//!    where its reset can be claimed.
//! 5. **Order**: accounts draining a grant first, the soonest expiry
//!    first; then the soonest `seven_day.resetsAt`, then the lower
//!    `seven_day` utilization, then the lower `five_hour` utilization, then
//!    the label.

use std::cmp::Ordering;

use ah_domain_types::cloud_account::CloudAccountUsageRecord;

use crate::usage::{staleness, window_has_headroom};

/// What the policy knows of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountInput {
    /// The account label.
    pub account: String,
    /// It has a passing preflight no older than the maximum age.
    pub preflight_fresh_pass: bool,
    /// It is waiting on its limit.
    pub waiting_limit: bool,
    /// Its reading, if any.
    pub reading: Option<CloudAccountUsageRecord>,
    /// Its headroom floor.
    pub floor: f64,
    /// When its soonest banked reset expires (Unix milliseconds), when it
    /// holds one (the account-limits banked-expiry row, CLD-M10).
    pub grant_expires_at_ms: Option<i64>,
    /// Its sessions that are running now (not finished, archived, failed or
    /// waiting on a limit).
    pub running_sessions: u32,
    /// The most sessions it may run at once.
    pub max_running: u32,
}

/// The policy's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepletionPolicy {
    /// A banked reset expiring within this long puts its account first
    /// (`cloud.launch.drain-horizon`, default 24 hours).
    pub drain_horizon_ms: i64,
}

/// The default drain horizon: 24 hours.
pub const DEFAULT_DRAIN_HORIZON_MS: i64 = 24 * 3_600_000;
/// The default cap on an account's running sessions.
pub const DEFAULT_MAX_RUNNING_PER_ACCOUNT: u32 = 4;

impl Default for DepletionPolicy {
    fn default() -> Self {
        Self {
            drain_horizon_ms: DEFAULT_DRAIN_HORIZON_MS,
        }
    }
}

impl AccountInput {
    /// The expiry of the grant this account is draining at `now_ms`: its
    /// soonest banked reset, when it expires after `now_ms` and within the
    /// drain horizon.
    pub fn draining_grant(&self, now_ms: i64, policy: &DepletionPolicy) -> Option<i64> {
        self.grant_expires_at_ms
            .filter(|expires| *expires > now_ms && *expires - now_ms <= policy.drain_horizon_ms)
    }
}

/// Why an account was not chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Excluded {
    /// No passing preflight within the maximum age.
    NoFreshPreflight,
    /// Waiting on its limit.
    WaitingLimit,
    /// The named window is at or below the floor, or rejected.
    AtFloor(&'static str),
    /// It runs as many sessions as its cap allows.
    AtCap,
}

impl Excluded {
    /// One line naming the reason.
    pub fn describe(&self) -> String {
        match self {
            Self::NoFreshPreflight => "no passing preflight within the maximum age".to_owned(),
            Self::WaitingLimit => "waiting on its usage limit".to_owned(),
            Self::AtFloor(window) => format!("its {window} window is at the floor"),
            Self::AtCap => "it runs as many sessions as its cap allows".to_owned(),
        }
    }
}

/// The policy's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Drain this account.
    Chosen(String),
    /// Refresh these accounts' readings (sorted) and ask again.
    Refresh(Vec<String>),
    /// Every account excluded, each with why, sorted by label.
    NoneUsable(Vec<(String, Excluded)>),
}

/// The account to drain at `now_ms` (module docs).
pub fn choose_account(
    accounts: &[AccountInput],
    now_ms: i64,
    policy: &DepletionPolicy,
) -> Decision {
    let mut excluded = Vec::new();
    let mut usable = Vec::new();
    for input in accounts {
        if !input.preflight_fresh_pass {
            excluded.push((input.account.clone(), Excluded::NoFreshPreflight));
        } else if input.waiting_limit {
            excluded.push((input.account.clone(), Excluded::WaitingLimit));
        } else if input.running_sessions >= input.max_running {
            excluded.push((input.account.clone(), Excluded::AtCap));
        } else {
            usable.push(input);
        }
    }
    let mut stale: Vec<String> = usable
        .iter()
        .filter(|input| staleness(input.reading.as_ref(), now_ms).is_some())
        .map(|input| input.account.clone())
        .collect();
    if !stale.is_empty() {
        stale.sort();
        stale.dedup();
        return Decision::Refresh(stale);
    }
    let mut eligible = Vec::new();
    for input in usable {
        // Staleness is None, so the reading and its seven_day window exist;
        // an account without a five-hour cap has no five_hour window.
        let Some(reading) = &input.reading else {
            continue;
        };
        let Some(seven) = &reading.seven_day else {
            continue;
        };
        let draining = input.draining_grant(now_ms, policy);
        // An account draining a grant runs into its limit (CLD-AREQ17).
        let floor = if draining.is_some() { 0.0 } else { input.floor };
        let five = reading.five_hour.as_ref();
        if five.is_some_and(|five| !window_has_headroom(five, floor)) {
            excluded.push((input.account.clone(), Excluded::AtFloor("five_hour")));
        } else if !window_has_headroom(seven, floor) {
            excluded.push((input.account.clone(), Excluded::AtFloor("seven_day")));
        } else {
            eligible.push((input.account.as_str(), five, seven, draining));
        }
    }
    let best = eligible.into_iter().min_by(|a, b| {
        let reset = |w: &ah_domain_types::cloud_account::CloudUsageWindow| {
            w.resets_at_ms.unwrap_or(i64::MAX)
        };
        // Draining accounts first (`Some` before `None`), soonest expiry first.
        let drain = |d: Option<i64>| d.unwrap_or(i64::MAX);
        drain(a.3)
            .cmp(&drain(b.3))
            .then_with(|| reset(a.2).cmp(&reset(b.2)))
            .then_with(|| a.2.utilization.partial_cmp(&b.2.utilization).unwrap_or(Ordering::Equal))
            .then_with(|| {
                // No five-hour cap counts as an empty window.
                let five = |w: Option<&ah_domain_types::cloud_account::CloudUsageWindow>| {
                    w.map_or(0.0, |w| w.utilization)
                };
                five(a.1).partial_cmp(&five(b.1)).unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.0.cmp(b.0))
    });
    match best {
        Some((account, _, _, _)) => Decision::Chosen(account.to_owned()),
        None => {
            excluded.sort_by(|a, b| a.0.cmp(&b.0));
            Decision::NoneUsable(excluded)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::cloud_account::CloudUsageWindow;

    const NOW: i64 = 1_800_000_000_000;
    const HOUR: i64 = 3_600_000;

    /// An account with a fresh reading: (5h utilization, 7d utilization,
    /// hours until the 7d reset).
    fn acct(name: &str, five: f64, seven: f64, reset_h: i64) -> AccountInput {
        AccountInput {
            account: name.into(),
            preflight_fresh_pass: true,
            waiting_limit: false,
            reading: Some(CloudAccountUsageRecord {
                account: name.into(),
                host: "h".into(),
                observed_at_ms: NOW - 60_000,
                source: "session:session_x".into(),
                five_hour: Some(CloudUsageWindow {
                    utilization: five,
                    resets_at_ms: Some(NOW + 2 * HOUR),
                    status: "allowed".into(),
                }),
                seven_day: Some(CloudUsageWindow {
                    utilization: seven,
                    resets_at_ms: Some(NOW + reset_h * HOUR),
                    status: "allowed".into(),
                }),
            }),
            floor: 0.05,
            grant_expires_at_ms: None,
            running_sessions: 0,
            max_running: DEFAULT_MAX_RUNNING_PER_ACCOUNT,
        }
    }

    fn policy() -> DepletionPolicy {
        DepletionPolicy::default()
    }

    fn chosen(name: &str) -> Decision {
        Decision::Chosen(name.into())
    }

    /// The table of CLD-M3's `depletion_policy_table`: fixed utilization and
    /// reset inputs and the account each must choose.
    #[test]
    fn depletion_policy_table() {
        let stale = |mut a: AccountInput| {
            a.reading.as_mut().unwrap().observed_at_ms = NOW - 16 * 60_000;
            a
        };
        let rejected = |mut a: AccountInput| {
            a.reading.as_mut().unwrap().five_hour.as_mut().unwrap().status = "rejected".into();
            a
        };
        let no_preflight = |mut a: AccountInput| {
            a.preflight_fresh_pass = false;
            a
        };
        let waiting = |mut a: AccountInput| {
            a.waiting_limit = true;
            a
        };
        let unknown_reset = |mut a: AccountInput| {
            a.reading.as_mut().unwrap().seven_day.as_mut().unwrap().resets_at_ms = None;
            a
        };
        let cases: Vec<(&str, Vec<AccountInput>, Decision)> = vec![
            (
                "the soonest weekly reset wins",
                vec![acct("a", 0.1, 0.2, 100), acct("b", 0.1, 0.9, 10)],
                chosen("b"),
            ),
            (
                "a tie on the reset goes to the lower weekly utilization",
                vec![acct("a", 0.1, 0.6, 10), acct("b", 0.9, 0.4, 10)],
                chosen("b"),
            ),
            (
                "then the lower five-hour utilization",
                vec![acct("a", 0.3, 0.4, 10), acct("b", 0.2, 0.4, 10)],
                chosen("b"),
            ),
            (
                "then the label",
                vec![acct("b", 0.2, 0.4, 10), acct("a", 0.2, 0.4, 10)],
                chosen("a"),
            ),
            (
                "an account at the weekly floor is skipped for the next reset",
                vec![acct("a", 0.1, 0.95, 1), acct("b", 0.1, 0.5, 50)],
                chosen("b"),
            ),
            (
                "an account at the five-hour floor is skipped",
                vec![acct("a", 0.96, 0.1, 1), acct("b", 0.1, 0.5, 50)],
                chosen("b"),
            ),
            (
                "a rejected window is skipped",
                vec![rejected(acct("a", 0.1, 0.1, 1)), acct("b", 0.1, 0.5, 50)],
                chosen("b"),
            ),
            (
                "no fresh preflight is not usable",
                vec![
                    no_preflight(acct("a", 0.1, 0.1, 1)),
                    acct("b", 0.1, 0.5, 50),
                ],
                chosen("b"),
            ),
            (
                "waiting on the limit is not usable",
                vec![waiting(acct("a", 0.1, 0.1, 1)), acct("b", 0.1, 0.5, 50)],
                chosen("b"),
            ),
            (
                "a stale usable reading is refreshed, never assumed",
                vec![stale(acct("a", 0.1, 0.1, 1)), acct("b", 0.1, 0.5, 50)],
                Decision::Refresh(vec!["a".into()]),
            ),
            (
                "a stale reading of an unusable account needs no refresh",
                vec![
                    no_preflight(stale(acct("a", 0.1, 0.1, 1))),
                    acct("b", 0.1, 0.5, 50),
                ],
                chosen("b"),
            ),
            (
                "an unknown weekly reset sorts last",
                vec![
                    unknown_reset(acct("a", 0.1, 0.1, 1)),
                    acct("b", 0.1, 0.5, 50),
                ],
                chosen("b"),
            ),
            (
                "nothing usable names every reason",
                vec![
                    acct("b", 0.1, 0.99, 1),
                    no_preflight(acct("a", 0.1, 0.1, 1)),
                    waiting(acct("c", 0.1, 0.1, 1)),
                ],
                Decision::NoneUsable(vec![
                    ("a".into(), Excluded::NoFreshPreflight),
                    ("b".into(), Excluded::AtFloor("seven_day")),
                    ("c".into(), Excluded::WaitingLimit),
                ]),
            ),
            ("no account at all", vec![], Decision::NoneUsable(vec![])),
        ];
        for (name, inputs, want) in cases {
            assert_eq!(choose_account(&inputs, NOW, &policy()), want, "{name}");
            let mut reversed = inputs.clone();
            reversed.reverse();
            assert_eq!(
                choose_account(&reversed, NOW, &policy()),
                want,
                "{name} (input order reversed)"
            );
        }
    }

    #[test]
    fn a_per_account_floor_applies() {
        let mut a = acct("a", 0.1, 0.7, 1);
        a.floor = 0.3;
        assert_eq!(
            choose_account(&[a, acct("b", 0.1, 0.7, 5)], NOW, &policy()),
            chosen("b")
        );
    }

    /// CLD-M10 (`depletion_prefers_accounts_with_expiring_grants`): an
    /// account holding a banked reset that expires within the drain horizon
    /// is chosen before any other, the soonest expiry first, and is drained
    /// past the floor into its limit; a grant beyond the horizon, or already
    /// expired, changes nothing. Falsifying mutation: dropping the drain key
    /// from the order chooses `soon-weekly` (the soonest weekly reset) in
    /// the first case.
    #[test]
    fn depletion_prefers_accounts_with_expiring_grants() {
        let with_grant = |mut a: AccountInput, hours: i64| {
            a.grant_expires_at_ms = Some(NOW + hours * HOUR);
            a
        };
        let p = policy();
        // The soonest weekly reset loses to an expiring grant.
        let accounts = [
            acct("soon-weekly", 0.1, 0.2, 1),
            with_grant(acct("granted", 0.1, 0.2, 100), 20),
        ];
        assert_eq!(choose_account(&accounts, NOW, &p), chosen("granted"));
        // Of two expiring grants, the sooner.
        let accounts = [
            with_grant(acct("later", 0.1, 0.2, 100), 20),
            with_grant(acct("sooner", 0.1, 0.2, 150), 3),
        ];
        assert_eq!(choose_account(&accounts, NOW, &p), chosen("sooner"));
        // A draining account runs past the floor into its limit…
        let accounts = [
            with_grant(acct("granted", 0.1, 0.98, 100), 5),
            acct("other", 0.1, 0.2, 1),
        ];
        assert_eq!(choose_account(&accounts, NOW, &p), chosen("granted"));
        // …but not past a rejected window (it is at its limit: claim time).
        let mut rejected = with_grant(acct("granted", 0.1, 1.0, 100), 5);
        rejected.reading.as_mut().unwrap().seven_day.as_mut().unwrap().status = "rejected".into();
        assert_eq!(
            choose_account(&[rejected, acct("other", 0.1, 0.2, 1)], NOW, &p),
            chosen("other")
        );
        // Negative controls: beyond the horizon, or expired, is no grant.
        for hours in [25, -1] {
            let accounts = [
                acct("soon-weekly", 0.1, 0.2, 1),
                with_grant(acct("granted", 0.1, 0.2, 100), hours),
            ];
            assert_eq!(
                choose_account(&accounts, NOW, &p),
                chosen("soon-weekly"),
                "grant {hours}h away"
            );
        }
        // Not draining, the floor holds as before.
        assert_eq!(
            choose_account(
                &[
                    with_grant(acct("granted", 0.1, 0.98, 100), 30),
                    acct("other", 0.1, 0.2, 1)
                ],
                NOW,
                &p
            ),
            chosen("other")
        );
        // The horizon is configurable.
        let wide = DepletionPolicy {
            drain_horizon_ms: 48 * HOUR,
        };
        let accounts = [
            acct("soon-weekly", 0.1, 0.2, 1),
            with_grant(acct("granted", 0.1, 0.2, 100), 30),
        ];
        assert_eq!(choose_account(&accounts, NOW, &wide), chosen("granted"));
    }

    /// CLD-M10 (`several_accounts_drain_at_once_under_the_per_account_cap`):
    /// launching one session after another, each counted as running on the
    /// account the policy chose, fills the expiring-grant accounts first and
    /// spreads the work over several accounts, none above its cap; with every
    /// account at its cap the answer names the cap. Falsifying mutation:
    /// ignoring `running_sessions` puts all ten sessions on `granted-a`.
    #[test]
    fn several_accounts_drain_at_once_under_the_per_account_cap() {
        let mut accounts = vec![
            acct("plain", 0.1, 0.2, 1),
            AccountInput {
                grant_expires_at_ms: Some(NOW + 2 * HOUR),
                max_running: 3,
                ..acct("granted-a", 0.1, 0.2, 100)
            },
            AccountInput {
                grant_expires_at_ms: Some(NOW + 10 * HOUR),
                max_running: 2,
                ..acct("granted-b", 0.1, 0.2, 100)
            },
        ];
        accounts[0].max_running = 4;
        let mut order = Vec::new();
        for _ in 0..9 {
            let Decision::Chosen(label) = choose_account(&accounts, NOW, &policy()) else {
                panic!("an account has room");
            };
            let account = accounts.iter_mut().find(|a| a.account == label).unwrap();
            account.running_sessions += 1;
            order.push(label);
        }
        assert_eq!(
            order,
            [
                "granted-a",
                "granted-a",
                "granted-a",
                "granted-b",
                "granted-b",
                "plain",
                "plain",
                "plain",
                "plain"
            ]
        );
        for account in &accounts {
            assert_eq!(
                account.running_sessions, account.max_running,
                "{}",
                account.account
            );
        }
        assert_eq!(
            choose_account(&accounts, NOW, &policy()),
            Decision::NoneUsable(vec![
                ("granted-a".into(), Excluded::AtCap),
                ("granted-b".into(), Excluded::AtCap),
                ("plain".into(), Excluded::AtCap),
            ])
        );
        // A capped account with a stale reading asks no refresh.
        let mut capped = acct("capped", 0.1, 0.2, 1);
        capped.reading.as_mut().unwrap().observed_at_ms = NOW - 20 * 60_000;
        capped.running_sessions = capped.max_running;
        assert_eq!(
            choose_account(&[capped, acct("b", 0.1, 0.2, 50)], NOW, &policy()),
            chosen("b")
        );
    }

    #[test]
    fn an_account_without_a_five_hour_cap_is_usable() {
        // CLD-M6 (live, 2026-12-10): no five_hour window is no five-hour cap.
        let mut a = acct("a", 0.1, 0.2, 10);
        a.reading.as_mut().unwrap().five_hour = None;
        assert_eq!(
            choose_account(&[a], NOW, &policy()),
            Decision::Chosen("a".into())
        );
    }
}
