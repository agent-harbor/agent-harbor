// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex's rate limits (surface `openai_chatgpt.codex_status`).
//!
//! * **`codex app-server`, `account/rateLimits/read`** (the structured
//!   route). The answer is `GetAccountRateLimitsResponse`
//!   (`third-party/codex/codex-rs/app-server-protocol/src/protocol/v2/account.rs`):
//!   `rateLimits` (the `codex` bucket) and `rateLimitsByLimitId` (every
//!   bucket by its metered `limit_id`), each a `RateLimitSnapshot` with
//!   `primary`/`secondary` `{usedPercent, windowDurationMins, resetsAt}`
//!   (`resetsAt` in epoch seconds) and `planType`. A request without a login
//!   is refused with "codex account authentication required to read rate
//!   limits", and one with an API key with "chatgpt authentication required
//!   to read rate limits" (`get_account_rate_limits_response` in
//!   `third-party/codex/codex-rs/app-server/src/request_processors/account_processor.rs`).
//! * **`/status`** (the screen route). The card
//!   (`third-party/codex/codex-rs/tui/src/status/card.rs`,
//!   `rate_limit_row_lines`) shows one row per window of the `codex` bucket,
//!   `<Label> limit:` then a bar, `N% left` and `(resets <time>)`, the label
//!   from the window length (`limit_label_for_window` in
//!   `tui/src/chatwidget/rate_limits.rs`: `5h`, `daily`, `weekly`,
//!   `monthly`, `annual`; this variant reads the `5h` and `weekly` rows) and the time `%H:%M` or `%-I:%M %p`, followed by
//!   ` on <D> <Mon>` when the reset is not today (`format_reset_timestamp`,
//!   `tui/src/status/helpers.rs`). Without data the row reads `Limits:` …
//!   `data not available yet`. Other buckets are rendered under a heading of
//!   their own; this variant knows only the `codex` bucket and refuses such
//!   a card, so a Codex account with model-specific buckets is read through
//!   the app server. A first start without a login shows the onboarding
//!   screen with "Sign in with ChatGPT".
//!
//! Window kinds and scopes are those of the `x-codex-*` headers and the
//! `wham/usage` body (`codex_window_kind_and_scope`), so a screen reading
//! and a proxy reading of the same window name the same row.

use serde_json::Value;

use crate::bodies::codex_limit_id;
use crate::headers::codex_window_kind_and_scope;
use crate::model::{ResetBasis, WindowKind};
use crate::variants::{FieldClass, Variant};

use super::text::{month_number, next_clock_time, next_dated_time, parse_clock};
use super::{ScreenClock, ScreenInput, ScreenState, ScreenWindow, checked_used_percent};

/// The variants of the app server's `account/rateLimits/read` answer.
pub(super) const APP_SERVER_VARIANTS: &[Variant<ScreenInput, ScreenState>] = &[
    Variant {
        id: "app_server_v2",
        recognise: answer_has_rate_limits,
        parse: parse_app_server,
    },
    Variant {
        id: "app_server_no_login",
        recognise: answer_requires_login,
        parse: signed_out,
    },
    Variant {
        id: "app_server_api_key",
        recognise: answer_requires_chatgpt,
        parse: no_plan_usage,
    },
];

/// The variants of `/status`.
pub(super) const SCREEN_VARIANTS: &[Variant<ScreenInput, ScreenState>] = &[
    Variant {
        id: "tui_status_v1",
        recognise: screen_has_limits,
        parse: parse_status_screen,
    },
    Variant {
        id: "tui_sign_in_v1",
        recognise: screen_sign_in,
        parse: signed_out,
    },
];

fn answer(input: &ScreenInput) -> Option<Value> {
    serde_json::from_str(input.text.trim()).ok()
}

fn answer_has_rate_limits(input: &ScreenInput) -> bool {
    answer(input).is_some_and(|value| {
        value
            .get("result")
            .and_then(|result| result.get("rateLimits"))
            .is_some_and(Value::is_object)
    })
}

fn error_message_contains(input: &ScreenInput, anchor: &str) -> bool {
    answer(input).is_some_and(|value| {
        value.get("result").is_none()
            && value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .is_some_and(|message| message.contains(anchor))
    })
}

fn answer_requires_login(input: &ScreenInput) -> bool {
    error_message_contains(input, "codex account authentication required")
}

fn answer_requires_chatgpt(input: &ScreenInput) -> bool {
    error_message_contains(input, "chatgpt authentication required")
}

fn signed_out(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::SignedOut)
}

fn no_plan_usage(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::NoPlanUsage)
}

/// An optional member: absent and `null` are both `None`.
fn optional<'a>(object: &'a Value, member: &str) -> Option<&'a Value> {
    object.get(member).filter(|value| !value.is_null())
}

fn parse_app_server(input: &ScreenInput) -> Result<ScreenState, FieldClass> {
    let value = answer(input).ok_or(FieldClass::TypeMismatch)?;
    let result = value.get("result").ok_or(FieldClass::MissingField)?;
    let default = result.get("rateLimits").ok_or(FieldClass::MissingField)?;
    let plan = match optional(default, "planType") {
        Some(plan) => Some(plan.as_str().ok_or(FieldClass::TypeMismatch)?.to_string()),
        None => None,
    };
    let mut snapshots: Vec<(String, &Value)> = Vec::new();
    match optional(result, "rateLimitsByLimitId") {
        Some(by_id) => {
            let by_id = by_id.as_object().ok_or(FieldClass::TypeMismatch)?;
            for (id, snapshot) in by_id {
                snapshots.push((codex_limit_id(id), snapshot));
            }
        }
        None => {
            let id = match optional(default, "limitId") {
                Some(id) => codex_limit_id(id.as_str().ok_or(FieldClass::TypeMismatch)?),
                None => "codex".to_string(),
            };
            snapshots.push((id, default));
        }
    }
    snapshots.sort_by(|a, b| a.0.cmp(&b.0));
    let mut windows = Vec::new();
    for (id, snapshot) in snapshots {
        if !snapshot.is_object() {
            return Err(FieldClass::TypeMismatch);
        }
        for slot in ["primary", "secondary"] {
            let Some(window) = optional(snapshot, slot) else {
                continue;
            };
            let used = window
                .get("usedPercent")
                .ok_or(FieldClass::MissingField)?
                .as_f64()
                .ok_or(FieldClass::TypeMismatch)?;
            let used_percent = checked_used_percent(used)?;
            let minutes = match optional(window, "windowDurationMins") {
                Some(minutes) => {
                    let minutes = minutes.as_i64().ok_or(FieldClass::TypeMismatch)?;
                    (minutes > 0).then_some(minutes)
                }
                None => None,
            };
            let reset_at_ms = match optional(window, "resetsAt") {
                Some(at) => {
                    let seconds = at.as_i64().ok_or(FieldClass::TypeMismatch)?;
                    if seconds < 0 {
                        return Err(FieldClass::OutOfRange);
                    }
                    Some(seconds.checked_mul(1000).ok_or(FieldClass::OutOfRange)?)
                }
                None => None,
            };
            let window_seconds = minutes.map(|minutes| minutes * 60);
            let (window_kind, scope) = codex_window_kind_and_scope(&id, slot, window_seconds);
            windows.push(ScreenWindow {
                window_kind,
                scope,
                label: None,
                used_percent,
                reset_at_ms,
                reset_basis: ResetBasis::Absolute,
                window_seconds,
            });
        }
    }
    if windows.is_empty() {
        return Err(FieldClass::MissingField);
    }
    Ok(ScreenState::Reading { windows, plan })
}

const CARD_ANCHOR: &str = ">_ OpenAI Codex";
const SIGN_IN_ANCHOR: &str = "Sign in with ChatGPT";

/// A card row: `(label, value)` for a line `Label:   value`.
fn card_row(line: &str) -> Option<(&str, &str)> {
    let (label, value) = line.split_once(':')?;
    (!label.is_empty() && label.len() <= 40 && !label.contains("  "))
        .then(|| (label.trim(), value.trim()))
}

fn is_limit_row(label: &str) -> bool {
    label == "Limits" || label.ends_with(" limit")
}

fn screen_has_limits(input: &ScreenInput) -> bool {
    let lines = input.lines();
    lines.iter().any(|line| line.contains(CARD_ANCHOR))
        && lines
            .iter()
            .any(|line| card_row(line).is_some_and(|(label, _)| is_limit_row(label)))
}

fn screen_sign_in(input: &ScreenInput) -> bool {
    !screen_has_limits(input) && input.text.contains(SIGN_IN_ANCHOR)
}

/// The kind and length of a `codex`-bucket row label.
fn window_of_label(label: &str) -> Result<(WindowKind, i64), FieldClass> {
    match label {
        "5h limit" => Ok((WindowKind::Rolling5h, 5 * 3600)),
        "Weekly limit" => Ok((WindowKind::Weekly, 7 * 24 * 3600)),
        // Another bucket's row or heading, a daily or monthly window (whose
        // header-and-body slot the card does not show), or a label this
        // variant does not know: never guessed.
        _ => Err(FieldClass::TypeMismatch),
    }
}

/// `<time>` or `<time> on <D> <Mon>`.
fn parse_reset(text: &str, clock: &ScreenClock) -> Result<i64, FieldClass> {
    let offset = clock.utc_offset_minutes;
    let at = match text.split_once(" on ") {
        Some((time, date)) => {
            let time = parse_clock(time).ok_or(FieldClass::TypeMismatch)?;
            let (day, month) = date.trim().split_once(' ').ok_or(FieldClass::TypeMismatch)?;
            let day: i64 = day.parse().map_err(|_| FieldClass::TypeMismatch)?;
            let month = month_number(month).ok_or(FieldClass::TypeMismatch)?;
            next_dated_time((month, day), time, clock.now_ms, offset)
        }
        None => next_clock_time(
            parse_clock(text).ok_or(FieldClass::TypeMismatch)?,
            clock.now_ms,
            offset,
        ),
    };
    at.ok_or(FieldClass::TypeMismatch)
}

fn parse_status_screen(input: &ScreenInput) -> Result<ScreenState, FieldClass> {
    let lines = input.lines();
    let mut windows = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some((label, value)) = card_row(line) else {
            continue;
        };
        if !is_limit_row(label) {
            continue;
        }
        if label == "Limits" {
            // `data not available yet` (or the refresh notice): no usage.
            return Ok(ScreenState::NoReading);
        }
        let (window_kind, window_seconds) = window_of_label(label)?;
        let left = value
            .split_whitespace()
            .position(|token| token == "left")
            .and_then(|position| value.split_whitespace().nth(position.checked_sub(1)?))
            .and_then(|token| token.strip_suffix('%'))
            .ok_or(FieldClass::MissingField)?;
        let left: f64 = left.parse().map_err(|_| FieldClass::TypeMismatch)?;
        if !(0.0..=100.0).contains(&left) {
            return Err(FieldClass::OutOfRange);
        }
        // `(resets …)` on the row, or wrapped onto the next line.
        let reset_text = match value.split_once("(resets ") {
            Some((_, rest)) => Some(rest.to_string()),
            None => lines
                .get(index + 1)
                .and_then(|next| next.strip_prefix("(resets "))
                .map(str::to_string),
        };
        let reset_at_ms = match reset_text {
            Some(rest) => {
                let rest = rest.strip_suffix(')').ok_or(FieldClass::TypeMismatch)?;
                Some(parse_reset(rest, &input.clock)?)
            }
            None => None,
        };
        windows.push(ScreenWindow {
            window_kind,
            scope: String::new(),
            label: None,
            used_percent: checked_used_percent(100.0 - left)?,
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds: Some(window_seconds),
        });
    }
    if windows.is_empty() {
        return Err(FieldClass::MissingField);
    }
    Ok(ScreenState::Reading {
        windows,
        plan: None,
    })
}
