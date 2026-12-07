// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `DISABLE_AUTOUPDATER`: `1` or `true` (case-insensitive) in the process,
//! user or machine environment turns updates off, read at every check, and
//! then no request is made. Any other value is ignored, and the log says so
//! (specs/Packaging.md, "Windows Updates", **Checking and installing**;
//! bpp-windows-updater-question.md §3.3). The Windows half reads the three
//! sources; this module decides.

/// Where a value came from, in the order they are consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The helper's own environment.
    Process,
    /// `HKCU\Environment`.
    User,
    /// `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`.
    Machine,
}

impl Source {
    /// The name `check --json` reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Process => "process",
            Source::User => "user",
            Source::Machine => "machine",
        }
    }
}

/// What one value means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisableValue {
    /// Not set, or empty.
    Unset,
    /// `1` or `true`: updates are off.
    Off,
    /// Any other value: ignored, and logged.
    Ignored(String),
}

/// Reads one value: trimmed, `1` or `true` in any case turns updates off.
pub fn parse_disable_value(value: Option<&str>) -> DisableValue {
    let Some(v) = value else {
        return DisableValue::Unset;
    };
    let t = v.trim();
    if t.is_empty() {
        DisableValue::Unset
    } else if t == "1" || t.eq_ignore_ascii_case("true") {
        DisableValue::Off
    } else {
        DisableValue::Ignored(v.to_string())
    }
}

/// The outcome of reading every source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisableCheck {
    /// The first source that turns updates off.
    pub disabled_by: Option<Source>,
    /// Values that were set but mean nothing, for the log.
    pub ignored: Vec<(Source, String)>,
}

/// Evaluates the sources in order: process, user, machine.
pub fn evaluate_disable(values: &[(Source, Option<String>)]) -> DisableCheck {
    let mut check = DisableCheck::default();
    for (source, value) in values {
        match parse_disable_value(value.as_deref()) {
            DisableValue::Unset => {}
            DisableValue::Off => {
                if check.disabled_by.is_none() {
                    check.disabled_by = Some(*source);
                }
            }
            DisableValue::Ignored(v) => check.ignored.push((*source, v)),
        }
    }
    check
}

/// The log line for an ignored value.
pub fn ignored_value_log_line(source: Source, value: &str) -> String {
    format!(
        "DISABLE_AUTOUPDATER={value:?} in the {} environment is ignored: only 1 or true turns updates off",
        source.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_and_true_turn_updates_off() {
        for v in ["1", "true", "TRUE", "True", " 1 ", "\ttrue\n"] {
            assert_eq!(parse_disable_value(Some(v)), DisableValue::Off, "{v:?}");
        }
    }

    #[test]
    fn other_values_are_ignored_and_empty_is_unset() {
        for v in ["0", "false", "yes", "on", "01", "1.0", "t rue"] {
            assert_eq!(
                parse_disable_value(Some(v)),
                DisableValue::Ignored(v.to_string()),
                "{v:?}"
            );
        }
        assert_eq!(parse_disable_value(None), DisableValue::Unset);
        assert_eq!(parse_disable_value(Some("")), DisableValue::Unset);
        assert_eq!(parse_disable_value(Some("  ")), DisableValue::Unset);
    }

    #[test]
    fn the_first_source_that_turns_updates_off_is_reported() {
        let c = evaluate_disable(&[
            (Source::Process, Some("no".into())),
            (Source::User, Some("true".into())),
            (Source::Machine, Some("1".into())),
        ]);
        assert_eq!(c.disabled_by, Some(Source::User));
        assert_eq!(c.ignored, vec![(Source::Process, "no".to_string())]);

        let c = evaluate_disable(&[
            (Source::Process, None),
            (Source::User, None),
            (Source::Machine, Some("1".into())),
        ]);
        assert_eq!(c.disabled_by, Some(Source::Machine));

        let c = evaluate_disable(&[
            (Source::Process, None),
            (Source::User, None),
            (Source::Machine, None),
        ]);
        assert_eq!(c, DisableCheck::default());
    }

    #[test]
    fn source_names_and_log_line() {
        assert_eq!(Source::Process.as_str(), "process");
        assert_eq!(Source::User.as_str(), "user");
        assert_eq!(Source::Machine.as_str(), "machine");
        assert_eq!(
            ignored_value_log_line(Source::User, "yes"),
            "DISABLE_AUTOUPDATER=\"yes\" in the user environment is ignored: only 1 or true turns updates off"
        );
    }
}
