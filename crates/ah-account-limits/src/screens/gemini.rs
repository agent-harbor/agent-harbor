// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gemini CLI's quota rows (surface `google_code_assist.gemini_cli_stats`).
//!
//! In the studied Gemini CLI (`third-party/gemini-cli` at 76e4d7c04), `/stats`
//! refreshes the quota (`refreshUserQuota`) but no longer prints the rows: its
//! session view says "Use /model to view model quota information"
//! (`packages/cli/src/ui/components/StatsDisplay.tsx`). `/model` refreshes
//! the quota as well (`packages/cli/src/ui/commands/modelCommand.ts`) and opens
//! the "Select Model" dialog, whose `ModelQuotaDisplay`
//! (`packages/cli/src/ui/components/ModelQuotaDisplay.tsx`) draws a rule, the
//! title `Model usage`, and one row per model tier: the tier's name in a
//! 12-column cell (`Pro`, `Flash`, `Flash Lite`, else the model's display
//! name), a `▬` progress bar, the used share `N%` (`usedPercentage.toFixed(0)`)
//! and `Resets: <time> (<duration>)` (`formatResetTime(…, 'column')` in
//! `packages/cli/src/ui/utils/formatters.ts`: `en-US` `h:mm AM` and `1h 30m`).
//! The dialog ends with `(Press Esc to close)`. With no quota buckets the
//! title and rows are absent. Without a login, Gemini CLI starts on the auth
//! dialog, "How would you like to authenticate for this project?"
//! (`packages/cli/src/ui/auth/AuthDialog.tsx`).
//!
//! A row becomes a window of kind `other` (the period of the Code Assist
//! buckets is unconfirmed, as for the provider API collector), scoped by the
//! tier (`pro`, `flash`, `flash_lite`). The reset is the row's duration from
//! the capture (relative), else its clock time.

use crate::bodies::scope_from_display_name;
use crate::model::{ResetBasis, WindowKind};
use crate::variants::{FieldClass, Variant};

use super::text::{next_clock_time, parse_clock_12h, parse_hours_minutes};
use super::{ScreenInput, ScreenState, ScreenWindow, checked_used_percent};

/// The variants of the `/model` dialog.
pub(super) const SCREEN_VARIANTS: &[Variant<ScreenInput, ScreenState>] = &[
    Variant {
        id: "tui_model_usage_v1",
        recognise: dialog_has_usage,
        parse: parse_model_usage,
    },
    Variant {
        id: "tui_model_no_usage_v1",
        recognise: dialog_without_usage,
        parse: no_reading,
    },
    Variant {
        id: "tui_auth_v1",
        recognise: auth_dialog,
        parse: signed_out,
    },
];

const DIALOG_TITLE: &str = "Select Model";
const DIALOG_FOOTER: &str = "(Press Esc to close)";
const USAGE_TITLE: &str = "Model usage";
const AUTH_ANCHOR: &str = "How would you like to authenticate for this project?";
const BAR: char = '▬';

fn has_line(lines: &[&str], wanted: &str) -> bool {
    lines.contains(&wanted)
}

fn is_dialog(lines: &[&str]) -> bool {
    has_line(lines, DIALOG_TITLE) && lines.iter().any(|line| line.contains(DIALOG_FOOTER))
}

/// The rows between `Model usage` and the dialog's footer.
fn usage_rows<'a>(lines: &[&'a str]) -> Option<Vec<&'a str>> {
    let start = lines.iter().position(|line| *line == USAGE_TITLE)?;
    Some(
        lines[start + 1..]
            .iter()
            .take_while(|line| !line.contains(DIALOG_FOOTER))
            .copied()
            .filter(|line| !line.is_empty())
            .collect(),
    )
}

fn dialog_has_usage(input: &ScreenInput) -> bool {
    let lines = input.lines();
    is_dialog(&lines) && usage_rows(&lines).is_some_and(|rows| !rows.is_empty())
}

fn dialog_without_usage(input: &ScreenInput) -> bool {
    let lines = input.lines();
    is_dialog(&lines) && !has_line(&lines, USAGE_TITLE)
}

fn auth_dialog(input: &ScreenInput) -> bool {
    !is_dialog(&input.lines()) && input.text.contains(AUTH_ANCHOR)
}

fn no_reading(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::NoReading)
}

fn signed_out(_: &ScreenInput) -> Result<ScreenState, FieldClass> {
    Ok(ScreenState::SignedOut)
}

fn parse_row(row: &str, input: &ScreenInput) -> Result<ScreenWindow, FieldClass> {
    let bar_start = row.find(BAR).ok_or(FieldClass::MissingField)?;
    let name = row[..bar_start].trim();
    let after_bar = row[bar_start..].trim_start_matches(BAR).trim();
    if name.is_empty() {
        return Err(FieldClass::MissingField);
    }
    let (percent, rest) = after_bar.split_once('%').ok_or(FieldClass::MissingField)?;
    let used: f64 = percent.trim().parse().map_err(|_| FieldClass::TypeMismatch)?;
    let used_percent = checked_used_percent(used)?;
    let rest = rest.trim();
    let (reset_at_ms, reset_basis) = if rest.is_empty() {
        (None, ResetBasis::Absolute)
    } else {
        let reset = rest.strip_prefix("Resets:").ok_or(FieldClass::TypeMismatch)?.trim();
        match reset.split_once(" (") {
            Some((_, duration)) => {
                let duration = duration.strip_suffix(')').ok_or(FieldClass::TypeMismatch)?;
                let after_ms = parse_hours_minutes(duration).ok_or(FieldClass::TypeMismatch)?;
                (Some(input.clock.now_ms + after_ms), ResetBasis::Relative)
            }
            None => {
                let clock = parse_clock_12h(reset).ok_or(FieldClass::TypeMismatch)?;
                let at = next_clock_time(clock, input.clock.now_ms, input.clock.utc_offset_minutes)
                    .ok_or(FieldClass::TypeMismatch)?;
                (Some(at), ResetBasis::Absolute)
            }
        }
    };
    let scope = scope_from_display_name(name);
    if scope.is_empty() {
        return Err(FieldClass::TypeMismatch);
    }
    Ok(ScreenWindow {
        window_kind: WindowKind::Other,
        scope,
        label: Some(name.to_string()),
        used_percent,
        reset_at_ms,
        reset_basis,
        window_seconds: None,
    })
}

fn parse_model_usage(input: &ScreenInput) -> Result<ScreenState, FieldClass> {
    let lines = input.lines();
    let rows = usage_rows(&lines).ok_or(FieldClass::MissingField)?;
    let mut windows = Vec::new();
    for row in rows {
        windows.push(parse_row(row, input)?);
    }
    if windows.is_empty() {
        return Err(FieldClass::MissingField);
    }
    let mut scopes: Vec<&str> = windows.iter().map(|window| window.scope.as_str()).collect();
    scopes.sort_unstable();
    let count = scopes.len();
    scopes.dedup();
    if scopes.len() != count {
        return Err(FieldClass::TypeMismatch);
    }
    Ok(ScreenState::Reading {
        windows,
        plan: None,
    })
}
