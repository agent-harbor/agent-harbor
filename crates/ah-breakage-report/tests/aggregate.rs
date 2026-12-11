// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hourly aggregation is bounded and deterministic
//! (`specs/Breakage-Ingestion-API.md` § Aggregation), milestone BI1b.
//!
//! # Mocks
//!
//! None. Time is a manual clock (a `Cell` behind the crate's `Clock` trait),
//! which the spec prescribes for hour windows (§ Tests and fixtures, "Time")
//! so the test crosses hours without waiting. Every report is checked with
//! the real validator.

mod common;

use std::cell::Cell;
use std::sync::OnceLock;

use ah_breakage_report::{
    AggregatorStats, BreakageEvent, ChangedField, Clock, Component, ErrorClass, Expected,
    FieldPath, HourlyAggregator, MAX_KEYS_PER_HOUR, MAX_UNSENT_REPORTS, Observed, OsFamily,
    RecordOutcome, ReportingClient, SystemClock, ValidatedReport, format_window_start,
    parse_window_start, validate_report_at,
};
use common::{TestLog, leak_key};

struct ManualClock(Cell<i64>);

impl ManualClock {
    fn set(&self, unix: i64) {
        self.0.set(unix);
    }
}

impl Clock for ManualClock {
    fn now_unix(&self) -> i64 {
        self.0.get()
    }
}

fn hour(text: &str) -> i64 {
    parse_window_start(text).expect("a whole hour")
}

/// A distinct, valid event per `index` (0..36): a missing member named from
/// two word lists.
fn event(index: usize) -> BreakageEvent {
    const FIRST: [&str; 4] = ["used", "limit", "reset", "window"];
    const SECOND: [&str; 9] = [
        "total",
        "daily",
        "weekly",
        "monthly",
        "hourly",
        "current",
        "remaining",
        "percent",
        "seconds",
    ];
    // `push_key` takes only a `&'static str`; the 36 names are leaked once.
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        FIRST
            .iter()
            .flat_map(|first| {
                SECOND.iter().map(move |second| leak_key(format!("{first}_{second}")))
            })
            .collect()
    });
    let name = names[index];
    BreakageEvent::builder(
        "account-limits",
        "anthropic",
        "provider_api",
        "anthropic.oauth_usage",
    )
    .variant("v1")
    .error_class(ErrorClass::MissingField)
    .changed_field(
        ChangedField::expected(FieldPath::root().push_key(name), Expected::Number)
            .observed(Observed::Missing),
    )
    .build()
    .expect("a valid event")
}

fn daemon() -> ReportingClient {
    ReportingClient::new("0.7.3", Component::Daemon, OsFamily::Linux).expect("valid")
}

fn drain(aggregator: &mut HourlyAggregator<&ManualClock>) -> Vec<ValidatedReport> {
    std::iter::from_fn(|| aggregator.pop_unsent()).collect()
}

fn bytes(reports: &[ValidatedReport]) -> Vec<Vec<u8>> {
    reports.iter().map(|r| r.to_json_bytes().expect("serializes")).collect()
}

/// A scenario over three hours: repeated and distinct keys, two clients,
/// an overflow, with distinct keys first seen in `order`.
fn scenario(order: &[usize]) -> (Vec<Vec<u8>>, AggregatorStats) {
    let start = hour("2026-10-23T14:00:00Z");
    let clock = ManualClock(Cell::new(start));
    let mut aggregator = HourlyAggregator::new(&clock);
    let proxy = ReportingClient::new("0.7.3", Component::Proxy, OsFamily::Linux).expect("valid");
    for (step, &index) in order.iter().enumerate() {
        clock.set(start + 10 + step as i64);
        aggregator.record(&event(index), &daemon());
        aggregator.record(&event(index), &daemon());
    }
    clock.set(start + 3000);
    for _ in 0..150 {
        aggregator.record(&event(0), &proxy);
    }
    clock.set(start + 3600 + 5);
    aggregator.record(&event(1), &daemon());
    clock.set(start + 3 * 3600);
    aggregator.close_elapsed();
    (bytes(&drain(&mut aggregator)), aggregator.stats())
}

#[test]
fn test_bi1b_aggregation_is_bounded_per_hour() {
    let mut log = TestLog::create("test_bi1b_aggregation_is_bounded_per_hour");
    let h14 = hour("2026-10-23T14:00:00Z");
    let clock = ManualClock(Cell::new(h14));
    let mut aggregator = HourlyAggregator::new(&clock);

    // 1,000 identical events in one hour: one report with occurrences 1000.
    for second in 0..1000 {
        clock.set(h14 + second * 3);
        let outcome = aggregator.record(&event(0), &daemon());
        assert_eq!(
            outcome,
            if second == 0 {
                RecordOutcome::NewKey
            } else {
                RecordOutcome::Counted
            }
        );
    }
    // The hour has not ended: nothing closes.
    clock.set(h14 + 3599);
    assert_eq!(aggregator.close_elapsed(), 0);
    assert_eq!(aggregator.unsent().len(), 0);

    // The clock crosses the hour: the next event closes 14:00 first and is
    // counted in 15:00. 12 identical events there yield occurrences 10.
    let h15 = h14 + 3600;
    for second in 0..12 {
        clock.set(h15 + second);
        aggregator.record(&event(1), &daemon());
    }
    let first = drain(&mut aggregator);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].report().window_start, "2026-10-23T14:00:00Z");
    assert_eq!(first[0].report().occurrences, 1000);
    assert_eq!(first[0].report().changed_fields[0].path, "used_total");
    clock.set(h15 + 3600);
    assert_eq!(aggregator.close_elapsed(), 1);
    let second = drain(&mut aggregator);
    assert_eq!(second[0].report().window_start, "2026-10-23T15:00:00Z");
    assert_eq!(second[0].report().occurrences, 10);
    assert_eq!(aggregator.close_elapsed(), 0, "nothing open");

    // A 33rd distinct key in one hour is counted as overflow and dropped;
    // keys already seen keep counting.
    let h17 = h14 + 3 * 3600;
    clock.set(h17);
    for index in 0..MAX_KEYS_PER_HOUR {
        assert_eq!(
            aggregator.record(&event(index), &daemon()),
            RecordOutcome::NewKey
        );
    }
    assert_eq!(
        aggregator.record(&event(MAX_KEYS_PER_HOUR), &daemon()),
        RecordOutcome::Overflow
    );
    assert_eq!(
        aggregator.record(&event(MAX_KEYS_PER_HOUR + 1), &daemon()),
        RecordOutcome::Overflow
    );
    // The same event from another client is another key, so it overflows too.
    let gui = ReportingClient::new("0.7.3", Component::Gui, OsFamily::Macos).expect("valid");
    assert_eq!(aggregator.record(&event(0), &gui), RecordOutcome::Overflow);
    for _ in 0..9 {
        assert_eq!(
            aggregator.record(&event(5), &daemon()),
            RecordOutcome::Counted
        );
    }
    assert_eq!(aggregator.open_keys(), MAX_KEYS_PER_HOUR);
    assert_eq!(aggregator.stats().overflow_events, 3);
    clock.set(h17 + 3600);
    assert_eq!(aggregator.close_elapsed(), MAX_KEYS_PER_HOUR);
    let full_hour = drain(&mut aggregator);
    assert_eq!(full_hour.len(), MAX_KEYS_PER_HOUR);
    let tens: Vec<_> = full_hour.iter().filter(|r| r.report().occurrences == 10).collect();
    assert_eq!(tens.len(), 1, "event 5 was counted 10 times");
    assert_eq!(tens[0].report().changed_fields[0].path, "used_current");

    // The 257th unsent report drops the oldest.
    let start = h14 + 24 * 3600;
    for step in 0..=MAX_UNSENT_REPORTS as i64 {
        clock.set(start + step * 3600);
        aggregator.record(&event(2), &daemon());
    }
    clock.set(start + (MAX_UNSENT_REPORTS as i64 + 1) * 3600);
    aggregator.close_elapsed();
    assert_eq!(aggregator.unsent().len(), MAX_UNSENT_REPORTS);
    assert_eq!(aggregator.stats().dropped_queue_full, 1);
    let dropped = aggregator.take_dropped();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].report().window_start, "2026-10-24T14:00:00Z");
    assert_eq!(
        aggregator.unsent().next().map(|r| r.report().window_start.clone()).as_deref(),
        Some("2026-10-24T15:00:00Z"),
        "the oldest remaining is the second hour"
    );
    assert!(aggregator.take_dropped().is_empty(), "drained");
    for report in aggregator.unsent() {
        let now = report.window_start_unix() + 3600;
        assert!(validate_report_at(&report.to_json_bytes().expect("serializes"), now).is_ok());
    }
    drain(&mut aggregator);

    // A window closed more than 7 days after it ended (a long suspend) is
    // refused by the validator and counted, never queued.
    let late = start + 400 * 3600;
    clock.set(late);
    aggregator.record(&event(3), &daemon());
    clock.set(late + 8 * 24 * 3600);
    assert_eq!(aggregator.close_elapsed(), 0);
    assert_eq!(aggregator.stats().refused_at_close, 1);

    // Two runs over the same events produce byte-identical reports, and so
    // does a run that first sees the distinct keys in another order.
    let order: Vec<usize> = (0..34).collect();
    let (first_run, first_stats) = scenario(&order);
    let (second_run, second_stats) = scenario(&order);
    assert_eq!(first_run, second_run);
    assert_eq!(first_stats, second_stats);
    // Which 32 keys get in depends on arrival order, so compare the order
    // invariance on a scenario within the bound.
    let within: Vec<usize> = (0..MAX_KEYS_PER_HOUR - 1).collect();
    let mut within_shuffled = within.clone();
    within_shuffled.reverse();
    assert_eq!(scenario(&within).0, scenario(&within_shuffled).0);
    log.line(format!(
        "scenario: {} reports, stats {first_stats:?}; first report {}",
        first_run.len(),
        String::from_utf8_lossy(&first_run[0])
    ));
    // 32 keys in 14:00 (two of 34 daemon keys overflow, and the proxy key
    // too), one in 15:00.
    assert_eq!(first_run.len(), MAX_KEYS_PER_HOUR + 1);
    assert_eq!(first_stats.overflow_events, 4 + 150);
}

/// `SystemClock` is the system's UTC clock in Unix seconds (spec § Aggregation:
/// the aggregator's injected `Clock`; `SystemClock` is the production one). It
/// is compared with `SystemTime` read around it, with a generous tolerance so
/// that a clock step between the reads cannot fail the test.
#[test]
fn test_bi1b_system_clock_reads_the_system_time() {
    let mut log = TestLog::create("test_bi1b_system_clock_reads_the_system_time");
    let system_now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_secs()
    };
    let before = i64::try_from(system_now()).expect("fits i64");
    let read = SystemClock.now_unix();
    let after = i64::try_from(system_now()).expect("fits i64");
    log.line(format!("before {before} read {read} after {after}"));
    assert!(
        (before - 300..=after + 300).contains(&read),
        "SystemClock is the system time; see {}",
        log.location()
    );
    // A reference to the clock (the blanket impl the aggregator uses when it
    // borrows its clock) reads the same time.
    fn now_through<C: Clock>(clock: C) -> i64 {
        clock.now_unix()
    }
    let borrowed: &SystemClock = &SystemClock;
    assert!((before - 300..=after + 300).contains(&now_through(borrowed)));
}

/// `format_window_start` names the right calendar hour for every day of a
/// whole 400-year Gregorian cycle (spec § Fields: `window_start` is exactly
/// `YYYY-MM-DDTHH:00:00Z`, a real UTC hour). The cycle starts on 2000-03-01,
/// so it crosses every kind of year: leap, common, the skipped leap day of
/// 2100, 2200 and 2300 and the kept one of 2400. Each day's midnight and last
/// hour must parse back to the same instant, and fixed dates (computed
/// independently) must print as themselves.
#[test]
fn test_bi1b_window_start_names_every_day_of_a_gregorian_cycle() {
    let mut log = TestLog::create("test_bi1b_window_start_names_every_day_of_a_gregorian_cycle");
    let cycle_start = hour("2000-03-01T00:00:00Z");
    assert_eq!(cycle_start, 951_868_800, "2000-03-01 in Unix seconds");
    let mut mismatches = 0usize;
    for day in 0..146_097i64 {
        for hour_of_day in [0, 23] {
            let instant = cycle_start + day * 86_400 + hour_of_day * 3600;
            let text = format_window_start(instant);
            let back = text.as_deref().and_then(parse_window_start);
            if back != Some(instant) {
                mismatches += 1;
                if mismatches <= 5 {
                    log.line(format!(
                        "{instant}: formatted {text:?}, parsed back {back:?}"
                    ));
                }
            }
        }
    }
    assert_eq!(
        mismatches,
        0,
        "every hour round-trips; see {}",
        log.location()
    );
    // Dates on both sides of the century rules, from an independent calendar.
    for (instant, expected) in [
        (0, "1970-01-01T00:00:00Z"),
        (951_782_400, "2000-02-29T00:00:00Z"),
        (951_868_800, "2000-03-01T00:00:00Z"),
        (4_107_456_000, "2100-02-28T00:00:00Z"),
        (4_107_542_400, "2100-03-01T00:00:00Z"),
        (13_574_563_200, "2400-02-29T00:00:00Z"),
        (-2_203_891_200, "1900-03-01T00:00:00Z"),
        (-11_670_912_000, "1600-03-01T00:00:00Z"),
    ] {
        assert_eq!(
            format_window_start(instant).as_deref(),
            Some(expected),
            "{instant}; see {}",
            log.location()
        );
    }
}

/// Reports pushed out of a full queue are kept for the local log, oldest
/// first, up to 256 (spec § Aggregation: "When full, the oldest is dropped
/// and logged locally as `dropped_queue_full`"; "Reports dropped from a full
/// queue are kept for the local log (`take_dropped`, at most 256)"). Every
/// dropped report must be handed over, not just the last one, and the list
/// itself stays bounded when nobody takes it.
#[test]
fn test_bi1b_full_queue_hands_every_dropped_report_to_the_log() {
    let mut log = TestLog::create("test_bi1b_full_queue_hands_every_dropped_report_to_the_log");
    let start = hour("2026-10-23T14:00:00Z");
    let clock = ManualClock(Cell::new(start));
    let mut aggregator = HourlyAggregator::new(&clock);
    // One report per hour: `hours` windows, closed one by one.
    let fill = |aggregator: &mut HourlyAggregator<&ManualClock>, first: i64, hours: i64| {
        for step in 0..hours {
            clock.set(first + step * 3600);
            aggregator.record(&event(2), &daemon());
        }
        clock.set(first + hours * 3600);
        aggregator.close_elapsed();
    };

    // Three reports more than the queue holds: the three oldest are dropped,
    // and all three are kept for the log, in the order they were dropped.
    fill(&mut aggregator, start, MAX_UNSENT_REPORTS as i64 + 3);
    assert_eq!(aggregator.unsent().len(), MAX_UNSENT_REPORTS);
    assert_eq!(aggregator.stats().dropped_queue_full, 3);
    let dropped: Vec<String> = aggregator
        .take_dropped()
        .iter()
        .map(|report| report.report().window_start.clone())
        .collect();
    log.line(format!("dropped after 3 overflows: {dropped:?}"));
    assert_eq!(
        dropped,
        [
            "2026-10-23T14:00:00Z",
            "2026-10-23T15:00:00Z",
            "2026-10-23T16:00:00Z"
        ],
        "every dropped report is kept, oldest first; see {}",
        log.location()
    );
    drain(&mut aggregator);

    // 300 overflows that nobody takes: the log list keeps the newest 256.
    let later = start + 1000 * 3600;
    fill(&mut aggregator, later, MAX_UNSENT_REPORTS as i64 + 300);
    assert_eq!(aggregator.stats().dropped_queue_full, 3 + 300);
    let dropped = aggregator.take_dropped();
    log.line(format!(
        "dropped after 300 more overflows: {}",
        dropped.len()
    ));
    assert_eq!(
        dropped.len(),
        MAX_UNSENT_REPORTS,
        "bounded; see {}",
        log.location()
    );
    // The 300 dropped windows are `later + 0h ..= later + 299h`; the oldest 44
    // made room for newer ones.
    assert_eq!(dropped[0].window_start_unix(), later + 44 * 3600);
    assert_eq!(
        dropped[MAX_UNSENT_REPORTS - 1].window_start_unix(),
        later + 299 * 3600
    );
}
