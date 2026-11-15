// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS2: the recorded proxy series reproduce the `MAS-AREQ7` baseline
//! (`specs/Credentials-Management.md#mas-areq7`, _Baseline_; the input of
//! experiment `X14`, `specs/Account-Selection-Test-Strategy.md` SEL-T-522).
//!
//! The input is the recorded, sanitized fixture of the proxy's
//! `ah_llm_proxy_account_*` gauges, 2026-11-02 08:50 to 2026-11-14 09:00 UTC,
//! at a 5-minute step (`scripts/ews-proxy-series-fixture.py`). It is found
//! through `ah_credentials::replay::recorded_fixture_path()`: the file named by
//! `AH_EWS_RECORDED_FIXTURE`, else
//! `crates/ah-credentials/tests/fixtures/ews/proxy-account-series-2026-11-02.jsonl.gz`.
//! Without it the test fails and says so; it never passes on missing data.
//!
//! Test doubles: none. The fixture is a recording of the production exporter,
//! read by the production reader (`ah_credentials::replay`); no Prometheus is
//! contacted and nothing is mocked.
//!
//! The expected numbers are what the recording shows under the definitions of
//! `compute_baseline` (documented there), not the spec's numbers where they
//! differ: the spec's baseline is the operator's to change, and the
//! differences are named next to each assertion and in the milestone file
//! (`milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`, EWS2).

use std::io::Write;
use std::path::{Path, PathBuf};

use ah_credentials::replay::{
    Baseline, BaselineDefinition, RECORDED_FIXTURE_ENV, Recording, compute_baseline,
    recorded_fixture_path,
};

/// Tolerance of the live-session averages (sessions per account-hour).
const LOAD_TOLERANCE: f64 = 0.05;
/// Tolerance of the unspent account-weeks and the end utilizations.
const SHARE_TOLERANCE: f64 = 0.005;
/// Tolerance of the near-over-far load ratio.
const RATIO_TOLERANCE: f64 = 0.01;

fn log_path(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}-{nanos}.log", std::process::id()))
}

fn describe(baseline: &Baseline) -> String {
    format!(
        "completed {} (full+limited {}, full never limited {}, below never limited {}, below+limited {}), \
         below range {:?}, unspent {:.4} account-weeks, near {:?} per account-hour over {:.1} h, \
         far {:?} over {:.1} h, ratio {:?}",
        baseline.completed.len(),
        baseline.full_and_limited,
        baseline.full_never_limited,
        baseline.below_never_limited,
        baseline.below_and_limited,
        baseline.below_end_utilization_range,
        baseline.unspent_account_weeks,
        baseline.near_reset_load.sessions_per_account_hour(),
        baseline.near_reset_load.account_hours(baseline.step_seconds),
        baseline.far_from_reset_load.sessions_per_account_hour(),
        baseline.far_from_reset_load.account_hours(baseline.step_seconds),
        baseline.load_ratio(),
    )
}

fn assert_close(what: &str, actual: Option<f64>, expected: f64, tolerance: f64, log: &Path) {
    let actual = actual.unwrap_or_else(|| panic!("{what}: no value; log {}", log.display()));
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: {actual} is not {expected} ± {tolerance}; log {}",
        log.display()
    );
}

/// EWS2 verification: replaying the recorded fixture reproduces the baseline
/// counts and the live-session ratio within the stated tolerances.
#[test]
fn test_ews2_replay_reproduces_the_recorded_baseline() {
    let path = recorded_fixture_path();
    assert!(
        path.is_file(),
        "the recorded EWS2 fixture is missing at {}: set {RECORDED_FIXTURE_ENV} to the sanitized \
         fixture (scripts/ews-proxy-series-fixture.py writes it) or commit it at that path",
        path.display()
    );
    let recording = Recording::open(&path).expect("the recorded fixture reads");
    let all = compute_baseline(&recording, &BaselineDefinition::default());
    let a_day = compute_baseline(
        &recording,
        &BaselineDefinition {
            min_observed_seconds: 86_400,
            ..BaselineDefinition::default()
        },
    );

    let log = log_path("ews2-baseline");
    let mut file = std::fs::File::create(&log).expect("create the test log");
    writeln!(file, "fixture {}", path.display()).expect("log");
    writeln!(file, "time range {:?}", recording.time_range()).expect("log");
    writeln!(file, "all completed: {}", describe(&all)).expect("log");
    writeln!(file, "observed at least a day: {}", describe(&a_day)).expect("log");
    for window in &all.completed {
        writeln!(file, "{window:?}").expect("log");
    }
    drop(file);
    let at = |what: &str| format!("{what}; log {}", log.display());

    // The recording: 2026-11-02 08:50:30 to 2026-11-14 09:00:30 UTC.
    assert_eq!(
        recording.time_range(),
        Some((1_793_609_430, 1_794_646_830)),
        "{}",
        at("time range")
    );

    // Every weekly window (account-wide, scope "") whose reset passed inside
    // the recording. The spec says 47, 40 and 7: the recording has 51 such
    // windows, 44 of them at 100% and limited; four of the 51 were observed
    // for less than a day (0.9, 6.0, 21.2 and 21.2 hours) because they reset
    // in the recording's first day, and without them the counts are the
    // spec's (below). No Codex window counts: every Codex weekly reading
    // reports a reset at or before its own sample time.
    assert_eq!(
        all.completed.len(),
        51,
        "{}",
        at("completed weekly windows")
    );
    assert_eq!(
        all.full_and_limited,
        44,
        "{}",
        at("ended at 100% and limited")
    );
    assert_eq!(
        all.below_never_limited,
        7,
        "{}",
        at("ended below 100%, never limited")
    );
    assert_eq!(
        all.full_never_limited,
        0,
        "{}",
        at("ended at 100%, never limited")
    );
    assert_eq!(
        all.below_and_limited,
        0,
        "{}",
        at("ended below 100%, limited")
    );
    assert!(
        all.completed.iter().all(|window| window.agent == "claude"),
        "{}",
        at("only Claude windows complete")
    );
    // The seven below 100%: utilization 0.69 to 0.99 at the end and 0.84
    // account-weeks unspent. The spec says 0.70 and 0.83: one window's last
    // reading before its reset is 0.69, and a reading 30 seconds after the
    // reset, still carrying the passed reset, says 0.70. The end utilization
    // is the last reading before the reset.
    let (low, high) = all.below_end_utilization_range.expect("windows below 100%");
    assert_close(
        "lowest end utilization",
        Some(low),
        0.69,
        SHARE_TOLERANCE,
        &log,
    );
    assert_close(
        "highest end utilization",
        Some(high),
        0.99,
        SHARE_TOLERANCE,
        &log,
    );
    assert_close(
        "unspent account-weeks",
        Some(all.unspent_account_weeks),
        0.84,
        SHARE_TOLERANCE,
        &log,
    );

    // Observed for at least a day: the spec's 47, 40 and 7 (the same seven
    // windows below 100%).
    assert_eq!(
        a_day.completed.len(),
        47,
        "{}",
        at("completed, observed a day")
    );
    assert_eq!(
        a_day.full_and_limited,
        40,
        "{}",
        at("at 100% and limited, observed a day")
    );
    assert_eq!(
        a_day.below_never_limited,
        7,
        "{}",
        at("below 100%, observed a day")
    );
    assert_close(
        "unspent, observed a day",
        Some(a_day.unspent_account_weeks),
        0.84,
        SHARE_TOLERANCE,
        &log,
    );

    // Live sessions per account-hour of Claude accounts under 50% of the
    // weekly quota spent. The spec says 6.9 with under a day to the reset
    // (the recording shows 6.90) and 6.4 with four to seven days left (the
    // recording shows 5.61, over 2,185 account-hours; 46.7 account-hours
    // under a day). Either way the load is flat: the ratio is far
    // below measure (d)'s 2.
    assert_close(
        "sessions per account-hour, under a day to the reset",
        all.near_reset_load.sessions_per_account_hour(),
        6.90,
        LOAD_TOLERANCE,
        &log,
    );
    assert_close(
        "sessions per account-hour, four to seven days left",
        all.far_from_reset_load.sessions_per_account_hour(),
        5.61,
        LOAD_TOLERANCE,
        &log,
    );
    let ratio = all.load_ratio().expect("both load buckets hold samples");
    // 6.896 / 5.608 = 1.2297 (an independent computation from the raw
    // export, 2026-11-14, gave the same four digits). The spec says 1.08.
    assert_close("the load ratio", Some(ratio), 1.23, RATIO_TOLERANCE, &log);
    assert!(
        ratio < 2.0,
        "{}",
        at(&format!("the baseline load ratio {ratio} is below 2"))
    );
}
