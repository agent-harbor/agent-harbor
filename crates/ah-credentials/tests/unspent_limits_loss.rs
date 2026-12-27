// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unspent Limits Loss at the window rollover (milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`; LOSS-T-1..5 and
//! LOSS-T-14 of `specs/Loss-Metrics.md`), and how a weekly window ends and what
//! it counts as (milestone LSM9; LOSS-T-26..31 and LOSS-T-33, the detector's
//! half of the last three).
//!
//! **No mocks.** The detector is a pure function, so the tests run the real
//! one over a recorded-shape fixture: `tests/fixtures/loss/limit-history-rollover.json`
//! holds synthetic histories (invented account names) in the shape of the hub's
//! history route (`AccountLimitHistory`, milestone AL18), one entry per window
//! kind of one account, each ending at the same reset instant and followed by
//! the first readings of the next window (the trap of LOSS-MUT-1). The LSM9
//! tests build their histories in code, in the same shape. The only
//! test doubles are the injected inputs the library defines for exactly this:
//! `FixedClock` (the fake clock) and a `StandingSource` fixture, which answers
//! `active` too, as the real `RecordedStandings` never does; that one has its
//! own test here.
//!
//! **Vacuity guards.** Each test first asserts the fixture produces every
//! outcome it later asserts on, so an assertion cannot pass because nothing was
//! there to check.

use std::collections::{BTreeMap, BTreeSet};

use ah_credentials::AccountStanding;
use ah_credentials::test_utils::TestLog;
use ah_credentials::unspent_loss::{
    Clock, EndedWindow, FaultSpan, FixedClock, LimitObservation, LossLedger, LossTotals,
    MAX_UNREAD_WEEKS, NoStandingSource, Outcome, READING_FRESHNESS_MS, RESET_TOLERANCE_MS,
    RecordedStandings, StandingSource, StandingState, WindowClass, WindowHistory, detect_windows,
    last_ended_window,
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

/// The standing fixture: an authoritative source with one fixed answer per
/// account.
struct FixtureStanding(BTreeMap<&'static str, StandingState>);

impl StandingSource for FixtureStanding {
    fn standing_at(&self, _agent: &str, account: &str, _at_ms: i64) -> Option<StandingState> {
        self.0.get(account).copied()
    }
}

fn standing_fixture() -> FixtureStanding {
    FixtureStanding(BTreeMap::from([
        ("acct-active", StandingState::Active),
        ("acct-suspended", StandingState::Suspended),
        ("acct-payment-expired", StandingState::PaymentExpired),
        ("acct-disabled", StandingState::Disabled),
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

/// `ledger`'s totals after it took `ended`, in a process older than them all.
fn count(ledger: &LossLedger, ended: &[EndedWindow]) -> LossTotals {
    for window in ended {
        ledger.absorb(window.window.label(), [window], 0);
    }
    ledger.totals()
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
        totals_a = count(
            &ledger_a,
            &ended_at(&histories(fixture), &NoStandingSource, at),
        );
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
    let totals_b = count(
        &ledger_b,
        &ended_at(&histories(&reread), &NoStandingSource, now),
    );
    assert_eq!(totals_b, totals_a, "a restart recomputes the same totals");

    // The hub prunes old rows (AL18): a recomputation over a history that no
    // longer holds the ended windows must not lower an exported counter.
    let mut pruned = histories(fixture);
    for history in &mut pruned {
        history.readings.clear();
    }
    let after_prune = count(&ledger_a, &ended_at(&pruned, &NoStandingSource, now));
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
        ("acct-suspended", StandingState::Suspended),
        ("acct-payment-expired", StandingState::PaymentExpired),
        ("acct-disabled", StandingState::Disabled),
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
    assert_eq!(faulted.standing, Some(StandingState::Suspended));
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
    let good = FixtureStanding(BTreeMap::from([("acct-fault", StandingState::Active)]));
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

// ----- LSM9: how a weekly window ends and what it counts as -----
//
// Each history below is built in the hub's shape around one announced reset,
// `RESET`, an arbitrary instant.

const RESET: i64 = 1_794_837_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const WEEK_MS: i64 = 7 * DAY_MS;

/// A reading with a utilization, not limited.
fn reading(at_ms: i64, used: f64, reset_ms: i64) -> LimitObservation {
    LimitObservation {
        at_ms,
        used_ratio: Some(used),
        reset_at_ms: Some(reset_ms),
        limited: false,
    }
}

/// The history of one window kind of `claude:acct-a`.
fn history_of(window: WindowClass, readings: &[LimitObservation]) -> WindowHistory {
    let mut history = WindowHistory::new("claude", "acct-a", window);
    history.readings = readings.to_vec();
    history
}

fn weekly(readings: &[LimitObservation]) -> WindowHistory {
    history_of(WindowClass::Weekly, readings)
}

/// The ended windows of `history` at `now_ms`, written to `log`.
fn detect(
    log: &TestLog,
    history: &WindowHistory,
    standing: &dyn StandingSource,
    now_ms: i64,
) -> Vec<EndedWindow> {
    let ended =
        detect_windows(history, standing, &FixedClock::new(now_ms)).expect("a valid history");
    log.append(format!("at reset{:+} ms: {ended:#?}", now_ms - RESET));
    ended
}

/// The one ended window of `history` at `now_ms`.
fn the_one(log: &TestLog, history: &WindowHistory, now_ms: i64) -> EndedWindow {
    let mut ended = detect(log, history, &NoStandingSource, now_ms);
    assert_eq!(ended.len(), 1, "exactly one window has ended: {ended:?}");
    ended.remove(0)
}

fn expired(ended: &[EndedWindow]) -> f64 {
    LossTotals::from_windows(ended).ratio("claude", "acct-a", WindowClass::Weekly, "expired")
}

fn assert_share(window: &EndedWindow, unspent: f64) {
    assert!(
        window.unspent.is_some_and(|share| (share - unspent).abs() < 1e-9),
        "expected {unspent} unspent: {window:?}"
    );
}

/// `(ended_at, outcome)` of each window, the ends relative to [`RESET`].
fn ends(ended: &[EndedWindow]) -> Vec<(i64, Outcome)> {
    ended.iter().map(|w| (w.ended_at_ms - RESET, w.outcome)).collect()
}

/// LOSS-T-26: utilization only rises within a window, so a last reading with at
/// most 5% unspent holds to the end whatever its age.
#[test]
fn test_an_exhausted_window_with_an_old_last_reading_is_spent() {
    let log = TestLog::new("an_exhausted_window_with_an_old_last_reading_is_spent");
    let last_ms = RESET - 4 * DAY_MS;
    // Vacuity guard: the last reading is stale at the reset.
    assert!(RESET - last_ms > READING_FRESHNESS_MS);
    for (used, unspent) in [(0.98, 0.02), (0.95, 0.05)] {
        let history = weekly(&[
            reading(last_ms - DAY_MS, 0.5, RESET),
            reading(last_ms, used, RESET),
        ]);
        let window = the_one(&log, &history, RESET + HOUR_MS);
        assert_eq!(window.outcome, Outcome::Spent, "{used} used: {window:?}");
        assert_eq!(window.u_end, Some(used));
        assert_share(&window, unspent);
        assert_eq!(
            expired(&[window]),
            0.0,
            "a spent window adds nothing to the loss"
        );
    }
}

/// LOSS-T-27: the six-hour rule still holds for a last reading that leaves
/// more than 5% unspent, because the account may have been used since.
#[test]
fn test_a_part_used_window_with_an_old_last_reading_stays_unknown() {
    let log = TestLog::new("a_part_used_window_with_an_old_last_reading_stays_unknown");
    let last_read_at = |at_ms: i64| weekly(&[reading(at_ms, 0.4, RESET)]);

    let stale = the_one(&log, &last_read_at(RESET - 4 * DAY_MS), RESET + HOUR_MS);
    assert_eq!(stale.outcome, Outcome::Unknown, "{stale:?}");
    assert_eq!((stale.u_end, stale.unspent), (None, None));
    // It was read, only too long ago.
    assert_eq!(stale.describe(), "unspent share unknown");
    assert_eq!(expired(&[stale]), 0.0);

    // Vacuity guard: only the age of the reading makes the difference.
    let fresh = the_one(&log, &last_read_at(RESET - 5 * HOUR_MS), RESET + HOUR_MS);
    assert_eq!(fresh.outcome, Outcome::Loss, "{fresh:?}");
    assert_share(&fresh, 0.60);
}

/// LOSS-T-28: a limit recorded in the window makes it `limited` without a
/// fresh reading; a limit of the previous window does not.
#[test]
fn test_a_recorded_limit_without_a_fresh_reading_is_limited() {
    let log = TestLog::new("a_recorded_limit_without_a_fresh_reading_is_limited");
    let limit_ms = RESET - 4 * DAY_MS;
    let first = |used: Option<f64>| LimitObservation {
        used_ratio: used,
        ..reading(limit_ms - DAY_MS, 0.0, RESET)
    };
    let last = |used: Option<f64>, limited: bool| LimitObservation {
        used_ratio: used,
        limited,
        ..reading(limit_ms, 0.0, RESET)
    };

    for used in [Some(0.4), None] {
        // Vacuity guard: without the limit the window is unknown.
        let without = weekly(&[first(used), last(used, false)]);
        assert_eq!(
            the_one(&log, &without, RESET + HOUR_MS).outcome,
            Outcome::Unknown
        );
        // The limit as a `limited` reading, and as the account's own record.
        let read = weekly(&[first(used), last(used, true)]);
        let mut recorded = without.clone();
        recorded.limited_ms = vec![limit_ms];
        for history in [read, recorded] {
            let window = the_one(&log, &history, RESET + HOUR_MS);
            assert_eq!(window.outcome, Outcome::Limited, "{used:?}: {window:?}");
            assert_eq!(
                (window.u_end, window.unspent),
                (None, None),
                "a stale 40% reading gives a limited window no share"
            );
        }
    }

    // A last reading that holds to the end does give it a share.
    let used_up = the_one(&log, &weekly(&[last(Some(0.98), true)]), RESET + HOUR_MS);
    assert_eq!(used_up.outcome, Outcome::Limited);
    assert_share(&used_up, 0.02);

    // A limit recorded in the previous window, either way, says nothing about
    // this one.
    let previous_reset = RESET - WEEK_MS;
    let mut previous = weekly(&[
        LimitObservation {
            limited: true,
            ..reading(previous_reset - DAY_MS, 0.4, previous_reset)
        },
        first(Some(0.4)),
        last(Some(0.4), false),
    ]);
    previous.limited_ms = vec![previous_reset - DAY_MS];
    let ended = detect(&log, &previous, &NoStandingSource, RESET + HOUR_MS);
    assert_eq!(
        ends(&ended),
        [(-WEEK_MS, Outcome::Limited), (0, Outcome::Unknown)]
    );
}

/// LOSS-T-29: a reading of another reset while the window stands ends it at
/// that reading, and is counted once the new reset has stood for six hours or
/// the old one has passed. What it leaves unspent is not called lost.
#[test]
fn test_an_early_provider_reset_ends_the_window_there() {
    let log = TestLog::new("an_early_provider_reset_ends_the_window_there");
    let early = RESET - 4 * DAY_MS;
    // Vacuity guard: the announced reset lies days after the early end.
    assert!(RESET - early >= 2 * DAY_MS);
    // The provider may move the reset forwards or backwards.
    for new_reset in [early + WEEK_MS, RESET - DAY_MS] {
        for (used, outcome) in [(0.98, Outcome::Spent), (0.4, Outcome::Unknown)] {
            let history = weekly(&[
                reading(early - DAY_MS, 0.2, RESET),
                reading(early - HOUR_MS, used, RESET),
                reading(early, 0.01, new_reset),
                reading(new_reset - HOUR_MS, 0.4, new_reset),
            ]);
            let first_end = (early - RESET, outcome);

            // The window has ended at `early`, but until the new reset has
            // stood for six hours the first one may still return.
            let counted_from = early + READING_FRESHNESS_MS;
            for now_ms in [early, counted_from - 1] {
                let ended = detect(&log, &history, &NoStandingSource, now_ms);
                assert_eq!(ends(&ended), [], "too early to tell");
            }
            let ended = detect(&log, &history, &NoStandingSource, counted_from);
            assert_eq!(ends(&ended), [first_end]);
            assert_eq!(ended[0].reset_at_ms, RESET, "the reset it had announced");
            if outcome == Outcome::Spent {
                assert_share(&ended[0], 1.0 - used);
            } else {
                assert_eq!(ended[0].unspent, None);
            }
            assert_eq!(expired(&ended), 0.0);

            // The new window is judged by its own readings at its own reset.
            let both = detect(&log, &history, &NoStandingSource, new_reset + 1);
            assert_eq!(ends(&both), [first_end, (new_reset - RESET, Outcome::Loss)]);
            assert_share(&both[1], 0.60);
        }
    }

    // An early end less than six hours before the announced reset is counted
    // when that reset passes, still at the time it happened.
    let late = RESET - 2 * HOUR_MS;
    let history = weekly(&[
        reading(late - HOUR_MS, 0.4, RESET),
        reading(late, 0.01, late + WEEK_MS),
    ]);
    assert_eq!(
        ends(&detect(&log, &history, &NoStandingSource, RESET - 1)),
        []
    );
    assert_eq!(
        ends(&detect(&log, &history, &NoStandingSource, RESET)),
        [(late - RESET, Outcome::Unknown)]
    );
}

/// A claim is an event of its own, not an inference from the readings: the
/// window it ended is reported at once.
#[test]
fn test_a_claimed_window_is_reported_without_the_six_hour_wait() {
    let log = TestLog::new("a_claimed_window_is_reported_without_the_six_hour_wait");
    let claim_ms = RESET - 3 * DAY_MS;
    let mut history = weekly(&[
        reading(claim_ms - HOUR_MS, 0.5, RESET),
        reading(claim_ms + 60_000, 0.0, claim_ms + WEEK_MS),
    ]);
    history.claims_ms = vec![claim_ms];
    let window = the_one(&log, &history, claim_ms + 60_000);
    assert!(window.claimed, "{window:?}");
    assert_eq!(
        (window.ended_at_ms, window.outcome),
        (claim_ms, Outcome::Spent)
    );
    // Its share is counted as claimed, not as lost.
    assert_share(&window, 0.50);
    let shares = |ended: &[EndedWindow]| {
        let totals = LossTotals::from_windows(ended);
        ["claimed", "expired"]
            .map(|cause| totals.ratio("claude", "acct-a", WindowClass::Weekly, cause))
    };
    assert_eq!(shares(&[window]), [0.5, 0.0]);

    // Vacuity guard: without the claim another reset ended the same window.
    history.claims_ms.clear();
    let unclaimed = the_one(&log, &history, claim_ms + DAY_MS);
    assert_eq!(unclaimed.outcome, Outcome::Unknown);
    assert_eq!(shares(&[unclaimed]), [0.0, 0.0]);

    // The window a claim began is judged like any other, however short.
    let next_reset = claim_ms + 5 * HOUR_MS;
    let mut five = history_of(
        WindowClass::Rolling5h,
        &[
            reading(claim_ms - HOUR_MS, 0.5, claim_ms + 2 * HOUR_MS),
            reading(claim_ms + 60_000, 0.0, next_reset),
            reading(next_reset - HOUR_MS, 0.3, next_reset),
        ],
    );
    five.claims_ms = vec![claim_ms];
    let ended = detect(&log, &five, &NoStandingSource, next_reset);
    assert_eq!(
        ends(&ended),
        [
            (claim_ms - RESET, Outcome::Spent),
            (next_reset - RESET, Outcome::Loss)
        ]
    );
    assert_share(&ended[1], 0.70);
}

/// LOSS-T-39 (LOSS-INV1): one stray reading of another account's reset, and
/// then six hours without a reading, looks like an early provider reset. No loss
/// follows from it, neither for the window it cut short nor for its own.
#[test]
fn test_a_stray_reset_invents_no_loss() {
    let log = TestLog::new("a_stray_reset_invents_no_loss");
    let start = RESET - 3 * DAY_MS;
    let stray_ms = start + HOUR_MS;
    let ended = |readings: &[LimitObservation]| {
        detect(&log, &weekly(readings), &NoStandingSource, RESET + HOUR_MS)
    };
    let window = [
        reading(start, 0.40, RESET),
        reading(start + 8 * HOUR_MS, 0.41, RESET),
        reading(RESET - HOUR_MS, 0.45, RESET),
    ];
    // Vacuity guard: without the stray reading the window is a loss at its reset.
    let undisturbed = ended(&window);
    assert_eq!(ends(&undisturbed), [(0, Outcome::Loss)]);
    assert_share(&undisturbed[0], 0.55);

    // The stray reset lies beyond the window's own.
    let with_stray = |reset_ms: i64| {
        let mut readings = window.to_vec();
        readings.insert(1, reading(stray_ms, 0.1, reset_ms));
        ended(&readings)
    };
    assert_eq!(
        ends(&with_stray(RESET + 2 * DAY_MS)),
        [(stray_ms - RESET, Outcome::Unknown)]
    );

    // It passes two hours after it was read, with a fresh reading of its own.
    let passed_ms = stray_ms + 2 * HOUR_MS;
    assert_eq!(
        ends(&with_stray(passed_ms)),
        [
            (stray_ms - RESET, Outcome::Unknown),
            (passed_ms - RESET, Outcome::Unknown)
        ]
    );

    // It is read once more, four hours before it passes: a loss for itself, but
    // for the readings of the real window that came in between.
    let day_ms = start + DAY_MS;
    let mut repeated = vec![
        window[0].clone(),
        reading(stray_ms, 0.1, day_ms),
        reading(day_ms - 4 * HOUR_MS, 0.12, day_ms),
    ];
    let cut_short = (stray_ms - RESET, Outcome::Unknown);
    // The known limit: nothing in this history tells it from a real reset.
    assert_eq!(
        ends(&ended(&repeated)),
        [cut_short, (day_ms - RESET, Outcome::Loss)]
    );
    repeated.extend_from_slice(&window[1..]);
    assert_eq!(
        ends(&ended(&repeated)),
        [cut_short, (day_ms - RESET, Outcome::Unknown)]
    );

    // A second stray reset ends the first one, the real window is read an hour
    // later, and the second is read again before it passes.
    let (second_ms, passes_ms) = (start + 10 * HOUR_MS, start + 30 * HOUR_MS);
    let two_strays = [
        window[0].clone(),
        reading(stray_ms, 0.1, RESET + 2 * DAY_MS),
        reading(second_ms, 0.1, passes_ms),
        reading(second_ms + HOUR_MS, 0.41, RESET),
        reading(passes_ms - 4 * HOUR_MS, 0.12, passes_ms),
    ];
    assert_eq!(
        ends(&ended(&two_strays)),
        [
            cut_short,
            (second_ms - RESET, Outcome::Unknown),
            (passes_ms - RESET, Outcome::Unknown)
        ]
    );

    // It is the first reading of all, and the real window follows.
    let first = [
        reading(start - HOUR_MS, 0.1, RESET + 2 * DAY_MS),
        reading(start, 0.40, RESET),
        reading(RESET - HOUR_MS, 0.98, RESET),
    ];
    assert_eq!(
        ends(&ended(&first)),
        [(start - RESET, Outcome::Unknown), (0, Outcome::Spent)]
    );

    // The known limit: read while no window stands and less than six hours
    // before the reset it announces, it looks like any window's last reading.
    let alone = ended(&[reading(stray_ms, 0.1, passed_ms)]);
    assert_eq!(ends(&alone), [(passed_ms - RESET, Outcome::Loss)]);

    // A next reset read up to the tolerance before the old one cuts nothing short.
    for (before_ms, outcome) in [
        (RESET_TOLERANCE_MS, Outcome::Loss),
        (RESET_TOLERANCE_MS + 1, Outcome::Unknown),
    ] {
        let mut readings = window.to_vec();
        readings.push(reading(RESET - before_ms, 0.0, RESET + WEEK_MS));
        assert_eq!(ends(&ended(&readings)), [(-before_ms, outcome)]);
    }
}

/// How many other resets the bursts of LOSS-T-30 announce.
const OTHER_RESETS: i64 = 26;

/// The `index`th of them: up to 13 hours before and after [`RESET`].
fn other_reset(index: i64) -> i64 {
    let hours = index - OTHER_RESETS / 2;
    RESET + (if hours >= 0 { hours + 1 } else { hours }) * HOUR_MS
}

/// The distinct resets `history` announces.
fn distinct_resets(history: &WindowHistory) -> usize {
    let resets: BTreeSet<_> = history.readings.iter().filter_map(|r| r.reset_at_ms).collect();
    resets.len()
}

/// LOSS-T-30, the detector's half (issue 728): a reading that returns to the
/// first reset proves that the readings of other resets were no windows.
#[test]
fn test_a_return_to_the_first_reset_means_the_window_never_ended() {
    let log = TestLog::new("a_return_to_the_first_reset_means_the_window_never_ended");
    let burst_ms = RESET - 4 * DAY_MS;
    let mut until_burst = vec![
        reading(burst_ms - 2 * DAY_MS, 0.1, RESET),
        reading(burst_ms - HOUR_MS, 0.3, RESET),
    ];
    // Other resets, up to 13 hours before and after the standing one, each
    // read twice so that some also lie between the readings of another.
    for pass in 0..2 {
        for index in 0..OTHER_RESETS {
            let at_ms = burst_ms + (pass * OTHER_RESETS + index) * 60_000;
            until_burst.push(reading(at_ms, 0.0, other_reset(index)));
        }
    }
    let returned_ms = burst_ms + 2 * HOUR_MS;
    let mut readings = until_burst.clone();
    readings.push(reading(returned_ms, 0.31, RESET));
    readings.push(reading(RESET - HOUR_MS, 0.6, RESET));
    let history = weekly(&readings);

    // Vacuity guards: 27 distinct resets, and without the return the burst
    // does end the standing window early.
    assert_eq!(distinct_resets(&history), 27);
    let unreturned = detect(
        &log,
        &weekly(&until_burst),
        &NoStandingSource,
        burst_ms + 8 * HOUR_MS,
    );
    let early_end = unreturned.iter().find(|w| w.reset_at_ms == RESET).map(|w| w.ended_at_ms);
    assert!(
        early_end.is_some_and(|at| at < RESET),
        "without the return the standing window ended early: {unreturned:?}"
    );

    for now_ms in [
        returned_ms,
        burst_ms + READING_FRESHNESS_MS + HOUR_MS,
        RESET - 1,
    ] {
        let ended = detect(&log, &history, &NoStandingSource, now_ms);
        assert_eq!(ends(&ended), [], "the standing window has not ended");
    }
    // After every announced reset has passed: one window, with its own share.
    let window = the_one(&log, &history, RESET + 14 * HOUR_MS);
    assert_eq!((window.ended_at_ms, window.outcome), (RESET, Outcome::Loss));
    assert_share(&window, 0.40);

    // Without the return it ended at the first reading of the reset that stood,
    // the last of the burst.
    assert_eq!(early_end, Some(burst_ms + (OTHER_RESETS - 1) * 60_000));
}

/// LOSS-T-30, a burst with no return: a reset that displaced a standing window
/// and was displaced itself within six hours never stood, so it is no window.
#[test]
fn test_resets_that_never_stood_are_no_windows() {
    let log = TestLog::new("resets_that_never_stood_are_no_windows");
    let burst_ms = RESET - 4 * DAY_MS;
    let first = [
        reading(burst_ms - DAY_MS, 0.1, RESET),
        reading(burst_ms - HOUR_MS, 0.3, RESET),
    ];
    let mut readings = first.to_vec();
    for index in 0..OTHER_RESETS {
        readings.push(reading(burst_ms + index * 60_000, 0.0, other_reset(index)));
    }
    let last_ms = burst_ms + (OTHER_RESETS - 1) * 60_000;
    readings.push(reading(
        last_ms + HOUR_MS,
        0.01,
        other_reset(OTHER_RESETS - 1),
    ));
    let history = weekly(&readings);

    // Vacuity guards: 27 distinct resets, none read again after the next one.
    assert_eq!(distinct_resets(&history), 27);
    let mut in_order: Vec<_> = readings.iter().map(|r| r.reset_at_ms).collect();
    in_order.dedup();
    assert_eq!(in_order.len(), 27);

    // Only the first window ended, at the first reading of the reset that
    // stood, and it is counted once that one has stood for six hours.
    let counted_from = last_ms + READING_FRESHNESS_MS;
    let ended = |history: &WindowHistory, now_ms| detect(&log, history, &NoStandingSource, now_ms);
    assert_eq!(ends(&ended(&history, counted_from - 1)), []);
    for now_ms in [counted_from, RESET] {
        let windows = ended(&history, now_ms);
        assert_eq!(ends(&windows), [(last_ms - RESET, Outcome::Unknown)]);
        assert_eq!(windows[0].reset_at_ms, RESET);
    }

    // A second reset, displaced by a third after `stood_ms`.
    let last_reset = RESET + 2 * DAY_MS;
    let displaced = |stood_ms: i64| {
        let mut readings = first.to_vec();
        readings.push(reading(burst_ms, 0.0, RESET + DAY_MS));
        readings.push(reading(burst_ms + stood_ms, 0.0, last_reset));
        weekly(&readings)
    };
    let end_times = |history: &WindowHistory| -> Vec<i64> {
        let windows = ended(history, burst_ms + DAY_MS);
        windows.iter().map(|w| w.ended_at_ms - burst_ms).collect()
    };
    // It is a window once it stood for six hours.
    for stood_ms in [READING_FRESHNESS_MS, 7 * HOUR_MS] {
        assert_eq!(end_times(&displaced(stood_ms)), [0, stood_ms]);
    }
    assert_eq!(
        end_times(&displaced(READING_FRESHNESS_MS - 1)),
        [READING_FRESHNESS_MS - 1]
    );

    // A claim is an event of its own: one that ended the second window, or the
    // first one before the second was read, leaves both windows.
    let mut claimed = displaced(2 * HOUR_MS);
    claimed.claims_ms = vec![burst_ms + HOUR_MS];
    assert_eq!(end_times(&claimed), [0, HOUR_MS]);
    claimed.claims_ms = vec![burst_ms - 60_000];
    assert_eq!(end_times(&claimed), [-60_000, 2 * HOUR_MS]);

    // Without the first window it displaced none, and counts.
    let mut alone = displaced(2 * HOUR_MS);
    alone.readings.retain(|r| r.reset_at_ms != Some(RESET));
    assert_eq!(end_times(&alone), [2 * HOUR_MS]);

    // The same holds for a 5-hour window.
    let five = history_of(
        WindowClass::Rolling5h,
        &[
            reading(RESET - 4 * HOUR_MS, 0.4, RESET),
            reading(RESET - 3 * HOUR_MS, 0.0, RESET + 2 * HOUR_MS),
            reading(RESET - 2 * HOUR_MS, 0.0, RESET + 3 * HOUR_MS),
        ],
    );
    assert_eq!(
        ends(&ended(&five, RESET)),
        [(-2 * HOUR_MS, Outcome::Unknown)]
    );
}

/// A read weekly window that ends at [`RESET`] with 60% unspent, a loss.
fn one_read_window(window: WindowClass) -> WindowHistory {
    history_of(
        window,
        &[
            reading(RESET - 2 * HOUR_MS, 0.3, RESET),
            reading(RESET - HOUR_MS, 0.4, RESET),
        ],
    )
}

/// LOSS-T-33, the detector's half: every further week without a reading is one
/// ended window; a 5-hour window starts only with a request, so none is assumed.
#[test]
fn test_weekly_windows_nobody_read_are_counted_unknown() {
    let log = TestLog::new("weekly_windows_nobody_read_are_counted_unknown");
    let history = one_read_window(WindowClass::Weekly);
    let read = (0, Outcome::Loss);
    let first = (WEEK_MS, Outcome::Unknown);
    let second = (2 * WEEK_MS, Outcome::Unknown);
    // Only full weeks count.
    for (now_ms, expected) in [
        (RESET + WEEK_MS - 1, vec![read]),
        (RESET + WEEK_MS, vec![read, first]),
        (RESET + 2 * WEEK_MS + DAY_MS, vec![read, first, second]),
    ] {
        let ended = detect(&log, &history, &NoStandingSource, now_ms);
        assert_eq!(ends(&ended), expected);
        assert_eq!(expired(&ended), 0.60, "an unread week adds no loss");
    }
    let now_ms = RESET + 2 * WEEK_MS + DAY_MS;
    let last = last_ended_window(&history, &NoStandingSource, &FixedClock::new(now_ms))
        .expect("valid")
        .expect("ended");
    assert_eq!(
        (last.reset_at_ms, last.ended_at_ms),
        (RESET + 2 * WEEK_MS, RESET + 2 * WEEK_MS)
    );
    assert_eq!((last.u_end, last.unspent), (None, None));

    // No other window kind, and no account without any window.
    for window in [WindowClass::Rolling5h, WindowClass::Other] {
        let ended = detect(&log, &one_read_window(window), &NoStandingSource, now_ms);
        assert_eq!(ends(&ended), [read], "{window:?}");
    }
    assert!(detect(&log, &weekly(&[]), &NoStandingSource, now_ms).is_empty());

    // The first outcome rows hold for an unread week too: a standing that was
    // not good, an account fault, a recorded limit.
    let disabled = FixtureStanding(BTreeMap::from([("acct-a", StandingState::Disabled)]));
    let ended = detect(&log, &history, &disabled, now_ms);
    assert_eq!(ended.len(), 3);
    assert!(
        ended
            .iter()
            .all(|w| w.outcome == Outcome::Unreachable
                && w.standing == Some(StandingState::Disabled)),
        "{ended:?}"
    );
    let mut eventful = history.clone();
    eventful.limited_ms = vec![RESET + DAY_MS];
    eventful.faults = vec![FaultSpan {
        from_ms: RESET + WEEK_MS + DAY_MS,
        until_ms: now_ms,
    }];
    assert_eq!(
        ends(&detect(&log, &eventful, &NoStandingSource, now_ms)),
        [
            read,
            (WEEK_MS, Outcome::Limited),
            (2 * WEEK_MS, Outcome::Unreachable)
        ]
    );
}

/// LOSS-T-33: a reading in the third week changes none of the weeks counted
/// before it, whether the new window began on the old schedule (give or take
/// the reset tolerance) or with a later first request.
#[test]
fn test_a_reading_in_the_third_week_changes_no_unread_window() {
    let log = TestLog::new("a_reading_in_the_third_week_changes_no_unread_window");
    let history = one_read_window(WindowClass::Weekly);
    let read_ms = RESET + 2 * WEEK_MS + 2 * DAY_MS;
    let before = detect(&log, &history, &NoStandingSource, read_ms - 1);
    assert_eq!(
        ends(&before),
        [
            (0, Outcome::Loss),
            (WEEK_MS, Outcome::Unknown),
            (2 * WEEK_MS, Outcome::Unknown)
        ]
    );
    for next_reset in [
        RESET + 3 * WEEK_MS,
        RESET + 3 * WEEK_MS - RESET_TOLERANCE_MS,
        RESET + 3 * WEEK_MS + RESET_TOLERANCE_MS,
        read_ms + WEEK_MS,
    ] {
        let mut later = history.clone();
        later.readings.push(reading(read_ms, 0.1, next_reset));
        assert_eq!(
            detect(&log, &later, &NoStandingSource, read_ms + HOUR_MS),
            before
        );
        // The third window then ends once, by its own readings.
        let after = detect(&log, &later, &NoStandingSource, next_reset);
        assert_eq!(after[..3], before[..]);
        assert_eq!(ends(&after[3..]), [(next_reset - RESET, Outcome::Unknown)]);
    }

    // Windows that follow each other leave no unread week between them.
    let mut adjacent = history;
    adjacent.readings.push(reading(RESET + DAY_MS, 0.1, RESET + WEEK_MS));
    assert_eq!(
        ends(&detect(&log, &adjacent, &NoStandingSource, RESET + WEEK_MS)),
        [(0, Outcome::Loss), (WEEK_MS, Outcome::Unknown)]
    );
}

/// The source over one standing record of `claude:acct-a`.
fn recorded(state: StandingState, since_ms: i64) -> RecordedStandings {
    RecordedStandings::new([(
        "claude".to_string(),
        "acct-a".to_string(),
        AccountStanding {
            state,
            since_ms,
            ..AccountStanding::default()
        },
    )])
}

/// The detector's half of LOSS-T-31: an account's standing record speaks for a
/// window only when its state is not active and began at or before the window's
/// end; otherwise the observed faults still decide.
#[test]
fn test_a_recorded_standing_makes_a_window_unreachable_from_its_start_on() {
    let log = TestLog::new("a_recorded_standing_makes_a_window_unreachable");
    let history = one_read_window(WindowClass::Weekly);
    let mut faulted = history.clone();
    faulted.faults = vec![FaultSpan {
        from_ms: RESET - HOUR_MS,
        until_ms: RESET + HOUR_MS,
    }];
    let now_ms = RESET + 2 * HOUR_MS;
    let judge = |history: &WindowHistory, standing: &dyn StandingSource| {
        let ended = detect(&log, history, standing, now_ms);
        assert_eq!(ended.len(), 1, "{ended:?}");
        (ended[0].outcome, ended[0].standing)
    };
    let loss = (Outcome::Loss, None);
    let unreachable = |state| (Outcome::Unreachable, Some(state));

    // Vacuity guard: without a record or a fault the window is a loss.
    assert_eq!(judge(&history, &NoStandingSource), loss);
    assert_eq!(judge(&history, &RecordedStandings::default()), loss);

    for state in StandingState::ALL.into_iter().filter(|state| !state.is_active()) {
        for since_ms in [RESET - 3 * DAY_MS, RESET] {
            assert_eq!(
                judge(&history, &recorded(state, since_ms)),
                unreachable(state),
                "{state} since reset{:+} ms",
                since_ms - RESET
            );
        }
        // It began after the end: the window was reachable, unless a fault
        // held the account back.
        let after = recorded(state, RESET + 1);
        assert_eq!(judge(&history, &after), loss, "{state} after the end");
        assert_eq!(
            judge(&faulted, &after),
            unreachable(StandingState::Suspended)
        );
    }

    // An active record says nothing about the past, even one set before the
    // end: a fault observed since then still decides.
    let active = recorded(StandingState::Active, RESET - 3 * DAY_MS);
    assert_eq!(judge(&history, &active), loss);
    assert_eq!(
        judge(&faulted, &active),
        unreachable(StandingState::Suspended)
    );

    // The record is the account's own.
    let blocked = recorded(StandingState::Disabled, RESET - DAY_MS);
    for (agent, account) in [("codex", "acct-a"), ("claude", "acct-b")] {
        let mut other = history.clone();
        (other.agent, other.account) = (agent.to_string(), account.to_string());
        assert_eq!(judge(&other, &blocked), loss, "{agent}:{account}");
    }
}

/// LOSS-T-33: a week in which the next window was read is not unread, also when
/// that window announces a reset more than seven days away.
#[test]
fn test_a_week_in_which_the_next_window_was_read_is_not_unread() {
    let log = TestLog::new("a_week_in_which_the_next_window_was_read_is_not_unread");
    let next_reset = RESET + 15 * DAY_MS;
    let after_the_reset = (
        vec![reading(RESET - HOUR_MS, 0.4, RESET)],
        vec![
            reading(RESET + HOUR_MS, 0.1, next_reset),
            reading(RESET + 3 * DAY_MS, 0.2, next_reset),
        ],
        RESET + 8 * DAY_MS,
        (0, Outcome::Loss),
    );
    let early_reset = RESET + 10 * DAY_MS;
    let before_the_reset = (
        vec![reading(RESET - 4 * DAY_MS - HOUR_MS, 0.98, RESET)],
        [-4, -3, -1, 2]
            .map(|day| reading(RESET + day * DAY_MS, 0.0, early_reset))
            .to_vec(),
        RESET + 3 * DAY_MS + HOUR_MS,
        (-4 * DAY_MS, Outcome::Spent),
    );
    for (first, next, now_ms, expected) in [after_the_reset, before_the_reset] {
        // Vacuity guard: without the next window's readings the week after the
        // reset is unread, and counted.
        let alone = detect(&log, &weekly(&first), &NoStandingSource, RESET + 8 * DAY_MS);
        assert_eq!(ends(&alone), [(0, expected.1), (WEEK_MS, Outcome::Unknown)]);

        let history = weekly(&[first, next].concat());
        let ended = detect(&log, &history, &NoStandingSource, now_ms);
        assert_eq!(ends(&ended), [expected]);
    }
}

/// LOSS-T-30: a reset read once inside one window and again inside the next is
/// no window, and a window ends at the earliest reading of any later one.
#[test]
fn test_a_reset_read_inside_two_windows_is_no_window() {
    let log = TestLog::new("a_reset_read_inside_two_windows_is_no_window");
    let at =
        |hours: i64, used: f64, reset_ms: i64| reading(RESET + hours * HOUR_MS, used, reset_ms);
    let (stray, next) = (RESET + 2 * DAY_MS, RESET + 3 * DAY_MS);
    let ended = |readings: &[LimitObservation]| {
        detect(&log, &weekly(readings), &NoStandingSource, RESET - HOUR_MS)
    };

    let windows = ended(&[
        at(-110, 0.3, RESET),
        at(-105, 0.0, stray),
        at(-100, 0.4, RESET),
        at(-99, 0.0, next),
        at(-10, 0.0, stray),
        at(-9, 0.0, stray),
        at(-8, 0.1, next),
    ]);
    assert_eq!(ends(&windows), [(-99 * HOUR_MS, Outcome::Unknown)]);

    // Two resets last read at the same moment: the one first read later ended
    // the window, because it was read first after the window's last reading. The
    // other never becomes a window, in either stored order.
    let mut tied = vec![
        at(-110, 0.3, RESET),
        at(-105, 0.0, stray),
        at(-100, 0.4, RESET),
        at(-99, 0.0, next),
        at(-8, 0.0, stray),
        at(-8, 0.1, next),
    ];
    for _ in 0..2 {
        assert_eq!(ends(&ended(&tied)), [(-99 * HOUR_MS, Outcome::Unknown)]);
        let all = detect(&log, &weekly(&tied), &NoStandingSource, RESET + 3 * DAY_MS);
        assert_eq!(
            ends(&all),
            [
                (-99 * HOUR_MS, Outcome::Unknown),
                (3 * DAY_MS, Outcome::Unknown)
            ]
        );
        tied.reverse();
    }

    // The same with no window standing yet: the reset read again is the window.
    for (window, other) in [(stray, next), (next, stray)] {
        let readings = [at(-8, 0.0, other), at(-8, 0.0, window), at(-7, 0.1, window)];
        let all = detect(
            &log,
            &weekly(&readings),
            &NoStandingSource,
            RESET + 3 * DAY_MS,
        );
        assert_eq!(ends(&all), [(window - RESET, Outcome::Unknown)]);
    }
}

/// LOSS-T-34: what was read after a window's end became certain does not change
/// it. The first window resets with a second reset read an hour before; a third,
/// read half an hour after, shows that the second stood for 90 minutes only.
#[test]
fn test_a_reading_after_the_reset_changes_no_reported_window() {
    let log = TestLog::new("a_reading_after_the_reset_changes_no_reported_window");
    let (second, third) = (RESET + 2 * DAY_MS, RESET + 7 * DAY_MS);
    let displaced_ms = RESET + 30 * 60_000;
    let history = weekly(&[
        reading(RESET - 6 * HOUR_MS - 30 * 60_000, 0.4, RESET),
        reading(RESET - HOUR_MS, 0.0, second),
        reading(displaced_ms, 0.0, third),
    ]);
    let first = (-HOUR_MS, Outcome::Unknown);
    let at_the_reset = detect(&log, &history, &NoStandingSource, RESET);
    assert_eq!(ends(&at_the_reset), [first]);
    let certain_ms = displaced_ms + READING_FRESHNESS_MS;
    for now_ms in [RESET + 31 * 60_000, certain_ms - 1] {
        let later = detect(&log, &history, &NoStandingSource, now_ms);
        assert_eq!(later, at_the_reset);
    }

    // The limit of the rule: the second reset is one short window of its own. It
    // may never have stood, so a fresh reading that leaves quota makes it no loss;
    // a used-up or limited one keeps its outcome.
    for (used, limited, outcome, unspent) in [
        (0.0, false, Outcome::Unknown, None),
        (1.0, false, Outcome::Spent, Some(0.0)),
        (0.5, true, Outcome::Limited, Some(0.5)),
    ] {
        let mut short = history.clone();
        (short.readings[1].used_ratio, short.readings[1].limited) = (Some(used), limited);
        let all = detect(&log, &short, &NoStandingSource, certain_ms);
        assert_eq!(all[..1], at_the_reset[..]);
        assert_eq!(ends(&all[1..]), [(displaced_ms - RESET, outcome)]);
        assert_eq!(all[1].unspent, unspent);
    }
    // Vacuity guard: left to reach its own reset, a window with such a last
    // reading is a loss.
    let undisturbed = weekly(&[reading(second - HOUR_MS, 0.0, second)]);
    let window = the_one(&log, &undisturbed, second);
    assert_eq!(window.outcome, Outcome::Loss);
    assert_share(&window, 1.0);

    // Vacuity guard: the same third reset read before the first one's reset
    // does show that the second never stood, and the first window then ends at
    // it, too long after its last reading.
    let mut before = history;
    before.readings[2].at_ms = RESET - 1;
    assert_eq!(
        ends(&detect(&log, &before, &NoStandingSource, RESET + DAY_MS)),
        [(-1, Outcome::Unknown)]
    );
}

/// LOSS-T-35: a return to the first reset proves that the window stands only
/// when it is read before the window's early end was certain. A later one does
/// not undo the reported end, and starts no second window with that reset.
#[test]
fn test_a_return_counts_only_before_the_end_is_certain() {
    let log = TestLog::new("a_return_counts_only_before_the_end_is_certain");
    let left_ms = RESET - 4 * DAY_MS;
    let second = RESET + DAY_MS;
    let returned_at = |at_ms: i64| {
        weekly(&[
            reading(left_ms - HOUR_MS, 0.4, RESET),
            reading(left_ms, 0.0, second),
            reading(at_ms, 0.5, RESET),
            reading(RESET - HOUR_MS, 0.7, RESET),
        ])
    };
    let certain_ms = left_ms + READING_FRESHNESS_MS;

    // Before: one window, which ends at its reset with its last share.
    let in_time = returned_at(certain_ms - 1);
    for now_ms in [certain_ms, RESET - 1] {
        assert_eq!(ends(&detect(&log, &in_time, &NoStandingSource, now_ms)), []);
    }
    let window = the_one(&log, &in_time, RESET + 2 * DAY_MS);
    assert_eq!((window.ended_at_ms, window.outcome), (RESET, Outcome::Loss));
    assert_share(&window, 0.30);

    // At that moment or after: the reported end stays as it is.
    for at_ms in [certain_ms, certain_ms + HOUR_MS] {
        let late = returned_at(at_ms);
        let reported = detect(&log, &late, &NoStandingSource, certain_ms);
        assert_eq!(ends(&reported), [(left_ms - RESET, Outcome::Unknown)]);
        for now_ms in [at_ms, at_ms + 1, RESET - 1, RESET, second - 1] {
            let later = detect(&log, &late, &NoStandingSource, now_ms);
            assert_eq!(later, reported);
        }
        let all = detect(&log, &late, &NoStandingSource, second);
        assert_eq!(all[..1], reported[..]);
        assert_eq!(ends(&all[1..]), [(DAY_MS, Outcome::Unknown)]);
    }
}

/// LOSS-T-33: a week counted as unread stays counted when the next window turns
/// out to have begun before that week was over.
#[test]
fn test_an_unread_week_stays_counted_when_the_next_window_began_in_it() {
    let log = TestLog::new("an_unread_week_stays_counted");
    let mut history = one_read_window(WindowClass::Weekly);
    let before = detect(&log, &history, &NoStandingSource, RESET + WEEK_MS);
    assert_eq!(
        ends(&before),
        [(0, Outcome::Loss), (WEEK_MS, Outcome::Unknown)]
    );
    let next_reset = RESET + 13 * DAY_MS;
    assert!(next_reset - WEEK_MS < RESET + WEEK_MS, "vacuity guard");
    history.readings.push(reading(RESET + 8 * DAY_MS, 0.1, next_reset));
    let after = detect(&log, &history, &NoStandingSource, RESET + 9 * DAY_MS);
    assert_eq!(after, before);
}

/// LOSS-T-36: at most a year of unread weeks is counted after the last window
/// that was read, whatever the clock says; a reading starts the count again.
#[test]
fn test_unread_weeks_are_counted_for_at_most_a_year() {
    let log = TestLog::new("unread_weeks_are_counted_for_at_most_a_year");
    let mut history = one_read_window(WindowClass::Weekly);
    let bound = i64::try_from(MAX_UNREAD_WEEKS).expect("a small number");
    let unread = |now_ms: i64, history: &WindowHistory| {
        let ended = detect(&log, history, &NoStandingSource, now_ms);
        ended.iter().filter(|w| w.outcome == Outcome::Unknown).count()
    };
    // Vacuity guard: the week before the bound is counted as every other.
    let last_counted_ms = RESET + bound * WEEK_MS;
    assert_eq!(unread(last_counted_ms - 1, &history), MAX_UNREAD_WEEKS - 1);
    for now_ms in [last_counted_ms, last_counted_ms + 10 * WEEK_MS, i64::MAX] {
        assert_eq!(unread(now_ms, &history), MAX_UNREAD_WEEKS);
    }

    let read_ms = last_counted_ms + 5 * WEEK_MS;
    let next_reset = read_ms + HOUR_MS;
    history.readings.push(reading(read_ms, 0.1, next_reset));
    assert_eq!(unread(next_reset, &history), MAX_UNREAD_WEEKS);
    assert_eq!(
        unread(next_reset + 2 * WEEK_MS, &history),
        MAX_UNREAD_WEEKS + 2
    );
}

/// A small deterministic generator (SplitMix64,
/// <https://prng.di.unimi.it/splitmix64.c>), so that every run judges the same
/// histories.
struct Seeded(u64);

impl Seeded {
    /// A number in `0..below`.
    fn below(&mut self, below: i64) -> i64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        i64::try_from(z % below.unsigned_abs()).expect("below an i64")
    }
}

/// A history of about three weeks from `start_ms` on: a standing window with
/// readings, into which every step puts one of the troubles the detector has
/// rules for.
fn troubled_history(random: &mut Seeded, start_ms: i64) -> WindowHistory {
    let mut history = weekly(&[]);
    let mut now_ms = start_ms;
    let mut standing = now_ms + (1 + random.below(6 * 24)) * HOUR_MS;
    let mut previous = standing;
    while now_ms < start_ms + 21 * DAY_MS {
        if now_ms >= standing {
            previous = standing;
            standing = now_ms + (1 + random.below(7 * 24)) * HOUR_MS;
        }
        let used = random.below(101) as f64 / 100.0;
        let mut read = |at_ms: i64, reset_ms: i64| {
            history.readings.push(LimitObservation {
                limited: used > 0.97,
                ..reading(at_ms, used, reset_ms)
            });
        };
        let other = now_ms + (1 + random.below(9 * 24)) * HOUR_MS;
        match random.below(12) {
            // A burst of other resets, minutes apart.
            0 => {
                for index in 0..2 + random.below(5) {
                    read(now_ms + index * 60_000, other + index * HOUR_MS);
                }
            }
            // The provider moves the reset.
            1 => (previous, standing) = (standing, other),
            // A return to the reset before, in time or too late.
            2 => read(now_ms, previous),
            // Two resets at one moment.
            3 => {
                read(now_ms, standing);
                read(now_ms, other);
            }
            4 => history.claims_ms.push(now_ms),
            // Nobody reads for up to two weeks.
            5 if random.below(3) == 0 => now_ms += random.below(14 * 24) * HOUR_MS,
            // The provider reports the same reset some seconds apart.
            6 => read(now_ms, standing + random.below(60) * 1000),
            // Another reset, first read in the last hours of the window and
            // displaced after its reset: the short window the rule keeps.
            7 => {
                now_ms = now_ms.max(standing - (10 + random.below(150)) * 60_000);
                read(now_ms, standing);
                let displaced_ms = standing + (10 + random.below(150)) * 60_000;
                let short = displaced_ms + (1 + random.below(72)) * HOUR_MS;
                read(now_ms + 60_000, short);
                now_ms = displaced_ms;
                (previous, standing) = (short, short + (1 + random.below(72)) * HOUR_MS);
                read(now_ms, standing);
            }
            _ => read(now_ms, standing),
        }
        now_ms += [5 * 60_000, HOUR_MS, 3 * HOUR_MS, 7 * HOUR_MS, 20 * HOUR_MS]
            [usize::try_from(random.below(5)).expect("an index")]
            // No two events fall together by the grid of the steps alone.
            + random.below(60_000);
    }
    history
}

/// LOSS-T-34 and LOSS-INV2 over many histories: judged at every reading and
/// around every moment at which an end became certain, with only what had been
/// read by then, a window once reported is reported the same ever after.
#[test]
fn test_a_reported_window_is_the_same_at_every_later_moment() {
    let log = TestLog::new("a_reported_window_is_the_same_at_every_later_moment");
    let mut random = Seeded(20_261_225);
    // What the histories were seen to hold: the guard against an empty test.
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for number in 0..60 {
        let history = troubled_history(&mut random, RESET);
        let judge = |history: &WindowHistory, now_ms: i64| {
            detect_windows(history, &NoStandingSource, &FixedClock::new(now_ms))
                .expect("a valid history")
        };
        let read_by = |now_ms: i64| {
            let mut read = history.clone();
            read.readings.retain(|reading| reading.at_ms <= now_ms);
            read.claims_ms.retain(|at_ms| *at_ms <= now_ms);
            read
        };
        let end_ms = RESET + 60 * DAY_MS;
        let all = judge(&history, end_ms);

        let mut moments: BTreeSet<i64> = history.readings.iter().map(|r| r.at_ms).collect();
        moments.extend(all.iter().flat_map(|w| [w.known_at_ms - 1, w.known_at_ms]));
        moments.extend(history.readings.iter().filter_map(|r| r.reset_at_ms));
        moments.extend(moments.clone().into_iter().map(|at_ms| at_ms + 60_000));
        let mut reported: Vec<EndedWindow> = Vec::new();
        for now_ms in moments.into_iter().filter(|at_ms| *at_ms <= end_ms) {
            let windows = judge(&read_by(now_ms), now_ms);
            let same = windows.starts_with(&reported);
            if !same {
                log.append(format!("history {number}: {history:#?}"));
                log.append(format!("before: {reported:#?}\nnow: {windows:#?}"));
            }
            assert!(
                same,
                "history {number}, at reset{:+} ms: a reported window changed",
                now_ms - RESET
            );
            assert!(
                windows.iter().all(|w| w.known_at_ms <= now_ms),
                "history {number}: reported before its end was certain"
            );
            let due = all.iter().filter(|w| w.known_at_ms <= now_ms).count();
            assert_eq!(
                windows.len(),
                due,
                "history {number}, at reset{:+} ms: {}",
                now_ms - RESET,
                if windows.len() > due {
                    "reported a window that the whole history does not have by then"
                } else {
                    "a window is reported late"
                }
            );
            reported = windows;
        }
        assert_eq!(reported, all[..reported.len()]);
        let resets: BTreeSet<_> = all.iter().map(|w| w.reset_at_ms).collect();
        assert_eq!(resets.len(), all.len(), "history {number}: one end each");

        let mut saw = |kind, held: bool| *seen.entry(kind).or_insert(0) += usize::from(held);
        let unread = |w: &EndedWindow| {
            !history.readings.iter().any(|r| {
                r.reset_at_ms
                    .is_some_and(|reset| (reset - w.reset_at_ms).abs() <= RESET_TOLERANCE_MS)
            })
        };
        let at = |reading: &LimitObservation, w: &EndedWindow| {
            reading.reset_at_ms.is_some_and(|reset| {
                reset > reading.at_ms && (reset - w.reset_at_ms).abs() <= RESET_TOLERANCE_MS
            })
        };
        saw("a claimed window", all.iter().any(|w| w.claimed));
        saw("an unread week", all.iter().any(unread));
        saw(
            "a late return",
            all.iter()
                .any(|w| history.readings.iter().any(|r| r.at_ms >= w.known_at_ms && at(r, w))),
        );
        saw(
            "a return in time",
            all.iter().any(|w| {
                let mine = |r: &&LimitObservation| r.at_ms < w.ended_at_ms && at(r, w);
                let first = history.readings.iter().filter(mine).map(|r| r.at_ms).min();
                let last = history.readings.iter().filter(mine).map(|r| r.at_ms).max();
                first.zip(last).is_some_and(|(first, last)| {
                    history.readings.iter().any(|r| first < r.at_ms && r.at_ms < last && !at(r, w))
                })
            }),
        );
        saw(
            "a reset that never stood",
            history.readings.iter().any(|r| {
                r.reset_at_ms.is_some_and(|reset| reset > r.at_ms) && !all.iter().any(|w| at(r, w))
            }),
        );
        let kept_short: Vec<_> = all
            .windows(2)
            .filter(|pair| {
                pair[0].known_at_ms == pair[0].reset_at_ms
                    && pair[0].ended_at_ms < pair[0].reset_at_ms
                    && pair[1].ended_at_ms >= pair[0].reset_at_ms
                    && pair[1].ended_at_ms - pair[0].ended_at_ms < READING_FRESHNESS_MS
                    && pair[1].ended_at_ms < pair[1].reset_at_ms
                    && !pair[1].claimed
            })
            .collect();
        saw("a short window kept by the rule", !kept_short.is_empty());
        // Judged by its readings alone, such a window would be a loss.
        saw(
            "a kept short window with a fresh reading that leaves quota",
            kept_short.iter().any(|pair| {
                let mine = |r: &&LimitObservation| r.at_ms < pair[1].ended_at_ms && at(r, &pair[1]);
                let last = history.readings.iter().filter(mine).max_by_key(|r| r.at_ms);
                !history.readings.iter().filter(mine).any(|r| r.limited)
                    && last.is_some_and(|r| {
                        pair[1].ended_at_ms - r.at_ms <= READING_FRESHNESS_MS
                            && r.used_ratio.is_some_and(|used| used < 0.95)
                    })
            }),
        );
        assert!(
            all.iter().all(|w| {
                w.outcome != Outcome::Loss || w.reset_at_ms - w.ended_at_ms <= RESET_TOLERANCE_MS
            }) && kept_short.iter().all(|pair| {
                pair[1].outcome != Outcome::Loss
                    || pair[0].reset_at_ms - pair[0].ended_at_ms <= RESET_TOLERANCE_MS
            }),
            "history {number}: a loss was invented: {all:?}"
        );
        saw(
            "two resets at one moment",
            history.readings.windows(2).any(|pair| {
                pair[0].at_ms == pair[1].at_ms && pair[0].reset_at_ms != pair[1].reset_at_ms
            }),
        );
    }
    log.append(format!("histories that hold: {seen:#?}"));
    assert_eq!(seen.len(), 8);
    assert!(
        seen.values().all(|histories| *histories >= 3),
        "the histories do not hold enough of each trouble: {seen:?}"
    );
}
