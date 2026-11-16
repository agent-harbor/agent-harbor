// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unspent Limits Loss at the window rollover (milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`; LOSS-T-1..5 and
//! LOSS-T-14 of `specs/Loss-Metrics.md`).
//!
//! **No mocks.** The detector is a pure function, so the tests run the real
//! one over a recorded-shape fixture: `tests/fixtures/loss/limit-history-rollover.json`
//! holds synthetic histories (invented account names) in the shape of the hub's
//! history route (`AccountLimitHistory`, milestone AL18), one entry per window
//! kind of one account, each ending at the same reset instant and followed by
//! the first readings of the next window (the trap of LOSS-MUT-1). The only
//! test doubles are the injected inputs the library defines for exactly this:
//! `FixedClock` (the fake clock) and a `StandingSource` fixture (the real
//! source, MRP16, does not exist yet).
//!
//! **Vacuity guards.** Each test first asserts the fixture produces every
//! outcome it later asserts on, so an assertion cannot pass because nothing was
//! there to check.

use std::collections::BTreeMap;

use ah_credentials::unspent_loss::{
    AccountStanding, Clock, EndedWindow, FaultSpan, FixedClock, LimitObservation, LossLedger,
    LossTotals, NoStandingSource, Outcome, StandingSource, WindowClass, WindowHistory,
    detect_windows, last_ended_window,
};
use ah_rest_api_contract::AccountLimitHistory;
use serde::Deserialize;

const FIXTURE: &str = include_str!("fixtures/loss/limit-history-rollover.json");
const HOUR_MS: i64 = 3_600_000;

#[derive(Deserialize)]
struct Fixture {
    reset_ms: i64,
    now_ms: i64,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    history: AccountLimitHistory,
    #[serde(default)]
    claims_ms: Vec<i64>,
    #[serde(default)]
    faults: Vec<[i64; 2]>,
}

impl Entry {
    fn window_history(&self) -> WindowHistory {
        let mut history = WindowHistory::from_hub_history(&self.history).expect("account id");
        history.claims_ms = self.claims_ms.clone();
        history.faults = self
            .faults
            .iter()
            .map(|[from_ms, until_ms]| FaultSpan {
                from_ms: *from_ms,
                until_ms: *until_ms,
            })
            .collect();
        history
    }
}

/// Parses the fixture afresh: a "restart" reads the stored history again.
fn fixture() -> Fixture {
    serde_json::from_str(FIXTURE).expect("the fixture parses")
}

fn histories(fixture: &Fixture) -> Vec<WindowHistory> {
    fixture.entries.iter().map(Entry::window_history).collect()
}

/// The ended windows of every history at `now_ms`.
fn ended_at(
    histories: &[WindowHistory],
    standing: &dyn StandingSource,
    now_ms: i64,
) -> Vec<EndedWindow> {
    let clock = FixedClock::new(now_ms);
    histories
        .iter()
        .flat_map(|history| detect_windows(history, standing, &clock).expect("valid history"))
        .collect()
}

fn find<'a>(
    windows: &'a [EndedWindow],
    account: &str,
    window: WindowClass,
) -> Vec<&'a EndedWindow> {
    windows.iter().filter(|w| w.account == account && w.window == window).collect()
}

fn only<'a>(windows: &'a [EndedWindow], account: &str, window: WindowClass) -> &'a EndedWindow {
    let found = find(windows, account, window);
    assert_eq!(
        found.len(),
        1,
        "{account} {window:?} must end exactly once: {found:?}"
    );
    found[0]
}

/// The standing fixture (the real source is the Model-Access plan's MRP16).
struct FixtureStanding(BTreeMap<&'static str, AccountStanding>);

impl StandingSource for FixtureStanding {
    fn standing_at(&self, _agent: &str, account: &str, _at_ms: i64) -> Option<AccountStanding> {
        self.0.get(account).copied()
    }
}

fn standing_fixture() -> FixtureStanding {
    FixtureStanding(BTreeMap::from([
        ("acct-active", AccountStanding::Active),
        ("acct-suspended", AccountStanding::Suspended),
        ("acct-payment-expired", AccountStanding::PaymentExpired),
        ("acct-disabled", AccountStanding::Disabled),
    ]))
}

/// A counter never decreases between two readings of it.
fn assert_never_decreases(before: &LossTotals, after: &LossTotals) {
    for (agent, account, window, cause, value) in before.ratio_series() {
        let now = after
            .ratio_series()
            .find(|s| (s.0, s.1, s.2, s.3) == (agent, account, window, cause))
            .map(|s| s.4);
        assert!(
            now.is_some_and(|now| now >= value),
            "the loss counter {account}/{window}/{cause} fell from {value} to {now:?}"
        );
    }
    for (agent, account, window, outcome, count) in before.ended_series() {
        let now = after
            .ended_series()
            .find(|s| (s.0, s.1, s.2, s.3) == (agent, account, window, outcome))
            .map(|s| s.4);
        assert!(
            now.is_some_and(|now| now >= count),
            "the windows-ended counter {account}/{window}/{outcome} fell from {count} to {now:?}"
        );
    }
}

#[test]
fn test_window_rollover_reports_the_unspent_share_once() {
    let fixture = fixture();
    let all = histories(&fixture);
    let (reset, now) = (fixture.reset_ms, fixture.now_ms);
    let ended = ended_at(&all, &NoStandingSource, now);

    // Vacuity guard: the fixture has a window of every outcome, so each
    // assertion below can fail.
    for outcome in Outcome::ALL {
        assert!(
            ended.iter().any(|w| w.outcome == outcome),
            "the fixture has no window that ends as {outcome:?}"
        );
    }

    // LOSS-T-1: u_end 0.62 at the reset, never limited: one loss of 0.38.
    let loss = only(&ended, "acct-loss", WindowClass::Weekly);
    assert_eq!(loss.outcome, Outcome::Loss);
    assert!((loss.u_end.expect("u_end") - 0.62).abs() < 1e-9, "{loss:?}");
    assert!(
        (loss.unspent.expect("unspent") - 0.38).abs() < 1e-9,
        "{loss:?}"
    );
    assert_eq!(loss.ended_at_ms, reset);
    assert!(!loss.claimed);
    // The 5-hour window of the same account is its own window and series.
    let five = only(&ended, "acct-loss", WindowClass::Rolling5h);
    assert_eq!(five.outcome, Outcome::Loss);
    assert!(
        (five.unspent.expect("unspent") - 0.20).abs() < 1e-9,
        "{five:?}"
    );

    let totals = LossTotals::from_windows(&ended);
    assert!(
        (totals.ratio("claude", "acct-loss", WindowClass::Weekly, "expired") - 0.38).abs() < 1e-9
    );
    assert!(
        (totals.ratio("claude", "acct-loss", WindowClass::Rolling5h, "expired") - 0.20).abs()
            < 1e-9
    );
    assert_eq!(
        totals.ended("claude", "acct-loss", WindowClass::Weekly, Outcome::Loss),
        1
    );

    // LOSS-T-2: a limited window, and u_end 0.97 (under the 5% threshold),
    // each report their own outcome and no loss.
    let limited = only(&ended, "acct-limited", WindowClass::Weekly);
    assert_eq!(limited.outcome, Outcome::Limited);
    let under = only(&ended, "acct-under", WindowClass::Weekly);
    assert_eq!(under.outcome, Outcome::Spent);
    assert!(
        (under.unspent.expect("unspent") - 0.03).abs() < 1e-9,
        "{under:?}"
    );
    for account in ["acct-limited", "acct-under"] {
        assert_eq!(
            totals.ratio("claude", account, WindowClass::Weekly, "expired"),
            0.0
        );
    }

    // LOSS-T-3: no reading in the last six hours: unknown, never a loss.
    let stale = only(&ended, "acct-stale", WindowClass::Weekly);
    assert_eq!(stale.outcome, Outcome::Unknown);
    assert_eq!(stale.unspent, None, "an unknown window invents no share");
    assert_eq!(
        totals.ratio("claude", "acct-stale", WindowClass::Weekly, "expired"),
        0.0
    );
    assert_eq!(
        totals.ended(
            "claude",
            "acct-stale",
            WindowClass::Weekly,
            Outcome::Unknown
        ),
        1
    );

    // LOSS-T-5: a claim ended the window early: cause claimed, no loss.
    let claimed = only(&ended, "acct-claimed", WindowClass::Weekly);
    assert!(claimed.claimed, "{claimed:?}");
    assert_ne!(claimed.outcome, Outcome::Loss, "{claimed:?}");
    assert!(
        claimed.ended_at_ms < reset,
        "a claim ends the window before its reset"
    );
    assert_eq!(
        totals.ratio("claude", "acct-claimed", WindowClass::Weekly, "expired"),
        0.0
    );
    assert!(
        (totals.ratio("claude", "acct-claimed", WindowClass::Weekly, "claimed") - 0.50).abs()
            < 1e-9
    );

    // "Once": the next windows are still open at `now`, nothing is counted
    // twice, and asking again later (while they run) changes nothing.
    assert_eq!(
        ended
            .iter()
            .filter(|w| w.account == "acct-loss" && w.window == WindowClass::Weekly)
            .count(),
        1
    );
    // (The next 5-hour window resets at +5 h, so "later" stays inside it.)
    let later = ended_at(&all, &NoStandingSource, now + 3 * HOUR_MS);
    assert_eq!(later, ended, "a later scrape reports the same windows");
    // Before the reset nothing has ended for the account (still open).
    let before = ended_at(&all, &NoStandingSource, reset - 5 * 60_000);
    assert!(find(&before, "acct-loss", WindowClass::Weekly).is_empty());
    assert!(find(&before, "acct-loss", WindowClass::Rolling5h).is_empty());

    // The fixture's newest window per account, as `ah credentials status`
    // shows it.
    let clock = FixedClock::new(now);
    let loss_history = all
        .iter()
        .find(|h| h.account == "acct-loss" && h.window == WindowClass::Weekly)
        .expect("fixture history");
    let last = last_ended_window(loss_history, &NoStandingSource, &clock)
        .expect("valid")
        .expect("ended");
    assert_eq!(last.outcome, Outcome::Loss);

    totals_survive_a_restart_and_never_decrease(&fixture);
}

/// LOSS-T-4 and the monotonic counter of LOSS-T-5: part of
/// `test_window_rollover_reports_the_unspent_share_once`.
fn totals_survive_a_restart_and_never_decrease(fixture: &Fixture) {
    let (reset, now) = (fixture.reset_ms, fixture.now_ms);

    // Process A runs through the rollover: it is scraped before the reset,
    // just after it and an hour later. The ledger keeps what it exported.
    let ledger_a = LossLedger::default();
    let mut previous = LossTotals::default();
    let mut totals_a = LossTotals::default();
    for at in [reset - 30 * 60_000, reset + 10_000, now] {
        let recomputed =
            LossTotals::from_windows(&ended_at(&histories(fixture), &NoStandingSource, at));
        totals_a = ledger_a.absorb(&recomputed);
        assert_never_decreases(&previous, &totals_a);
        previous = totals_a.clone();
    }
    assert!(
        totals_a.series_count() > 0,
        "vacuity guard: totals are not empty"
    );
    assert!(totals_a.ratio("claude", "acct-loss", WindowClass::Weekly, "expired") > 0.37);

    // LOSS-T-4: the proxy restarts between the last reading and the reset (a
    // fresh process, a fresh ledger, the history read again from the stored
    // rows) and is first scraped after the reset: the same totals.
    let ledger_b = LossLedger::default();
    let reread = self::fixture();
    let totals_b = ledger_b.absorb(&LossTotals::from_windows(&ended_at(
        &histories(&reread),
        &NoStandingSource,
        now,
    )));
    assert_eq!(totals_b, totals_a, "a restart recomputes the same totals");

    // The hub prunes old rows (AL18): a recomputation over a history that no
    // longer holds the ended windows must not lower an exported counter.
    let mut pruned = histories(fixture);
    for history in &mut pruned {
        history.readings.clear();
    }
    let after_prune = ledger_a.absorb(&LossTotals::from_windows(&ended_at(
        &pruned,
        &NoStandingSource,
        now,
    )));
    assert_never_decreases(&totals_a, &after_prune);
    assert_eq!(after_prune, totals_a);
}

#[test]
fn test_an_unreachable_account_window_is_not_a_loss() {
    let fixture = fixture();
    let all = histories(&fixture);
    let now = fixture.now_ms;
    let standing = standing_fixture();
    let ended = ended_at(&all, &standing, now);

    // Vacuity guard: the same window (identical readings) exists for an
    // active and for three non-active accounts, so a difference in outcome can
    // only come from the standing.
    let readings_of = |account: &str| -> Vec<LimitObservation> {
        all.iter()
            .find(|h| h.account == account && h.window == WindowClass::Weekly)
            .map(|h| h.readings.clone())
            .unwrap_or_default()
    };
    let active_readings = readings_of("acct-active");
    assert!(!active_readings.is_empty());
    for account in ["acct-suspended", "acct-payment-expired", "acct-disabled"] {
        assert_eq!(
            readings_of(account),
            active_readings,
            "{account} must be the same window"
        );
    }

    // LOSS-T-14: the active account's window (0.60 unspent, never limited) is
    // a loss ...
    let active = only(&ended, "acct-active", WindowClass::Weekly);
    assert_eq!(active.outcome, Outcome::Loss);
    assert!(
        (active.unspent.expect("unspent") - 0.60).abs() < 1e-9,
        "{active:?}"
    );
    // ... the same window of a suspended, payment-expired or disabled account
    // is unreachable with the standing as cause, and adds nothing to the loss
    // counter.
    let totals = LossTotals::from_windows(&ended);
    for (account, cause) in [
        ("acct-suspended", AccountStanding::Suspended),
        ("acct-payment-expired", AccountStanding::PaymentExpired),
        ("acct-disabled", AccountStanding::Disabled),
    ] {
        let window = only(&ended, account, WindowClass::Weekly);
        assert_eq!(
            window.outcome,
            Outcome::Unreachable,
            "{account}: {window:?}"
        );
        assert_eq!(window.standing, Some(cause));
        assert_eq!(
            window.unspent, None,
            "an unreachable window reports no unspent share"
        );
        assert_eq!(
            totals.ratio("claude", account, WindowClass::Weekly, "expired"),
            0.0
        );
        assert_eq!(
            totals.ratio("claude", account, WindowClass::Weekly, "claimed"),
            0.0
        );
        assert_eq!(
            totals.ended("claude", account, WindowClass::Weekly, Outcome::Unreachable),
            1
        );
        assert_eq!(
            totals.ended("claude", account, WindowClass::Weekly, Outcome::Loss),
            0
        );
    }
    assert!(
        (totals.ratio("claude", "acct-active", WindowClass::Weekly, "expired") - 0.60).abs() < 1e-9
    );

    // With no standing source, an observed account fault (a 403
    // account-suspended, second channel confirmed) holding the account back at
    // the rollover gives the same result ...
    let without = ended_at(&all, &NoStandingSource, now);
    let faulted = only(&without, "acct-fault", WindowClass::Weekly);
    assert_eq!(faulted.outcome, Outcome::Unreachable, "{faulted:?}");
    assert_eq!(faulted.standing, Some(AccountStanding::Suspended));
    let without_totals = LossTotals::from_windows(&without);
    assert_eq!(
        without_totals.ratio("claude", "acct-fault", WindowClass::Weekly, "expired"),
        0.0
    );
    // ... and without a fault the same window is a loss.
    assert_eq!(
        only(&without, "acct-active", WindowClass::Weekly).outcome,
        Outcome::Loss
    );

    // A fault that ended before the rollover does not make the window
    // unreachable (the account was reachable at the reset).
    let mut recovered = all.clone();
    for history in recovered.iter_mut().filter(|h| h.account == "acct-fault") {
        history.faults = vec![FaultSpan {
            from_ms: fixture.reset_ms - 12 * HOUR_MS,
            until_ms: fixture.reset_ms - HOUR_MS,
        }];
    }
    let recovered = ended_at(&recovered, &NoStandingSource, now);
    assert_eq!(
        only(&recovered, "acct-fault", WindowClass::Weekly).outcome,
        Outcome::Loss
    );

    // The standing source, when there is one, is authoritative: a good
    // standing outweighs the fault spans.
    let good = FixtureStanding(BTreeMap::from([("acct-fault", AccountStanding::Active)]));
    let with_good = ended_at(&all, &good, now);
    assert_eq!(
        only(&with_good, "acct-fault", WindowClass::Weekly).outcome,
        Outcome::Loss
    );
}

#[test]
fn test_malformed_readings_are_errors_not_panics() {
    let mut history = WindowHistory::new("claude", "acct-bad", WindowClass::Weekly);
    history.readings.push(LimitObservation {
        at_ms: 1_000,
        used_ratio: Some(f64::NAN),
        reset_at_ms: Some(5_000),
        limited: false,
    });
    let clock = FixedClock::new(10_000);
    assert!(detect_windows(&history, &NoStandingSource, &clock).is_err());
    history.readings[0].used_ratio = Some(-0.1);
    assert!(detect_windows(&history, &NoStandingSource, &clock).is_err());
    assert_eq!(clock.now_ms(), 10_000);

    let bad_id = AccountLimitHistory {
        now_ms: 0,
        account_id: "no-agent-separator".to_string(),
        window_kind: "weekly".to_string(),
        scope: String::new(),
        limit: 1,
        truncated: false,
        rows: Vec::new(),
        view: None,
    };
    assert!(WindowHistory::from_hub_history(&bad_id).is_err());
}

/// LOSS-T-3 / LOSS-INV1, stated apart from the fixture so the assertion itself
/// (not only the fixture's vacuity guard) fails when an unknown window is
/// counted as a loss (LOSS-MUT-2): a reading 6 h before the reset counts, one
/// a millisecond older does not, and the stale one adds nothing to any loss
/// counter.
#[test]
fn test_a_window_without_a_reading_in_its_last_six_hours_is_unknown_not_a_loss() {
    let reset_ms = 1_000_000_000_i64;
    let history_with_last_reading_at = |at_ms: i64| {
        let mut history = WindowHistory::new("claude", "acct-edge", WindowClass::Weekly);
        for (offset_ms, used) in [(2 * 24 * HOUR_MS, 0.2), (0, 0.7)] {
            history.readings.push(LimitObservation {
                at_ms: at_ms - offset_ms,
                used_ratio: Some(used),
                reset_at_ms: Some(reset_ms),
                limited: false,
            });
        }
        history
    };
    let clock = FixedClock::new(reset_ms + HOUR_MS);
    let totals_of = |history: &WindowHistory| {
        let ended = detect_windows(history, &NoStandingSource, &clock).expect("valid");
        assert_eq!(ended.len(), 1, "{ended:?}");
        (ended[0].clone(), LossTotals::from_windows(&ended))
    };

    // Exactly six hours before the reset is still a reading of the last six
    // hours: a loss of 0.30.
    let (fresh, fresh_totals) = totals_of(&history_with_last_reading_at(reset_ms - 6 * HOUR_MS));
    assert_eq!(fresh.outcome, Outcome::Loss, "{fresh:?}");
    assert!(
        (fresh_totals.ratio("claude", "acct-edge", WindowClass::Weekly, "expired") - 0.30).abs()
            < 1e-9
    );

    // A millisecond older: unknown, no share, and nothing in the loss counter
    // or in the loss outcome (LOSS-INV1).
    let (stale, stale_totals) =
        totals_of(&history_with_last_reading_at(reset_ms - 6 * HOUR_MS - 1));
    assert_eq!(stale.outcome, Outcome::Unknown, "{stale:?}");
    assert_eq!(stale.unspent, None);
    assert_eq!(stale.u_end, None);
    assert_eq!(
        stale_totals.ratio("claude", "acct-edge", WindowClass::Weekly, "expired"),
        0.0
    );
    assert_eq!(
        stale_totals.ended("claude", "acct-edge", WindowClass::Weekly, Outcome::Loss),
        0
    );
    assert_eq!(
        stale_totals.ended("claude", "acct-edge", WindowClass::Weekly, Outcome::Unknown),
        1
    );

    // No reading at all is unknown too.
    let mut empty = history_with_last_reading_at(reset_ms - HOUR_MS);
    empty.readings.iter_mut().for_each(|reading| reading.used_ratio = None);
    let (none, _) = totals_of(&empty);
    assert_eq!(none.outcome, Outcome::Unknown, "{none:?}");
}

#[test]
fn test_a_window_at_the_threshold_is_not_a_loss() {
    // LD-1: the threshold is "more than 5% unspent"; 95% used is exactly 5%.
    let mut history = WindowHistory::new("claude", "acct-edge", WindowClass::Weekly);
    for (at_ms, used) in [(1_000, 0.95), (2_000, 0.95)] {
        history.readings.push(LimitObservation {
            at_ms,
            used_ratio: Some(used),
            reset_at_ms: Some(10_000),
            limited: false,
        });
    }
    let clock = FixedClock::new(20_000);
    let ended = detect_windows(&history, &NoStandingSource, &clock).expect("valid");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].outcome, Outcome::Spent, "{:?}", ended[0]);
    // A reading above the limit has no negative unspent share.
    history.readings[1].used_ratio = Some(1.3);
    history.readings[0].used_ratio = Some(1.3);
    let ended = detect_windows(&history, &NoStandingSource, &clock).expect("valid");
    assert_eq!(ended[0].unspent, Some(0.0));
}
