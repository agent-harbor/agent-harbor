// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hourly aggregation of breakage events into reports
//! (`specs/Breakage-Ingestion-API.md` § Aggregation).
//!
//! [`HourlyAggregator`] counts events in memory per **aggregation key**: the
//! group key (which covers subsystem, provider, collection path, surface,
//! variant, error class and the shape fingerprint), the hour and the client
//! fields. When the hour has ended, every key becomes one report whose
//! `occurrences` is the count rounded down to a power of ten
//! ([`round_occurrences`]), validated by [`crate::validate_report_at`] and
//! queued as unsent.
//!
//! Bounds:
//!
//! - at most [`MAX_KEYS_PER_HOUR`] (32) distinct keys per hour; an event for a
//!   new key beyond that is counted in [`AggregatorStats::overflow_events`]
//!   and dropped;
//! - at most [`MAX_UNSENT_REPORTS`] (256) unsent reports; when a new report
//!   arrives at a full queue, the oldest is dropped, counted in
//!   [`AggregatorStats::dropped_queue_full`] and handed to the local log
//!   through [`HourlyAggregator::take_dropped`].
//!
//! Time comes from an injected [`Clock`], so tests cross hours
//! deterministically. Closing a window is driven by the caller: every
//! [`HourlyAggregator::record`] first closes a window whose hour has ended,
//! and [`HourlyAggregator::close_elapsed`] closes it without an event. The
//! runtime (BI5) calls the latter at the end of each hour plus its random
//! 0-10 minute delay; scheduling that delay is not this module's concern.
//!
//! The output is deterministic: the same events at the same clock readings
//! produce byte-identical reports, in group-key order within an hour,
//! whatever order the distinct keys first appeared in.
//!
//! Everything is in memory and nothing does I/O; a restart loses the current
//! hour's counts, which the spec accepts.

use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::builder::BreakageEvent;
use crate::fingerprint::{GroupKey, event_group_key};
use crate::schema::{ALLOWED_OCCURRENCES, Component, OsFamily};
use crate::validate::{ValidatedReport, is_release_version, validate_report_at};

/// The most distinct aggregation keys counted in one hour.
pub const MAX_KEYS_PER_HOUR: usize = 32;

/// The most unsent reports held.
pub const MAX_UNSENT_REPORTS: usize = 256;

/// The length of an aggregation window, in seconds.
pub const WINDOW_SECONDS: i64 = 3600;

/// A source of the current time, in Unix seconds. Injected so that tests and
/// the service's clock abstraction control the hour.
pub trait Clock {
    /// The current time, in seconds since 1970-01-01T00:00:00Z.
    fn now_unix(&self) -> i64;
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }
}

impl<C: Clock + ?Sized> Clock for &C {
    fn now_unix(&self) -> i64 {
        (**self).now_unix()
    }
}

/// `count` rounded down to a power of ten, capped at 1000 (spec § Fields:
/// `occurrences`). `None` for zero, which is never reported.
pub fn round_occurrences(count: u64) -> Option<u32> {
    ALLOWED_OCCURRENCES
        .iter()
        .rev()
        .copied()
        .find(|&bucket| count >= u64::from(bucket))
}

/// The start of the hour containing `unix` (floor, also before 1970).
pub fn hour_start(unix: i64) -> i64 {
    unix.div_euclid(WINDOW_SECONDS) * WINDOW_SECONDS
}

/// `hour_unix`, a whole hour, as `window_start` (`YYYY-MM-DDTHH:00:00Z`).
/// `None` when it is not a whole hour or its year is outside 0000-9999,
/// which the format cannot represent.
pub fn format_window_start(hour_unix: i64) -> Option<String> {
    if hour_unix.rem_euclid(WINDOW_SECONDS) != 0 {
        return None;
    }
    let days = hour_unix.div_euclid(86_400);
    let hour = hour_unix.rem_euclid(86_400) / 3600;
    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:00:00Z"))
}

/// The proleptic Gregorian date of `days` since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`, <https://howardhinnant.github.io/date_algorithms.html>),
/// the inverse of the validator's `days_from_civil`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Why a [`ReportingClient`] could not be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    /// The AH version does not match the release version grammar (no build
    /// metadata, at most three digits per component).
    #[error("app version is not a release version")]
    InvalidAppVersion,
}

/// The reporting process, as the `client` object of its reports describes
/// it: the AH release version, the component and the OS family. Its version
/// is grammar-checked at construction, so every report the aggregator makes
/// from it passes the validator's client rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReportingClient {
    app_version: String,
    component: Component,
    os_family: OsFamily,
}

impl ReportingClient {
    /// A reporting client; refuses a version outside the release grammar.
    pub fn new(
        app_version: &str,
        component: Component,
        os_family: OsFamily,
    ) -> Result<Self, ClientError> {
        if !is_release_version(app_version) {
            return Err(ClientError::InvalidAppVersion);
        }
        Ok(Self {
            app_version: app_version.to_string(),
            component,
            os_family,
        })
    }

    /// The AH release version.
    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    /// The AH process.
    pub fn component(&self) -> Component {
        self.component
    }

    /// The operating system family.
    pub fn os_family(&self) -> OsFamily {
        self.os_family
    }
}

/// What [`HourlyAggregator::record`] did with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOutcome {
    /// Counted under a key already seen this hour.
    Counted,
    /// Counted under a new key.
    NewKey,
    /// The hour already has [`MAX_KEYS_PER_HOUR`] keys: counted as overflow
    /// and dropped.
    Overflow,
    /// The clock reads a time `window_start` cannot represent: dropped.
    ClockOutOfRange,
}

/// Running counters of what the aggregator dropped, for the local status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AggregatorStats {
    /// Events dropped because their hour already had 32 keys.
    pub overflow_events: u64,
    /// Unsent reports dropped because the queue held 256.
    pub dropped_queue_full: u64,
    /// Reports refused by the validator when their window closed (the clock
    /// had moved more than the validator's 7-day bound past the window, as
    /// after a long suspend). Not expected otherwise.
    pub refused_at_close: u64,
    /// Events dropped because the clock read a time outside years 0000-9999.
    pub clock_out_of_range: u64,
}

/// The aggregation key within an hour: the group key and the client fields.
/// `component_version` is a client field that travels with the event and is
/// not an input of the group key, so it is keyed explicitly.
type AggregationKey = (GroupKey, ReportingClient, Option<String>);

/// One key's count and the event it aggregates.
#[derive(Debug, Clone)]
struct Tally {
    event: BreakageEvent,
    count: u64,
}

/// The hour currently being counted.
#[derive(Debug, Clone)]
struct Window {
    hour_unix: i64,
    window_start: String,
    tallies: BTreeMap<AggregationKey, Tally>,
}

/// The hour-window aggregator; see the [module documentation](self).
#[derive(Debug)]
pub struct HourlyAggregator<C: Clock> {
    clock: C,
    window: Option<Window>,
    unsent: VecDeque<ValidatedReport>,
    dropped: VecDeque<ValidatedReport>,
    stats: AggregatorStats,
}

impl<C: Clock> HourlyAggregator<C> {
    /// An empty aggregator reading time from `clock`.
    pub fn new(clock: C) -> Self {
        Self {
            clock,
            window: None,
            unsent: VecDeque::new(),
            dropped: VecDeque::new(),
            stats: AggregatorStats::default(),
        }
    }

    /// Count one event observed now by `client`.
    ///
    /// A window whose hour has ended is closed first. If the clock went
    /// backwards into an earlier hour, the event is counted in the open
    /// window rather than reopening a closed hour.
    pub fn record(&mut self, event: &BreakageEvent, client: &ReportingClient) -> RecordOutcome {
        let now = self.clock.now_unix();
        self.close_if_ended(now);
        if self.window.is_none() {
            let hour_unix = hour_start(now);
            let Some(window_start) = format_window_start(hour_unix) else {
                self.stats.clock_out_of_range = self.stats.clock_out_of_range.saturating_add(1);
                return RecordOutcome::ClockOutOfRange;
            };
            self.window = Some(Window {
                hour_unix,
                window_start,
                tallies: BTreeMap::new(),
            });
        }
        let Some(window) = self.window.as_mut() else {
            return RecordOutcome::ClockOutOfRange;
        };

        let key: AggregationKey = (
            event_group_key(event),
            client.clone(),
            event.component_version().map(str::to_string),
        );
        if let Some(tally) = window.tallies.get_mut(&key) {
            tally.count = tally.count.saturating_add(1);
            return RecordOutcome::Counted;
        }
        if window.tallies.len() >= MAX_KEYS_PER_HOUR {
            self.stats.overflow_events = self.stats.overflow_events.saturating_add(1);
            return RecordOutcome::Overflow;
        }
        window.tallies.insert(
            key,
            Tally {
                event: event.clone(),
                count: 1,
            },
        );
        RecordOutcome::NewKey
    }

    /// Close the open window if its hour has ended by the clock, turning its
    /// keys into unsent reports. Returns how many reports were queued.
    pub fn close_elapsed(&mut self) -> usize {
        let now = self.clock.now_unix();
        self.close_if_ended(now)
    }

    /// The oldest unsent report, removed from the queue.
    pub fn pop_unsent(&mut self) -> Option<ValidatedReport> {
        self.unsent.pop_front()
    }

    /// The unsent reports, oldest first (for `ah breakage-reports preview`).
    pub fn unsent(&self) -> impl ExactSizeIterator<Item = &ValidatedReport> {
        self.unsent.iter()
    }

    /// The reports dropped because the queue was full since the last call,
    /// oldest first, for the local log (`dropped_queue_full`). At most
    /// [`MAX_UNSENT_REPORTS`] are held; older ones are only counted.
    pub fn take_dropped(&mut self) -> Vec<ValidatedReport> {
        self.dropped.drain(..).collect()
    }

    /// The running counters.
    pub fn stats(&self) -> AggregatorStats {
        self.stats
    }

    /// How many distinct keys the open window holds.
    pub fn open_keys(&self) -> usize {
        self.window.as_ref().map_or(0, |window| window.tallies.len())
    }

    fn close_if_ended(&mut self, now: i64) -> usize {
        let ended = self
            .window
            .as_ref()
            .is_some_and(|window| now >= window.hour_unix.saturating_add(WINDOW_SECONDS));
        if !ended {
            return 0;
        }
        let Some(window) = self.window.take() else {
            return 0;
        };
        let mut queued = 0;
        for ((_, client, _), tally) in window.tallies {
            let Some(occurrences) = round_occurrences(tally.count) else {
                continue;
            };
            let report = tally.event.to_report(
                client.app_version(),
                client.component(),
                client.os_family(),
                &window.window_start,
                occurrences,
            );
            // Validate with the clock at closing time, exactly as a send now
            // would be judged. The event and the envelope are valid by
            // construction; only a window more than 7 days old can fail.
            let validated = serde_json::to_vec(&report)
                .ok()
                .and_then(|bytes| validate_report_at(&bytes, now).ok());
            let Some(validated) = validated else {
                self.stats.refused_at_close = self.stats.refused_at_close.saturating_add(1);
                continue;
            };
            self.enqueue(validated);
            queued += 1;
        }
        queued
    }

    fn enqueue(&mut self, report: ValidatedReport) {
        if self.unsent.len() >= MAX_UNSENT_REPORTS {
            if let Some(oldest) = self.unsent.pop_front() {
                self.stats.dropped_queue_full = self.stats.dropped_queue_full.saturating_add(1);
                if self.dropped.len() >= MAX_UNSENT_REPORTS {
                    self.dropped.pop_front();
                }
                self.dropped.push_back(oldest);
            }
        }
        self.unsent.push_back(report);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::parse_window_start;

    #[test]
    fn rounds_down_to_powers_of_ten() {
        let cases = [
            (0, None),
            (1, Some(1)),
            (9, Some(1)),
            (10, Some(10)),
            (12, Some(10)),
            (99, Some(10)),
            (100, Some(100)),
            (999, Some(100)),
            (1000, Some(1000)),
            (u64::MAX, Some(1000)),
        ];
        for (count, expected) in cases {
            assert_eq!(round_occurrences(count), expected, "{count}");
        }
    }

    #[test]
    fn window_start_formats_and_parses_back() {
        for hour in [
            0,
            3600,
            1_792_764_000,
            1_709_247_600,
            parse_window_start("9999-12-31T23:00:00Z").expect("parses"),
            parse_window_start("0000-01-01T00:00:00Z").expect("parses"),
            parse_window_start("2000-02-29T05:00:00Z").expect("parses"),
        ] {
            let text = format_window_start(hour).expect("in range");
            assert_eq!(parse_window_start(&text), Some(hour), "{text}");
        }
        assert_eq!(
            format_window_start(1_792_764_000).as_deref(),
            Some("2026-10-23T14:00:00Z")
        );
        // Every hour of a span crossing leap days round-trips.
        let start = parse_window_start("2023-12-31T00:00:00Z").expect("parses");
        for step in 0..(24 * 800) {
            let hour = start + step * WINDOW_SECONDS;
            let text = format_window_start(hour).expect("in range");
            assert_eq!(parse_window_start(&text), Some(hour), "{text}");
        }
        assert_eq!(format_window_start(1), None);
        assert_eq!(format_window_start(i64::MAX - i64::MAX % 3600), None);
        // The hour before 0000-01-01T00:00:00Z.
        assert_eq!(format_window_start(-62_167_219_200 - 3600), None);
        assert_eq!(hour_start(-1), -3600);
        assert_eq!(hour_start(7199), 3600);
    }

    #[test]
    fn reporting_client_checks_the_version() {
        assert!(ReportingClient::new("0.7.3", Component::Daemon, OsFamily::Linux).is_ok());
        assert_eq!(
            ReportingClient::new("0.7.3+abc", Component::Daemon, OsFamily::Linux),
            Err(ClientError::InvalidAppVersion)
        );
    }
}
