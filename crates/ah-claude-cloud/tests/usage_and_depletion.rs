// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Usage readings and the depletion policy of the CLD-M3 launcher, through
//! the crate's public API (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Usage readings", § "`ah cloud preflight` (CLD-AREQ5)" (its
//! "Calibrating the session share") and § "Depletion policy (CLD-AREQ10)"):
//! when a `rate_limit_info` is a reading, which of two readings is the
//! account's, how the session share is calibrated from the launches, and how
//! a refusal names each excluded account's reason.
//!
//! # Mocks
//!
//! None: the functions tested are pure. Time is the explicit
//! `observed_at_ms` / `now_ms` the API takes, never the clock. The inputs are
//! hand-made: a `rate_limit_info` in the shape of the sessions'
//! `rate_limit_event`s (§ Verified programmatic surface), and usage records
//! and launches in the shapes the registry and the device's `cloud_launches`
//! table hold (§ Records in the registry, § Device tables). Utilizations are
//! multiples of 1/128, exact in binary floating point, so calibrated shares
//! compare exactly.

use ah_claude_cloud::depletion::{
    AccountInput, DEFAULT_MAX_RUNNING_PER_ACCOUNT, Decision, DepletionPolicy, Excluded,
    choose_account,
};
use ah_claude_cloud::usage::{
    DEFAULT_HEADROOM_FLOOR, DEFAULT_SESSION_SHARE, LaunchUsage, SessionShare,
    calibrate_session_share, newer_reading, reading_from_rate_limit_info,
};
use ah_domain_types::cloud_account::{CloudAccountUsageRecord, CloudUsageWindow};
use serde_json::json;

/// A fixed moment (2027-01-15, epoch ms): no test reads the clock.
const NOW: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// A window used `utilization` of the way to its limit, resetting at
/// `resets_at_ms`, with the status `allowed`.
fn window(utilization: f64, resets_at_ms: i64) -> CloudUsageWindow {
    CloudUsageWindow {
        utilization,
        resets_at_ms: Some(resets_at_ms),
        status: "allowed".to_owned(),
    }
}

/// A reading of `acct-a` from `source`, observed at `observed_at_ms`, of an
/// account without a five-hour cap (a `seven_day` window only).
fn reading(source: &str, observed_at_ms: i64) -> CloudAccountUsageRecord {
    CloudAccountUsageRecord {
        account: "acct-a".to_owned(),
        host: "host-1".to_owned(),
        observed_at_ms,
        source: source.to_owned(),
        five_hour: None,
        seven_day: Some(window(0.5, NOW + 3 * DAY)),
    }
}

/// An account with a fresh passing preflight, under its cap, not waiting on
/// its limit, with a reading observed a minute before `NOW` whose windows
/// are used `five_hour` and `seven_day` of the way.
fn account(label: &str, five_hour: f64, seven_day: f64) -> AccountInput {
    AccountInput {
        account: label.to_owned(),
        preflight_fresh_pass: true,
        waiting_limit: false,
        reading: Some(CloudAccountUsageRecord {
            account: label.to_owned(),
            five_hour: Some(window(five_hour, NOW + 2 * HOUR)),
            seven_day: Some(window(seven_day, NOW + 3 * DAY)),
            ..reading("session:session_01Policy", NOW - MINUTE)
        }),
        floor: DEFAULT_HEADROOM_FLOOR,
        grant_expires_at_ms: None,
        running_sessions: 0,
        max_running: DEFAULT_MAX_RUNNING_PER_ACCOUNT,
    }
}

/// One launch decided by the reading observed at `observed_at_ms`: its
/// `seven_day` window used `used_128ths` / 128 and resetting at
/// `resets_at_ms`.
fn launch(observed_at_ms: i64, used_128ths: u32, resets_at_ms: i64) -> LaunchUsage {
    LaunchUsage {
        observed_at_ms,
        utilization: f64::from(used_128ths) / 128.0,
        resets_at_ms,
    }
}

/// A `rate_limit_info` naming only one of the two windows is a reading: an
/// account without a five-hour cap reports its `seven_day` window alone, and
/// is decided on it (§ Usage readings). Only a `unifiedWindows` that names
/// neither window (with a numeric utilization) gives no reading.
#[test]
fn a_rate_limit_info_naming_one_window_is_a_reading() {
    let weekly_only = json!({"status": "allowed", "unifiedWindows": {
        "seven_day": {"utilization": 0.25, "resetsAt": 1_800_086_400_i64, "status": "allowed"}}});
    let got = reading_from_rate_limit_info(&weekly_only, "acct-a", "host-1", NOW, "session:s1")
        .expect("a seven_day window alone is a reading");
    assert_eq!(
        got,
        CloudAccountUsageRecord {
            account: "acct-a".to_owned(),
            host: "host-1".to_owned(),
            observed_at_ms: NOW,
            source: "session:s1".to_owned(),
            five_hour: None,
            seven_day: Some(window(0.25, 1_800_086_400_000)),
        }
    );

    let five_hour_only = json!({"unifiedWindows": {"five_hour": {"utilization": 0.5}}});
    let got = reading_from_rate_limit_info(&five_hour_only, "acct-a", "host-1", NOW, "session:s1")
        .expect("a five_hour window alone is a reading");
    assert_eq!(
        got.five_hour,
        Some(CloudUsageWindow {
            utilization: 0.5,
            resets_at_ms: None,
            status: String::new(),
        })
    );
    assert_eq!(got.seven_day, None);

    let neither = json!({"unifiedWindows": {
        "seven_day_overage_included": {"utilization": 0.1},
        "seven_day": {"status": "allowed"}}});
    assert_eq!(
        reading_from_rate_limit_info(&neither, "acct-a", "host-1", NOW, "session:s1"),
        None
    );
}

/// Of an account's two readings (its sessions' newest `rate_limit_event` and
/// `ah account-limits`), the newer is the account's reading, whichever
/// source gives it and in either argument order; a tie keeps the first, and
/// a lone reading is the account's (§ Usage readings).
#[test]
fn the_newer_of_two_readings_is_the_accounts_reading() {
    let older = reading("session:session_01Older", NOW - 10 * MINUTE);
    let newer = reading("account-limits", NOW - MINUTE);
    assert_eq!(
        newer_reading(Some(older.clone()), Some(newer.clone())),
        Some(newer.clone())
    );
    assert_eq!(
        newer_reading(Some(newer.clone()), Some(older.clone())),
        Some(newer)
    );

    let same_moment = reading("account-limits", NOW - 10 * MINUTE);
    assert_eq!(
        newer_reading(Some(older.clone()), Some(same_moment.clone())),
        Some(older.clone()),
        "a tie keeps the first reading"
    );
    assert_eq!(
        newer_reading(Some(same_moment.clone()), Some(older.clone())),
        Some(same_moment)
    );

    assert_eq!(
        newer_reading(None, Some(older.clone())),
        Some(older.clone())
    );
    assert_eq!(newer_reading(Some(older.clone()), None), Some(older));
    assert_eq!(newer_reading(None, None), None);
}

/// Two consecutive readings are of the same `seven_day` window when their
/// `resetsAt` are equal within a minute (§ "`ah cloud preflight`",
/// "Calibrating the session share"): readings whose resets alternate exactly
/// a minute apart give a sample at each rise, and a minute and a millisecond
/// apart they span two windows and give none, so the configured share is
/// used.
#[test]
fn readings_whose_resets_are_a_minute_apart_share_a_weekly_window() {
    let reset = NOW + 3 * DAY;
    // One launch per reading; the rises are 1, 2 and 3 128ths.
    let a_minute_apart = [
        launch(NOW, 0, reset),
        launch(NOW + HOUR, 1, reset + MINUTE),
        launch(NOW + 2 * HOUR, 3, reset),
        launch(NOW + 3 * HOUR, 6, reset + MINUTE),
    ];
    assert_eq!(
        calibrate_session_share(&a_minute_apart, DEFAULT_SESSION_SHARE),
        SessionShare {
            value: 2.0 / 128.0,
            source: "calibrated from 3 samples".to_owned(),
        }
    );

    let past_a_minute_apart = [
        launch(NOW, 0, reset),
        launch(NOW + HOUR, 1, reset + MINUTE + 1),
        launch(NOW + 2 * HOUR, 3, reset),
        launch(NOW + 3 * HOUR, 6, reset + MINUTE + 1),
    ];
    assert_eq!(
        calibrate_session_share(&past_a_minute_apart, DEFAULT_SESSION_SHARE),
        SessionShare {
            value: DEFAULT_SESSION_SHARE,
            source: "configured".to_owned(),
        }
    );
}

/// The calibrated share is the median of the samples
/// (§ "`ah cloud preflight`", "Calibrating the session share"); with an even
/// number of samples that is the mean of the two middle ones. Here two
/// launches on the first reading and one on each later reading give the
/// samples 8/2, 1, 3 and 2 (in 128ths), whose median is 2.5/128.
#[test]
fn an_even_number_of_samples_takes_the_mean_of_the_middle_two() {
    let reset = NOW + 3 * DAY;
    let launches = [
        launch(NOW, 0, reset),
        launch(NOW, 0, reset),
        launch(NOW + HOUR, 8, reset),
        launch(NOW + 2 * HOUR, 9, reset),
        launch(NOW + 3 * HOUR, 12, reset),
        launch(NOW + 4 * HOUR, 14, reset),
    ];
    assert_eq!(
        calibrate_session_share(&launches, DEFAULT_SESSION_SHARE),
        SessionShare {
            value: 2.5 / 128.0,
            source: "calibrated from 4 samples".to_owned(),
        }
    );
}

/// When no account can be drained, the answer names every account, sorted,
/// with the reason it was excluded (§ "Depletion policy (CLD-AREQ10)",
/// `NoneUsable(reasons)`), and each reason reads as a line of its own that
/// names it: the preflight, the limit, the cap, and for a window at the floor
/// that window, so a refused `launch --account auto` says what stopped each
/// account.
#[test]
fn each_excluded_account_is_named_with_a_one_line_reason() {
    let accounts = [
        account("acct-weekly", 0.1, 0.97),
        AccountInput {
            waiting_limit: true,
            ..account("acct-waiting", 0.1, 0.1)
        },
        AccountInput {
            preflight_fresh_pass: false,
            ..account("acct-no-preflight", 0.1, 0.1)
        },
        account("acct-five-hour", 0.97, 0.1),
        AccountInput {
            running_sessions: DEFAULT_MAX_RUNNING_PER_ACCOUNT,
            ..account("acct-capped", 0.1, 0.1)
        },
    ];
    let reasons = match choose_account(&accounts, NOW, &DepletionPolicy::default()) {
        Decision::NoneUsable(reasons) => reasons,
        other => panic!("every account is excluded, got {other:?}"),
    };
    assert_eq!(
        reasons,
        [
            ("acct-capped".to_owned(), Excluded::AtCap),
            ("acct-five-hour".to_owned(), Excluded::AtFloor("five_hour")),
            ("acct-no-preflight".to_owned(), Excluded::NoFreshPreflight),
            ("acct-waiting".to_owned(), Excluded::WaitingLimit),
            ("acct-weekly".to_owned(), Excluded::AtFloor("seven_day")),
        ]
    );

    let lines: Vec<String> = reasons.iter().map(|(_, why)| why.describe()).collect();
    for (line, word) in lines.iter().zip(["cap", "five_hour", "preflight", "limit", "seven_day"]) {
        assert!(
            line.contains(word) && !line.contains(['\n', '\r']),
            "{line:?} is not one line naming {word}"
        );
    }
    let mut distinct = lines.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        lines.len(),
        "two reasons read alike: {lines:?}"
    );
}
