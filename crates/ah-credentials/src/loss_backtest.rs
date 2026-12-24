// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ULL backtest over a recorded series (milestone LSM5, requirement
//! [LOSS-AREQ1](../../../specs/Loss-Metrics.md#loss-areq1), design item
//! "Backtest (LOSS-X1)", test LOSS-T-13).
//!
//! The recorded proxy series ([`crate::replay::Recording`], the EWS2 fixture)
//! are cut into per-account weekly histories and fed to the production
//! rollover detector ([`crate::unspent_loss::detect_windows`]); nothing here
//! recomputes a loss. What this module adds is the part a replay needs and the
//! live exporter does not:
//!
//! * the **clock** is the recording's last sample, so exactly the windows that
//!   ended inside the recording are reported;
//! * the **minimum observation** of a window: a window that reset in the
//!   recording's first hours was only seen for part of its life, so its end
//!   is not a measurement. The EWS2 baseline drops windows observed for under
//!   a day ([`crate::replay::BaselineDefinition::min_observed_seconds`]) and
//!   this backtest uses the same rule so the counts are comparable (51 ended
//!   windows, 47 observed for a day);
//! * the **fault evidence** the recording holds. The recording carries no
//!   standing and no 403 fault (see [`crate::replay::Recording::loss_history`]),
//!   only the proxy's `healthy` gauge. [`FaultEvidence::HealthGauge`] reads an
//!   account as held back by an account fault when that gauge is 0 at a
//!   sample of the window's last [`crate::unspent_loss::READING_FRESHNESS_MS`]
//!   (the detector's own rule for a fresh reading), which is the closest the
//!   recording comes to "unreachable at the rollover". It cannot tell a
//!   suspension from a transient outage, and the report says so.
//!
//! [`BacktestReport::table`] and [`BacktestReport::to_markdown`] give the
//! per-account, per-week table the operator reads to see which accounts lose
//! most.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::replay::{Metric, Recording, SeriesKey, WEEKLY_WINDOW};
use crate::unspent_loss::{
    EndedWindow, FaultSpan, FixedClock, LOSS_THRESHOLD, NoStandingSource, Outcome,
    READING_FRESHNESS_MS, detect_windows,
};

/// Why a recording cannot be backtested.
#[derive(Debug, thiserror::Error)]
pub enum BacktestError {
    /// The recording holds no sample at all.
    #[error("the recording holds no sample")]
    EmptyRecording,
    /// The detector refused a history.
    #[error(transparent)]
    Loss(#[from] crate::unspent_loss::LossError),
}

/// Where the "unreachable at the rollover" evidence of a replay comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultEvidence {
    /// None: every window is reachable. This is the "with" figure.
    None,
    /// The proxy's `healthy` gauge was 0 at a sample of the window's last
    /// six hours. The recording keeps no cause, so a transient outage reads
    /// like a suspension; see the module documentation.
    HealthGauge,
}

/// What to replay.
#[derive(Debug, Clone, PartialEq)]
pub struct BacktestDefinition {
    /// The window kind: `weekly`.
    pub window: String,
    /// Its scope: the empty string, the account-wide window.
    pub scope: String,
    /// Windows observed for less than this many seconds (last minus first
    /// reading) are not counted. One day, as the EWS2 baseline.
    pub min_observed_seconds: i64,
}

impl Default for BacktestDefinition {
    fn default() -> Self {
        Self {
            window: WEEKLY_WINDOW.to_string(),
            scope: String::new(),
            min_observed_seconds: 86_400,
        }
    }
}

/// One ended window of the replay.
#[derive(Debug, Clone, PartialEq)]
pub struct BacktestWindow {
    /// What the detector says about it.
    pub ended: EndedWindow,
    /// How long the recording observed the window.
    pub observed_seconds: i64,
}

/// The windows of one replay, oldest end first.
#[derive(Debug, Clone, PartialEq)]
pub struct BacktestReport {
    pub definition: BacktestDefinition,
    pub fault_evidence: FaultEvidence,
    /// The recording's last sample, Unix seconds (the replay's clock).
    pub last_sample: i64,
    pub windows: Vec<BacktestWindow>,
}

/// Counts of one replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BacktestCounts {
    /// Windows that ended inside the recording and were observed long enough.
    pub completed: usize,
    /// Of them, loss windows (more than the threshold unspent, never limited).
    pub loss: usize,
    /// Of them, windows of accounts unreachable at the rollover.
    pub unreachable: usize,
}

impl BacktestReport {
    /// The per-outcome counts of the whole report.
    pub fn counts(&self) -> BacktestCounts {
        let count = |outcome| self.windows.iter().filter(|w| w.ended.outcome == outcome).count();
        BacktestCounts {
            completed: self.windows.len(),
            loss: count(Outcome::Loss),
            unreachable: count(Outcome::Unreachable),
        }
    }

    /// The sum of the loss windows' unspent shares, in account-weeks.
    pub fn loss_account_weeks(&self) -> f64 {
        self.windows
            .iter()
            .filter(|w| w.ended.outcome == Outcome::Loss)
            .filter_map(|w| w.ended.unspent)
            .sum()
    }

    /// The unspent shares of the windows that were never limited and left
    /// more than `threshold` unspent, largest first (LD-1 fixes the spec's
    /// threshold at [`LOSS_THRESHOLD`]; 0.0 asks for any unspent share, which
    /// is what the EWS2 baseline's "ended below 100% and never limited"
    /// counts, LD-7). It reads the shares the detector reported for `Loss`
    /// and `Spent` windows, so it recomputes no outcome; a `Spent` window
    /// ended by a claim is included, and the recording has none.
    pub fn never_limited_unspent_above(&self, threshold: f64) -> Vec<f64> {
        let mut shares: Vec<f64> = self
            .windows
            .iter()
            .filter(|w| matches!(w.ended.outcome, Outcome::Loss | Outcome::Spent))
            .filter_map(|w| w.ended.unspent)
            .filter(|share| *share > threshold + 1e-9)
            .collect();
        shares.sort_by(|a, b| b.total_cmp(a));
        shares
    }

    /// The reachable share of the baseline: this report's windows without the
    /// unreachable ones (LOSS-X1, "how much of the loss was reachable").
    pub fn without_unreachable(&self) -> BacktestCounts {
        let kept: Vec<_> = self
            .windows
            .iter()
            .filter(|w| w.ended.outcome != Outcome::Unreachable)
            .collect();
        BacktestCounts {
            completed: kept.len(),
            loss: kept.iter().filter(|w| w.ended.outcome == Outcome::Loss).count(),
            unreachable: 0,
        }
    }

    /// The per-account, per-week table: one row per account, one cell per
    /// week (the week index counts from the earliest ended window of the
    /// report, in 7-day steps of the reset instant), the account's loss in
    /// account-weeks last. Sorted by the loss, largest first, then by name.
    pub fn table(&self) -> AccountWeekTable {
        let origin = self.windows.iter().map(|w| w.ended.ended_at_ms).min().unwrap_or(0);
        let week = |at_ms: i64| ((at_ms - origin) / (7 * 86_400_000)) as usize;
        let weeks = self.windows.iter().map(|w| week(w.ended.ended_at_ms) + 1).max().unwrap_or(0);
        let mut rows: BTreeMap<String, Vec<Option<Cell>>> = BTreeMap::new();
        for window in &self.windows {
            let row = rows
                .entry(format!("{}:{}", window.ended.agent, window.ended.account))
                .or_insert_with(|| vec![None; weeks]);
            row[week(window.ended.ended_at_ms)] = Some(Cell {
                outcome: window.ended.outcome,
                unspent: window.ended.unspent,
                ended_at_ms: window.ended.ended_at_ms,
            });
        }
        let mut rows: Vec<AccountRow> = rows
            .into_iter()
            .map(|(account, cells)| {
                let loss = cells
                    .iter()
                    .flatten()
                    .filter(|c| c.outcome == Outcome::Loss)
                    .filter_map(|c| c.unspent)
                    .fold(0.0, |total, share| total + share); // not `sum()`: an empty f64 sum is -0.0
                AccountRow {
                    account,
                    cells,
                    loss,
                }
            })
            .collect();
        rows.sort_by(|a, b| b.loss.total_cmp(&a.loss).then_with(|| a.account.cmp(&b.account)));
        AccountWeekTable {
            origin_ms: origin,
            weeks,
            rows,
        }
    }
}

/// One account's window in one week of the table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub outcome: Outcome,
    pub unspent: Option<f64>,
    pub ended_at_ms: i64,
}

/// One account's row.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountRow {
    /// `<agent>:<account>`.
    pub account: String,
    /// One cell per week; `None` where no window of the account ended.
    pub cells: Vec<Option<Cell>>,
    /// Its loss in account-weeks.
    pub loss: f64,
}

/// The per-account, per-week table of a replay.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountWeekTable {
    /// The earliest end of the report; week 1 starts here.
    pub origin_ms: i64,
    pub weeks: usize,
    pub rows: Vec<AccountRow>,
}

impl BacktestReport {
    /// The report as Markdown: the counts with and without the unreachable
    /// windows, the loss windows one per line, and the per-account table.
    /// A cell reads `42%` (the unspent share of a window that ended without a
    /// loss), `_42%_` for a loss window, `L` for limited, `U` for unreachable,
    /// `?` for unknown, and a blank for no window that week.
    pub fn to_markdown(&self) -> String {
        let with = self.counts();
        let without = self.without_unreachable();
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Loss threshold {:.0}% unspent, never limited; windows observed at least {} h; \
             fault evidence {:?}.\n",
            LOSS_THRESHOLD * 100.0,
            self.definition.min_observed_seconds / 3600,
            self.fault_evidence
        );
        let _ = writeln!(out, "| figure | completed | loss | unreachable |");
        let _ = writeln!(out, "| ------ | --------: | ---: | ----------: |");
        let _ = writeln!(
            out,
            "| with the unreachable windows | {} | {} | {} |",
            with.completed, with.loss, with.unreachable
        );
        let _ = writeln!(
            out,
            "| without the unreachable windows | {} | {} | 0 |",
            without.completed, without.loss
        );
        let _ = writeln!(
            out,
            "\nUnspent in loss windows: {:.4} account-weeks.\n",
            self.loss_account_weeks()
        );
        let table = self.table();
        let _ = write!(out, "| account |");
        for week in 1..=table.weeks {
            let _ = write!(out, " week {week} |");
        }
        let _ = writeln!(out, " loss |");
        let _ = write!(out, "| ------- |");
        for _ in 0..table.weeks {
            let _ = write!(out, " ---: |");
        }
        let _ = writeln!(out, " ---: |");
        for row in &table.rows {
            let _ = write!(out, "| {} |", row.account);
            for cell in &row.cells {
                let text = match cell {
                    None => String::new(),
                    Some(cell) => match (cell.outcome, cell.unspent) {
                        (Outcome::Limited, _) => "L".to_string(),
                        (Outcome::Unreachable, _) => "U".to_string(),
                        (Outcome::Unknown, _) | (_, None) => "?".to_string(),
                        (Outcome::Loss, Some(u)) => format!("_{:.0}%_", u * 100.0),
                        (_, Some(u)) => format!("{:.0}%", u * 100.0),
                    },
                };
                let _ = write!(out, " {text} |");
            }
            let _ = writeln!(out, " {:.2} |", row.loss);
        }
        out
    }
}

/// The spans of `account`'s recorded `healthy` gauge at 0, as fault spans: a
/// span runs from the first zero sample of a run to the last (one step past
/// it, so the sample's own step is covered).
fn unhealthy_spans(recording: &Recording, account: &str, agent: &str) -> Vec<FaultSpan> {
    let step = recording.step_seconds();
    let Some(samples) = recording.samples(&SeriesKey::account(Metric::Healthy, account, agent))
    else {
        return Vec::new();
    };
    let mut spans: Vec<FaultSpan> = Vec::new();
    for (at, value) in samples {
        if *value >= 0.5 {
            continue;
        }
        let (from_ms, until_ms) = (at * 1000, (at + step) * 1000);
        match spans.last_mut() {
            Some(last) if from_ms <= last.until_ms => last.until_ms = until_ms,
            _ => spans.push(FaultSpan { from_ms, until_ms }),
        }
    }
    spans
}

/// The accounts whose recorded `healthy` gauge was 0 at least once, with the
/// number of samples at 0: the only fault evidence the recording holds (it has
/// no standing and no 403 fault). Empty when every account stayed healthy.
pub fn unhealthy_accounts(recording: &Recording) -> Vec<(String, String, usize)> {
    recording
        .series()
        .filter(|(key, _)| key.metric == Metric::Healthy)
        .map(|(key, samples)| {
            (
                key.agent.clone(),
                key.account.clone(),
                samples.values().filter(|v| **v < 0.5).count(),
            )
        })
        .filter(|(_, _, zeros)| *zeros > 0)
        .collect()
}

/// Replays the production detector over `recording`.
///
/// Every account that has the window series of `definition` is cut into its
/// history ([`Recording::loss_history`]), given the fault spans `evidence`
/// yields, and run through [`detect_windows`] with the recording's last
/// sample as the clock. A window observed for less than
/// `definition.min_observed_seconds` is left out.
pub fn replay_ull(
    recording: &Recording,
    definition: &BacktestDefinition,
    evidence: FaultEvidence,
) -> Result<BacktestReport, BacktestError> {
    let (_, last_sample) = recording.time_range().ok_or(BacktestError::EmptyRecording)?;
    let clock = FixedClock::new(last_sample * 1000);
    let mut windows = Vec::new();
    for (account, agent) in recording.accounts_with_window(&definition.window, &definition.scope) {
        let mut history =
            recording.loss_history(&account, &agent, &definition.window, &definition.scope);
        if evidence == FaultEvidence::HealthGauge {
            history.faults = unhealthy_spans(recording, &account, &agent)
                .into_iter()
                // Only a fault covering the window's final fresh stretch makes
                // it unreachable at the rollover (the detector tests the end
                // instant; widening each span by the freshness window turns
                // "unhealthy in the last six hours" into that test).
                .map(|span| FaultSpan {
                    from_ms: span.from_ms,
                    until_ms: span.until_ms + READING_FRESHNESS_MS,
                })
                .collect();
        }
        // The observation of a window: last minus first sample of its readings.
        let instances = recording.windows(&account, &agent, &definition.window, &definition.scope);
        for ended in detect_windows(&history, &NoStandingSource, &clock)? {
            let observed_seconds = instances
                .iter()
                .find(|i| (i.reset_at * 1000.0).round() as i64 == ended.reset_at_ms)
                .map_or(0, |i| i.observed_seconds());
            if observed_seconds >= definition.min_observed_seconds {
                windows.push(BacktestWindow {
                    ended,
                    observed_seconds,
                });
            }
        }
    }
    windows.sort_by(|a, b| {
        a.ended
            .ended_at_ms
            .cmp(&b.ended.ended_at_ms)
            .then_with(|| a.ended.account.cmp(&b.ended.account))
    });
    Ok(BacktestReport {
        definition: definition.clone(),
        fault_evidence: evidence,
        last_sample,
        windows,
    })
}

#[cfg(test)]
mod tests {
    //! These tests run the backtest over the recorded EWS2 fixture and over
    //! that same fixture with one account's `healthy` series replaced. There
    //! are no mocks: the detector, the replay reader and the fixture are the
    //! production ones. The one edit (the `healthy` series) is the only way to
    //! exercise the fault evidence, because the recording has no fault in it.
    //!
    //! The pinned figures are what the tool computes. They are checked
    //! against the raw fixture by an independent script (see the research
    //! report `docs/research/2026-11-16-ULL-Backtest-EWS2.md`).
    //!
    //! The recording has 7 windows that ended below 100% and were never
    //! limited, but three of them left only 4%, 3% and 1% unspent, so 4 are
    //! loss windows at the 5% threshold (LD-1). The spec says 4 of 47 since
    //! the manager's amendment LD-7 (2026-11-16); the 7 is the count at any
    //! unspent share.

    use super::*;
    use crate::replay::recorded_fixture_path;
    use std::io::Read;

    fn fixture() -> Recording {
        Recording::open(&recorded_fixture_path()).expect("the recorded fixture opens")
    }

    /// The fixture's JSONL with the `healthy` series of `acct-025` replaced
    /// by three zero samples ending three hours before the end of its
    /// weekly window (reset 1794502800, a loss window of 31% unspent).
    fn fixture_with_acct_025_unhealthy_at_its_rollover() -> Recording {
        let mut text = String::new();
        flate2::read::GzDecoder::new(
            std::fs::File::open(recorded_fixture_path()).expect("fixture file"),
        )
        .read_to_string(&mut text)
        .expect("fixture decompresses");
        let mut replaced = 0;
        let lines: Vec<String> = text
            .lines()
            .map(|line| {
                let mut value: serde_json::Value = serde_json::from_str(line).expect("json line");
                if value["metric"] == "healthy"
                    && value["account"] == "acct-025"
                    && value["agent"] == "claude"
                {
                    replaced += 1;
                    // Samples sit 30 s past a 300 s boundary in this fixture.
                    value["runs"] = serde_json::json!([[1_794_502_800 - 3 * 3600 + 30, 3, 0]]);
                }
                value.to_string()
            })
            .collect();
        assert_eq!(replaced, 1, "exactly one healthy series was replaced");
        Recording::from_reader(lines.join("\n").as_bytes()).expect("edited fixture parses")
    }

    #[test]
    fn replay_visits_the_47_windows_and_finds_4_loss_windows() {
        let report = replay_ull(
            &fixture(),
            &BacktestDefinition::default(),
            FaultEvidence::None,
        )
        .unwrap();
        let counts = report.counts();
        assert_eq!(
            counts.completed, 47,
            "all 47 observed weekly windows are visited"
        );
        assert_eq!(
            counts.loss, 4,
            "4 at the 5% threshold (the recorded baseline's 7 includes 3 under it)"
        );
        assert_eq!(counts.unreachable, 0);
        let limited = report.windows.iter().filter(|w| w.ended.outcome == Outcome::Limited).count();
        assert_eq!(limited, 40, "the recorded baseline's limited windows");
        // Vacuity guard: every window was observed for at least the minimum.
        assert!(report.windows.iter().all(|w| w.observed_seconds >= 86_400));
        // The four loss windows leave 31%, 22%, 15% and 8% unspent (0.76);
        // with the three under the threshold (4%, 3%, 1%) the sum is the
        // baseline's 0.84.
        assert!((report.loss_account_weeks() - 0.76).abs() < 1e-9);
        let mut shares: Vec<f64> = report
            .windows
            .iter()
            .filter(|w| w.ended.outcome == Outcome::Loss)
            .filter_map(|w| w.ended.unspent)
            .collect();
        shares.sort_by(f64::total_cmp);
        for (got, want) in shares.iter().zip([0.08, 0.15, 0.22, 0.31]) {
            assert!((got - want).abs() < 0.005, "share {got} vs {want}");
        }
        let unspent_below_never_limited: f64 = report
            .windows
            .iter()
            .filter(|w| matches!(w.ended.outcome, Outcome::Loss | Outcome::Spent))
            .filter_map(|w| w.ended.unspent)
            .sum();
        assert!((unspent_below_never_limited - 0.84).abs() < 0.005);
    }

    #[test]
    fn the_limited_window_without_a_late_reading_is_limited() {
        // acct-011 was limited early and its last reading is 54 hours before
        // its reset. A recorded limit holds to the window's end (LD-12), so the
        // detector counts it with the EWS2 baseline's 40 limited windows.
        let report = replay_ull(
            &fixture(),
            &BacktestDefinition::default(),
            FaultEvidence::None,
        )
        .unwrap();
        let count = |outcome| report.windows.iter().filter(|w| w.ended.outcome == outcome).count();
        assert_eq!(count(Outcome::Limited), 40);
        assert_eq!(count(Outcome::Unknown), 0);
        assert_eq!(count(Outcome::Spent), 3);
        let early: Vec<_> =
            report.windows.iter().filter(|w| w.ended.account == "acct-011").collect();
        assert_eq!(early.len(), 1);
        assert_eq!(early[0].ended.outcome, Outcome::Limited);
        // That last reading showed it used up, which holds to the end too.
        assert_eq!(early[0].ended.unspent, Some(0.0));
    }

    #[test]
    fn the_recording_has_no_fault_evidence_so_with_and_without_agree() {
        let recording = fixture();
        assert!(unhealthy_accounts(&recording).is_empty());
        let definition = BacktestDefinition::default();
        let none = replay_ull(&recording, &definition, FaultEvidence::None).unwrap();
        let gauge = replay_ull(&recording, &definition, FaultEvidence::HealthGauge).unwrap();
        assert_eq!(none.windows, gauge.windows);
        assert_eq!(gauge.without_unreachable(), gauge.counts());
    }

    #[test]
    fn an_unhealthy_account_at_its_rollover_is_unreachable_and_leaves_the_without_figure() {
        let recording = fixture_with_acct_025_unhealthy_at_its_rollover();
        assert_eq!(
            unhealthy_accounts(&recording),
            vec![("claude".to_string(), "acct-025".to_string(), 3)]
        );
        let definition = BacktestDefinition::default();
        let reachable = replay_ull(&recording, &definition, FaultEvidence::None).unwrap();
        assert_eq!(
            reachable.counts().loss,
            4,
            "no evidence: the window stays a loss"
        );

        let gauge = replay_ull(&recording, &definition, FaultEvidence::HealthGauge).unwrap();
        let with = gauge.counts();
        assert_eq!((with.completed, with.loss, with.unreachable), (47, 3, 1));
        let without = gauge.without_unreachable();
        assert_eq!(
            (without.completed, without.loss, without.unreachable),
            (46, 3, 0)
        );
        assert!(
            (gauge.loss_account_weeks() - 0.45).abs() < 1e-9,
            "0.76 less acct-025's 0.31"
        );
    }

    #[test]
    fn the_table_has_one_cell_per_window_and_sorts_by_loss() {
        let report = replay_ull(
            &fixture(),
            &BacktestDefinition::default(),
            FaultEvidence::None,
        )
        .unwrap();
        let table = report.table();
        assert_eq!(table.weeks, 2);
        assert_eq!(table.rows.len(), 29);
        let cells: usize = table.rows.iter().map(|r| r.cells.iter().flatten().count()).sum();
        assert_eq!(cells, 47, "every completed window is in exactly one cell");
        let names: Vec<_> = table.rows.iter().take(4).map(|r| r.account.as_str()).collect();
        assert_eq!(
            names,
            [
                "claude:acct-025",
                "claude:acct-009",
                "claude:acct-015",
                "claude:acct-010"
            ]
        );
        assert!(table.rows.windows(2).all(|pair| pair[0].loss >= pair[1].loss));
        assert!(table.rows.iter().skip(4).all(|r| r.loss == 0.0));
    }

    #[test]
    fn markdown_reports_both_figures_and_marks_loss_windows() {
        let report = replay_ull(
            &fixture(),
            &BacktestDefinition::default(),
            FaultEvidence::None,
        )
        .unwrap();
        let text = report.to_markdown();
        assert!(
            text.contains("| with the unreachable windows | 47 | 4 | 0 |"),
            "{text}"
        );
        assert!(
            text.contains("| without the unreachable windows | 47 | 4 | 0 |"),
            "{text}"
        );
        assert!(text.contains("_31%_"), "{text}");
        assert!(text.contains("| claude:acct-011 | L |"), "{text}");
    }

    #[test]
    fn an_empty_recording_is_refused() {
        let header = r#"{"kind":"header","format":"ah-ews-recorded-series","version":1,"step_seconds":300,"start":0,"end":0}"#;
        let recording = Recording::from_reader(header.as_bytes()).expect("header only parses");
        let error = replay_ull(
            &recording,
            &BacktestDefinition::default(),
            FaultEvidence::None,
        )
        .expect_err("nothing to replay");
        assert!(matches!(error, BacktestError::EmptyRecording));
    }

    #[test]
    fn a_longer_minimum_observation_drops_windows() {
        let recording = fixture();
        let definition = BacktestDefinition {
            min_observed_seconds: 0,
            ..BacktestDefinition::default()
        };
        let all = replay_ull(&recording, &definition, FaultEvidence::None).unwrap();
        assert_eq!(
            all.counts().completed,
            51,
            "the 4 windows seen under a day come back"
        );
    }
}
