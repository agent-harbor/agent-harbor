// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code's `/usage` (surface `anthropic.claude_code_usage`).
//!
//! Read from the Claude Code 2.1.300 bundle (the client the operator runs;
//! Claude Code is not among the `third-party/` source clones):
//!
//! * **`claude -p /usage`** is the `usage` command of type `local` with
//!   `supportsNonInteractive`. Under a subscription login it prints a
//!   preamble ("You are currently using your subscription to power your
//!   Claude Code usage") and then one line per window,
//!   `` `${title}: ${Math.floor(utilization)}% used · resets ${time}` ``,
//!   with the titles `Current session`, `Current week (all models)`,
//!   `Current week (Sonnet only)` (Max and Team plans) and
//!   `` `Current week (${display_name})` `` per model-scoped limit; the time
//!   is `wUt(resets_at, tz=true, hour=true, alwaysShowDate=true)`, so
//!   `Oct 25, 3pm (UTC)` (`Oct 25, 3:30pm (UTC)`; a year after the day when
//!   it is not the current one). A credential that is not a subscription
//!   login gets the cost summary instead (`Total cost:` …). Without a
//!   credential the CLI answers `Not logged in · Please run /login`.
//! * **`/usage` in the TUI**, at 62 columns or more, renders each window as
//!   three lines: the bold title, a bar followed by `N% used`, and a dimmed
//!   `Resets <time>` (date shown for the weekly windows, a bare time such as
//!   `3pm (UTC)` for the session). A first start without a credential shows
//!   `Select login method:`.

use ah_domain_types::model_defaults::identifiers;

use crate::bodies::scope_from_display_name;
use crate::model::{FIVE_HOURS_SECONDS, ResetBasis, SEVEN_DAYS_SECONDS, WindowKind};
use crate::variants::{FieldClass, Variant};

use super::text::{local_time_ms, month_number, next_clock_time, next_dated_time, parse_clock_12h};
use super::{ScreenClock, ScreenInput, ScreenState, ScreenWindow, checked_used_percent};

/// The variants of `claude -p /usage`.
pub(super) const PRINT_VARIANTS: &[Variant<ScreenInput, ScreenState>] = &[
    Variant {
        id: "p_usage_v1",
        recognise: print_has_usage,
        parse: parse_print_usage,
    },
    Variant {
        id: "p_no_usage_v1",
        recognise: print_subscription_without_usage,
        parse: no_reading,
    },
    Variant {
        id: "p_cost_only_v1",
        recognise: print_cost_only,
        parse: no_plan_usage,
    },
    Variant {
        id: "p_signed_out_v1",
        recognise: print_signed_out,
        parse: signed_out,
    },
];

/// The variants of `/usage` in the TUI.
pub(super) const SCREEN_VARIANTS: &[Variant<ScreenInput, ScreenState>] = &[
    Variant {
        id: "tui_usage_wide_v1",
        recognise: screen_has_usage,
        parse: parse_screen_usage,
    },
    Variant {
        id: "tui_login_v1",
        recognise: screen_login,
        parse: signed_out,
    },
];

const SESSION_TITLE: &str = "Current session";
const WEEK_TITLE_PREFIX: &str = "Current week (";
const LOGIN_HINT: &str = "Please run /login";
const LOGIN_MENU: &str = "Select login method:";
const COST_ANCHOR: &str = "Total cost:";
const SUBSCRIPTION_PREAMBLES: &[&str] = &[
    "You are currently using your subscription",
    "You are currently using your overages",
];

/// Whether `title` is one of the window titles (module docs).
fn is_window_title(title: &str) -> bool {
    title == SESSION_TITLE || (title.starts_with(WEEK_TITLE_PREFIX) && title.ends_with(')'))
}

/// The `title: …% used …` lines of the print output.
fn print_usage_lines(input: &ScreenInput) -> Vec<&str> {
    input
        .lines()
        .into_iter()
        .filter(|line| {
            line.split_once(": ")
                .is_some_and(|(title, rest)| is_window_title(title) && rest.contains("% used"))
        })
        .collect()
}

fn has_line_starting(input: &ScreenInput, anchors: &[&str]) -> bool {
    input
        .lines()
        .iter()
        .any(|line| anchors.iter().any(|anchor| line.starts_with(anchor)))
}

fn print_has_usage(input: &ScreenInput) -> bool {
    !print_usage_lines(input).is_empty()
}

fn print_subscription_without_usage(input: &ScreenInput) -> bool {
    !print_has_usage(input) && has_line_starting(input, SUBSCRIPTION_PREAMBLES)
}

fn print_cost_only(input: &ScreenInput) -> bool {
    !print_has_usage(input)
        && !has_line_starting(input, SUBSCRIPTION_PREAMBLES)
        && has_line_starting(input, &[COST_ANCHOR])
}

fn print_signed_out(input: &ScreenInput) -> bool {
    !print_has_usage(input) && input.text.contains(LOGIN_HINT)
}

fn no_reading(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::NoReading)
}

fn no_plan_usage(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::NoPlanUsage)
}

fn signed_out(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::SignedOut)
}

/// The kind, scope, label and length of a window title.
fn window_of_title(title: &str) -> Result<(WindowKind, String, String, i64), FieldClass> {
    if title == SESSION_TITLE {
        return Ok((
            WindowKind::Rolling5h,
            String::new(),
            "five_hour".to_string(),
            FIVE_HOURS_SECONDS,
        ));
    }
    let inner = title
        .strip_prefix(WEEK_TITLE_PREFIX)
        .and_then(|rest| rest.strip_suffix(')'))
        .ok_or(FieldClass::TypeMismatch)?;
    let (scope, label) = match inner {
        "all models" => (String::new(), "seven_day".to_string()),
        "Sonnet only" => (
            identifiers::SONNET.to_string(),
            "seven_day_sonnet".to_string(),
        ),
        name => {
            let scope = scope_from_display_name(name);
            if scope.is_empty() {
                return Err(FieldClass::TypeMismatch);
            }
            let label = format!("seven_day_{scope}");
            (scope, label)
        }
    };
    Ok((WindowKind::Weekly, scope, label, SEVEN_DAYS_SECONDS))
}

/// `N% used` at the end of `text`.
fn used_percent_suffix(text: &str) -> Result<f64, FieldClass> {
    let before = text.trim_end().strip_suffix("% used").ok_or(FieldClass::MissingField)?;
    let number = before.rsplit(|ch: char| !ch.is_ascii_digit() && ch != '.').next().unwrap_or("");
    let value: f64 = number.parse().map_err(|_| FieldClass::TypeMismatch)?;
    checked_used_percent(value)
}

/// A reset time as `wUt` prints it: `[<Mon> <D>, [<YYYY>, ]]<clock> (<zone>)`.
pub(crate) fn parse_reset(text: &str, clock: &ScreenClock) -> Result<i64, FieldClass> {
    let (when, zone) = text
        .trim()
        .rsplit_once(" (")
        .and_then(|(when, zone)| Some((when, zone.strip_suffix(')')?)))
        .ok_or(FieldClass::MissingField)?;
    if !clock.names_zone(zone) {
        // A time in a zone this clock cannot place would be a guess.
        return Err(FieldClass::TypeMismatch);
    }
    let offset = clock.utc_offset_minutes;
    let parts: Vec<&str> = when.split(", ").collect();
    let time = parse_clock_12h(parts.last().ok_or(FieldClass::MissingField)?)
        .ok_or(FieldClass::TypeMismatch)?;
    let month_day = |text: &str| -> Result<(i64, i64), FieldClass> {
        let (month, day) = text.split_once(' ').ok_or(FieldClass::TypeMismatch)?;
        let month = month_number(month).ok_or(FieldClass::TypeMismatch)?;
        let day: i64 = day.parse().map_err(|_| FieldClass::TypeMismatch)?;
        Ok((month, day))
    };
    let at = match parts.as_slice() {
        [_] => next_clock_time(time, clock.now_ms, offset),
        [date, _] => next_dated_time(month_day(date)?, time, clock.now_ms, offset),
        [date, year, _] => {
            let (month, day) = month_day(date)?;
            let year: i64 = year.parse().map_err(|_| FieldClass::TypeMismatch)?;
            local_time_ms((year, month, day), time, offset)
        }
        _ => None,
    };
    at.ok_or(FieldClass::TypeMismatch)
}

fn window(
    title: &str,
    used_percent: f64,
    reset_at_ms: Option<i64>,
) -> Result<ScreenWindow, FieldClass> {
    let (window_kind, scope, label, window_seconds) = window_of_title(title)?;
    Ok(ScreenWindow {
        window_kind,
        scope,
        label: Some(label),
        used_percent,
        reset_at_ms,
        reset_basis: ResetBasis::Absolute,
        window_seconds: Some(window_seconds),
    })
}

fn parse_print_usage(input: &ScreenInput) -> Result<ScreenState, FieldClass> {
    let mut windows = Vec::new();
    for line in print_usage_lines(input) {
        let (title, rest) = line.split_once(": ").ok_or(FieldClass::MissingField)?;
        let (used, reset) = match rest.split_once(" · resets ") {
            Some((used, reset)) => (used, Some(reset)),
            None => (rest, None),
        };
        let used_percent = used_percent_suffix(used)?;
        let reset_at_ms = reset.map(|reset| parse_reset(reset, &input.clock)).transpose()?;
        windows.push(window(title, used_percent, reset_at_ms)?);
    }
    finish(windows)
}

/// The TUI's window blocks: a title line, then (skipping blanks) the bar line
/// ending in `% used`.
fn screen_blocks(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !is_window_title(line) {
            continue;
        }
        let Some(bar) = (index + 1..lines.len()).find(|next| !lines[*next].is_empty()) else {
            continue;
        };
        if lines[bar].ends_with("% used") {
            blocks.push((index, bar));
        }
    }
    blocks
}

fn screen_has_usage(input: &ScreenInput) -> bool {
    !screen_blocks(&input.lines()).is_empty()
}

fn screen_login(input: &ScreenInput) -> bool {
    !screen_has_usage(input) && (input.text.contains(LOGIN_MENU) || input.text.contains(LOGIN_HINT))
}

fn parse_screen_usage(input: &ScreenInput) -> Result<ScreenState, FieldClass> {
    let lines = input.lines();
    let mut windows = Vec::new();
    for (title, bar) in screen_blocks(&lines) {
        let used_percent = used_percent_suffix(lines[bar])?;
        let reset_at_ms = match lines.get(bar + 1).and_then(|line| line.strip_prefix("Resets ")) {
            Some(reset) => Some(parse_reset(reset, &input.clock)?),
            None => None,
        };
        windows.push(window(lines[title], used_percent, reset_at_ms)?);
    }
    finish(windows)
}

fn finish(windows: Vec<ScreenWindow>) -> Result<ScreenState, FieldClass> {
    if windows.is_empty() {
        return Err(FieldClass::MissingField);
    }
    let mut keys: Vec<(WindowKind, &str)> = windows
        .iter()
        .map(|window| (window.window_kind, window.scope.as_str()))
        .collect();
    keys.sort_unstable();
    let count = keys.len();
    keys.dedup();
    if keys.len() != count {
        // Two rows for one window: not a layout this parser knows.
        return Err(FieldClass::TypeMismatch);
    }
    Ok(ScreenState::Reading {
        windows,
        plan: None,
    })
}
