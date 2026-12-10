// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account depletion policy (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Depletion policy (CLD-AREQ10)"): which account the launcher drains.
//!
//! [`choose_account`] is one pure function. Its rules, in order:
//!
//! 1. **Usable**: a passing preflight no older than the maximum age, and not
//!    waiting on its limit ([`crate::usage::waiting_on_limit`]).
//! 2. **Fresh readings**: a usable account whose reading is missing, older
//!    than 15 minutes, lacks a window or has a window that rolled over makes
//!    the answer [`Decision::Refresh`]; a stale reading is never assumed.
//! 3. **Headroom**: both windows above the account's floor.
//! 4. **Order**: the soonest `seven_day.resetsAt`, then the lower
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
}

impl Excluded {
    /// One line naming the reason.
    pub fn describe(&self) -> String {
        match self {
            Self::NoFreshPreflight => "no passing preflight within the maximum age".to_owned(),
            Self::WaitingLimit => "waiting on its usage limit".to_owned(),
            Self::AtFloor(window) => format!("its {window} window is at the floor"),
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
pub fn choose_account(accounts: &[AccountInput], now_ms: i64) -> Decision {
    let mut excluded = Vec::new();
    let mut usable = Vec::new();
    for input in accounts {
        if !input.preflight_fresh_pass {
            excluded.push((input.account.clone(), Excluded::NoFreshPreflight));
        } else if input.waiting_limit {
            excluded.push((input.account.clone(), Excluded::WaitingLimit));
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
        let five = reading.five_hour.as_ref();
        if five.is_some_and(|five| !window_has_headroom(five, input.floor)) {
            excluded.push((input.account.clone(), Excluded::AtFloor("five_hour")));
        } else if !window_has_headroom(seven, input.floor) {
            excluded.push((input.account.clone(), Excluded::AtFloor("seven_day")));
        } else {
            eligible.push((input.account.as_str(), five, seven));
        }
    }
    let best = eligible.into_iter().min_by(|a, b| {
        let reset = |w: &ah_domain_types::cloud_account::CloudUsageWindow| {
            w.resets_at_ms.unwrap_or(i64::MAX)
        };
        reset(a.2)
            .cmp(&reset(b.2))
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
        Some((account, _, _)) => Decision::Chosen(account.to_owned()),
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
        }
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
            assert_eq!(choose_account(&inputs, NOW), want, "{name}");
            let mut reversed = inputs.clone();
            reversed.reverse();
            assert_eq!(
                choose_account(&reversed, NOW),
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
            choose_account(&[a, acct("b", 0.1, 0.7, 5)], NOW),
            chosen("b")
        );
    }

    #[test]
    fn an_account_without_a_five_hour_cap_is_usable() {
        // CLD-M6 (live, 2026-12-10): no five_hour window is no five-hour cap.
        let mut a = acct("a", 0.1, 0.2, 10);
        a.reading.as_mut().unwrap().five_hour = None;
        assert_eq!(choose_account(&[a], NOW), Decision::Chosen("a".into()));
    }
}
