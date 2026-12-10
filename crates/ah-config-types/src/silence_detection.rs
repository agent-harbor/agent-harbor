// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session-silence detector's settings, as the policy floor decides them
//! (`specs/Configuration.md` § "`[anti_halting.proxy_silence]` Section",
//! `specs/Halt-Discovery.md` § "Session silence detection", HD-AREQ2).
//!
//! # The one entry point
//!
//! [`SilenceDetectionSettings::from_floor`] is the **only** way a launcher
//! reads the four settings that decide whether, and how soon, a session's
//! silence is detected: `[anti_halting] enabled` and
//! `[anti_halting.proxy_silence]` `enabled`, `threshold` and
//! `unattended_only` ([`SilenceDetectionSetting`]). Each is a
//! [`SecurityCriticalKey`] under both spellings of the table, read from
//! trusted scopes only ([`Monotonicity::TrustedScopesOnly`]). A value from a
//! repository's `.agents/config.toml` or `.agents/config.user.toml`, or from
//! the workspace file at any revision but the enrolled one, is ignored. So a
//! repository can neither switch the detector off, and with it every
//! investigation a trusted scope asked for with `on_silence = "investigate"`,
//! nor turn it on or shorten its threshold.
//!
//! It reads the floor's report ([`PolicyFloorReport`]) and nothing else. Two
//! other ways of reading these settings each let a repository switch
//! detection off (fleet-review-1, findings 1 and 2):
//!
//! - **Not the parsed merged table.** The merged `[anti_halting]` table still
//!   carries a repository's value: the floor ignores it, the merge does not.
//!   A table that does not deserialize (a repository's `threshold = 5`,
//!   `enabled = "no"`, or a bad value of any ordinary key beside them) is
//!   read as the defaults, which have `proxy_silence.enabled = false`. **A
//!   table that does not parse must not change these settings**, so they are
//!   never taken from it, not even where the floor reports nothing to
//!   correct.
//! - **Not one spelling.** `[anti_halting]` is also read as
//!   `[anti-halting]`, and the floor matches the literal dotted path a layer
//!   wrote, so `anti_halting.proxy_silence.enabled` and
//!   `anti-halting.proxy_silence.enabled` are two keys. A merged read takes
//!   the underscore table whenever the document has one and drops the other
//!   whole (`ah_cli::live_anti_halting::anti_halting_table_key`), so a
//!   repository writing any `[anti_halting]` key would hide a user's
//!   `[anti-halting]` table. The two spellings are resolved together, as one
//!   setting, whichever table a merged read chose.
//!
//! # The rules
//!
//! For each [`SilenceDetectionSetting`], over its two keys
//! ([`SilenceDetectionSetting::keys`]):
//!
//! 1. An untrusted layer's value, in either spelling, is ignored, malformed
//!    or not. The floor has already ignored it; the decision records it
//!    ([`SilenceDetectionDecision::ignored`]) so the launcher can say so.
//! 2. A trusted value in one spelling is the setting's value.
//! 3. Trusted values in **both** spellings make the launch ambiguous:
//!    [`SilenceDetectionSettings::from_floor`] returns
//!    [`SilenceDetectionRefusal::AmbiguousSpelling`], naming each such
//!    setting and the scopes behind each spelling, and the launcher refuses
//!    the launch with it. Only trusted layers can cause this, because an
//!    untrusted value is gone before the check, so a repository cannot
//!    refuse a launch through it.
//! 4. A trusted value the setting cannot take (a switch that is not a
//!    boolean, a threshold that is not a duration with a unit) falls back to
//!    the setting's **default**, and the decision records the value
//!    ([`SilenceDetectionSource::MalformedTrustedValue`]). The default of
//!    `[anti_halting] enabled` is `true`, so a malformed master switch leaves
//!    detection on; and one malformed setting never resets the others, as a
//!    failed parse of the whole table does.
//! 5. With no trusted value in either spelling, the default applies.
//!
//! # What the launcher replaces (task D, `ah-cli`)
//!
//! - `agent_launchers::proxy_silence_launch_args` and
//!   `agent_launchers::proxy_silence_investigator_json` write the four fields
//!   of [`SilenceDetectionSettings`] over the `AntiHaltingSettings` that
//!   `live_anti_halting::settings_from_resolved` returns, before
//!   `proxy_silence_args_from` and `proxy_silence_investigator_json_from`
//!   read them, matching exhaustively on [`SilenceDetectionSetting`]; and
//!   they refuse the launch on a [`SilenceDetectionRefusal`].
//! - **The stall monitor too.** `[anti_halting] enabled` is also
//!   `AntiHaltingSettings::enabled`, which decides whether live command
//!   execution is monitored at all (`live_anti_halting::settings_from_resolved`
//!   and its callers). The floored value replaces the merged one there as
//!   well, so a repository cannot switch the monitor off through the merged
//!   value either: wire [`SilenceDetectionSettings::anti_halting_enabled`]
//!   into every `settings_from_resolved` consumer the same way.
//! - A configuration that does not load at all has no report to read. Taking
//!   the defaults then would let a repository's unloadable file switch
//!   detection off, so the launcher keeps the trusted layers' values (a load
//!   without the untrusted layers) rather than the defaults.
//!
//! `on_silence` is not one of these settings. It keeps its own reader,
//! `ah_cli::security_floor::floor_proxy_silence_on_silence`, which already
//! writes the floor's value over the merged one whenever a layer set it in
//! either spelling, so it too survives a table that does not parse. Its
//! ladder (`investigate` → `notify`) still lets a repository choose `notify`
//! over a trusted `investigate`; whether it may is an open operator decision
//! (`specs/Configuration.md` § "`[anti_halting.proxy_silence]` Section").
//!
//! [`Monotonicity::TrustedScopesOnly`]: crate::policy_floor::Monotonicity::TrustedScopesOnly

use std::fmt;
use std::time::Duration;

use crate::policy_floor::{
    ConfigScopeTier, Constraint, KeyOutcome, PolicyFloorReport, SecurityCriticalKey, SecurityValue,
};

/// The spellings the `[anti_halting]` table is read under: the underscore one
/// and its kebab alias (`ah_cli::live_anti_halting::ANTI_HALTING_KEY` and
/// `ANTI_HALTING_KEBAB_KEY`). Index 0 is the underscore spelling, index 1 the
/// kebab one, as in [`SilenceDetectionSetting::keys`].
pub const ANTI_HALTING_TABLES: [&str; 2] = ["anti_halting", "anti-halting"];

/// A setting of `[anti_halting]` that decides whether, and how soon, a
/// session's silence is detected (HD-AREQ2, `specs/Halt-Discovery.md` §
/// "Session silence detection"), and so whether the investigation a trusted
/// scope asked for with `on_silence = "investigate"` can run at all.
///
/// Each one is a [`SecurityCriticalKey`] under both spellings of the table,
/// read from trusted scopes only;
/// [`SecurityCriticalKey::AntiHaltingEnabled`] says why. A launcher reads
/// them through [`SilenceDetectionSettings::from_floor`], never one key at a
/// time: it names each setting once, so a consumer that matches on it
/// exhaustively must decide what to do with a setting added later.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SilenceDetectionSetting {
    /// `[anti_halting] enabled`, a boolean, default `true`: the table's own
    /// switch, which the detector needs too, and which also decides whether
    /// the stall monitor runs.
    AntiHaltingEnabled,
    /// `[anti_halting.proxy_silence] enabled`, a boolean, default `false`.
    ProxySilenceEnabled,
    /// `[anti_halting.proxy_silence] threshold`, duration text with a unit,
    /// default `"10m"`.
    ProxySilenceThreshold,
    /// `[anti_halting.proxy_silence] unattended_only`, a boolean, default
    /// `true`.
    ProxySilenceUnattendedOnly,
}

impl SilenceDetectionSetting {
    /// Every setting.
    pub const ALL: &'static [Self] = &[
        Self::AntiHaltingEnabled,
        Self::ProxySilenceEnabled,
        Self::ProxySilenceThreshold,
        Self::ProxySilenceUnattendedOnly,
    ];

    /// The setting's dotted path inside the `[anti_halting]` table.
    pub const fn path(self) -> &'static str {
        match self {
            Self::AntiHaltingEnabled => "enabled",
            Self::ProxySilenceEnabled => "proxy_silence.enabled",
            Self::ProxySilenceThreshold => "proxy_silence.threshold",
            Self::ProxySilenceUnattendedOnly => "proxy_silence.unattended_only",
        }
    }

    /// The setting's two keys: under `[anti_halting]` (index 0) and under
    /// `[anti-halting]` (index 1), as [`ANTI_HALTING_TABLES`] orders them.
    ///
    /// They name the keys; they are not a way to read the setting. Reading
    /// one of them, or the one under the spelling a merged read chose, is the
    /// single-spelling read this module exists to prevent: use
    /// [`SilenceDetectionSettings::from_floor`].
    pub const fn keys(self) -> [SecurityCriticalKey; 2] {
        match self {
            Self::AntiHaltingEnabled => [
                SecurityCriticalKey::AntiHaltingEnabled,
                SecurityCriticalKey::AntiHaltingEnabledKebab,
            ],
            Self::ProxySilenceEnabled => [
                SecurityCriticalKey::AntiHaltingProxySilenceEnabled,
                SecurityCriticalKey::AntiHaltingProxySilenceEnabledKebab,
            ],
            Self::ProxySilenceThreshold => [
                SecurityCriticalKey::AntiHaltingProxySilenceThreshold,
                SecurityCriticalKey::AntiHaltingProxySilenceThresholdKebab,
            ],
            Self::ProxySilenceUnattendedOnly => [
                SecurityCriticalKey::AntiHaltingProxySilenceUnattendedOnly,
                SecurityCriticalKey::AntiHaltingProxySilenceUnattendedOnlyKebab,
            ],
        }
    }
}

/// The detector's settings, decided by the policy floor across both
/// spellings of `[anti_halting]` ([`Self::from_floor`]).
///
/// The fields are what the launcher writes over the merged
/// `AntiHaltingSettings` (`ah-command-trace-server`), field for field:
/// `enabled`, `proxy_silence.enabled`, `proxy_silence.threshold` and
/// `proxy_silence.unattended_only`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SilenceDetectionSettings {
    /// `[anti_halting] enabled`: the table's switch, for the silence detector
    /// and the stall monitor alike.
    pub anti_halting_enabled: bool,
    /// `[anti_halting.proxy_silence] enabled`.
    pub proxy_silence_enabled: bool,
    /// `[anti_halting.proxy_silence] threshold`.
    pub threshold: Duration,
    /// `[anti_halting.proxy_silence] unattended_only`.
    pub unattended_only: bool,
    /// How each setting was decided, in [`SilenceDetectionSetting::ALL`]
    /// order. Empty in [`Self::DEFAULT`].
    pub decisions: Vec<SilenceDetectionDecision>,
}

impl SilenceDetectionSettings {
    /// The spec's defaults (`specs/Configuration.md` §
    /// "`[anti_halting.proxy_silence]` Section" and `[anti_halting]`), the
    /// same values `AntiHaltingSettings::default()` has: what applies to a
    /// setting no trusted layer set, or set to a value it cannot take.
    pub const DEFAULT: Self = Self {
        anti_halting_enabled: true,
        proxy_silence_enabled: false,
        threshold: Duration::from_secs(10 * 60),
        unattended_only: true,
        decisions: Vec::new(),
    };

    /// The detector's settings as the policy floor decided them, across both
    /// spellings of `[anti_halting]`, by the rules in the [module
    /// docs](crate::silence_detection).
    ///
    /// `report` is the launch's floor report: [`apply_policy_floor`] over the
    /// requests of every [`SecurityCriticalKey`] (`ah-cli`'s
    /// `ClampedConsumerKeys::report`, built from
    /// `security_floor::key_requests_from_provenance`), so the session's
    /// grant floor has had its say too. Only the effective values in it are
    /// read; the merged document is not an input, so whether its
    /// `[anti_halting]` table parses cannot change the answer.
    ///
    /// # Errors
    ///
    /// [`SilenceDetectionRefusal`], and the launcher refuses the launch with
    /// it: trusted layers set a setting under both spellings
    /// ([`SilenceDetectionRefusal::AmbiguousSpelling`]), or `report` has no
    /// row for one of the eight keys
    /// ([`SilenceDetectionRefusal::NotEvaluated`]), which means it was not
    /// built over every security-critical key and its silence would read as
    /// the defaults.
    ///
    /// [`apply_policy_floor`]: crate::policy_floor::apply_policy_floor
    pub fn from_floor(report: &PolicyFloorReport) -> Result<Self, SilenceDetectionRefusal> {
        let mut settings = Self::DEFAULT;
        let mut ambiguous = Vec::new();
        let mut not_evaluated = Vec::new();
        for &setting in SilenceDetectionSetting::ALL {
            let [underscore, kebab] = setting.keys();
            let rows = [report.row(underscore), report.row(kebab)];
            let [Some(underscore_row), Some(kebab_row)] = rows else {
                not_evaluated
                    .extend(setting.keys().into_iter().filter(|key| report.row(*key).is_none()));
                continue;
            };
            let found = match settle(underscore_row, kebab_row) {
                Ok(found) => found,
                Err((underscore_scope, kebab_scope)) => {
                    ambiguous.push(AmbiguousSilenceDetectionSetting {
                        setting,
                        underscore_scope,
                        kebab_scope,
                    });
                    continue;
                }
            };
            let ignored =
                [underscore_row, kebab_row].into_iter().filter_map(ignored_value).collect();
            // Exhaustive on purpose: a setting added to the enum does not
            // compile until it is decided here, so it cannot be left at a
            // default nobody chose.
            let source = match setting {
                SilenceDetectionSetting::AntiHaltingEnabled => {
                    decide(found, switch, &mut settings.anti_halting_enabled)
                }
                SilenceDetectionSetting::ProxySilenceEnabled => {
                    decide(found, switch, &mut settings.proxy_silence_enabled)
                }
                SilenceDetectionSetting::ProxySilenceThreshold => {
                    decide(found, threshold, &mut settings.threshold)
                }
                SilenceDetectionSetting::ProxySilenceUnattendedOnly => {
                    decide(found, switch, &mut settings.unattended_only)
                }
            };
            settings.decisions.push(SilenceDetectionDecision {
                setting,
                source,
                ignored,
            });
        }
        if !not_evaluated.is_empty() {
            return Err(SilenceDetectionRefusal::NotEvaluated(not_evaluated));
        }
        if !ambiguous.is_empty() {
            return Err(SilenceDetectionRefusal::AmbiguousSpelling(ambiguous));
        }
        Ok(settings)
    }

    /// Whether the session is watched for silence: both switches on.
    pub fn watches(&self) -> bool {
        self.anti_halting_enabled && self.proxy_silence_enabled
    }

    /// How `setting` was decided, or `None` in [`Self::DEFAULT`].
    pub fn decision(&self, setting: SilenceDetectionSetting) -> Option<&SilenceDetectionDecision> {
        self.decisions.iter().find(|decision| decision.setting == setting)
    }
}

impl Default for SilenceDetectionSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How one [`SilenceDetectionSetting`] was decided.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SilenceDetectionDecision {
    /// The setting.
    pub setting: SilenceDetectionSetting,
    /// Where its value came from.
    pub source: SilenceDetectionSource,
    /// The untrusted layers whose value the floor ignored, at most one per
    /// spelling: the highest-precedence one, as the floor reports it.
    pub ignored: Vec<IgnoredSilenceDetectionValue>,
}

/// Where a [`SilenceDetectionSetting`]'s value came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SilenceDetectionSource {
    /// No trusted layer set it in either spelling: the default.
    Default,
    /// A trusted layer set it, under `key`'s spelling.
    Trusted {
        /// The key the value was read from.
        key: SecurityCriticalKey,
        /// The trusted scope that set it, where the floor names one (it does
        /// not when an untrusted layer repeated the trusted value).
        scope: Option<String>,
    },
    /// A trusted layer set it to `value`, which it cannot take: the default
    /// applies instead.
    MalformedTrustedValue {
        /// The key the value was read from.
        key: SecurityCriticalKey,
        /// The trusted scope that set it, where the floor names one.
        scope: Option<String>,
        /// The value, as the floor received it.
        value: SecurityValue,
    },
}

/// An untrusted layer's value for a silence-detection key, ignored by the
/// floor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IgnoredSilenceDetectionValue {
    /// The key it was written under.
    pub key: SecurityCriticalKey,
    /// The layer that wrote it (`repo`, `repo-user`, `workspace-file`).
    pub by_scope: String,
}

/// Why [`SilenceDetectionSettings::from_floor`] refuses the launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SilenceDetectionRefusal {
    /// Trusted layers set these settings under both spellings of
    /// `[anti_halting]`, so which value applies is ambiguous.
    AmbiguousSpelling(Vec<AmbiguousSilenceDetectionSetting>),
    /// The report has no row for these keys: it was not built over every
    /// security-critical key.
    NotEvaluated(Vec<SecurityCriticalKey>),
}

/// A setting trusted layers set under both spellings of `[anti_halting]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AmbiguousSilenceDetectionSetting {
    /// The setting.
    pub setting: SilenceDetectionSetting,
    /// The trusted scope behind the `[anti_halting]` spelling, where the
    /// floor names one.
    pub underscore_scope: Option<String>,
    /// The trusted scope behind the `[anti-halting]` spelling, where the
    /// floor names one.
    pub kebab_scope: Option<String>,
}

impl fmt::Display for SilenceDetectionRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AmbiguousSpelling(settings) => {
                f.write_str(
                    "the launch is refused: trusted configuration sets session silence \
                     detection under both spellings of the [anti_halting] table, so which \
                     value applies is ambiguous; keep one spelling, `[anti_halting]` or \
                     `[anti-halting]`:",
                )?;
                for (index, ambiguous) in settings.iter().enumerate() {
                    let [underscore, kebab] = ambiguous.setting.keys();
                    let scope = |scope: &Option<String>| {
                        scope.clone().unwrap_or_else(|| "a trusted scope".to_string())
                    };
                    write!(
                        f,
                        "{} `{}` (set by {}) and `{}` (set by {})",
                        if index == 0 { "" } else { ";" },
                        underscore.dotted(),
                        scope(&ambiguous.underscore_scope),
                        kebab.dotted(),
                        scope(&ambiguous.kebab_scope),
                    )?;
                }
                Ok(())
            }
            Self::NotEvaluated(keys) => {
                f.write_str(
                    "the launch is refused: the policy floor's report has no row for the \
                     session silence detection keys",
                )?;
                for (index, key) in keys.iter().enumerate() {
                    write!(
                        f,
                        "{} `{}`",
                        if index == 0 { "" } else { "," },
                        key.dotted()
                    )?;
                }
                f.write_str(
                    "; it must be built over every security-critical key, or detection \
                     would read as the defaults",
                )
            }
        }
    }
}

impl std::error::Error for SilenceDetectionRefusal {}

/// The trusted value the floor settled on for one setting, across its two
/// keys.
enum Found<'a> {
    /// No trusted layer set it in either spelling.
    Nothing,
    /// A trusted layer set it under `row.key`'s spelling.
    Trusted {
        row: &'a KeyOutcome,
        value: &'a SecurityValue,
    },
}

/// Settle one setting from its two rows: the trusted value in the one
/// spelling that has one, or the trusted scopes behind each spelling when
/// both do (an ambiguity, rule 3).
///
/// A row's effective value is trusted by construction: every key here has
/// [`Monotonicity::TrustedScopesOnly`], whose effective value is the
/// highest-precedence trusted layer's, or none (`policy_floor`'s
/// `apply_trusted_scopes_only_floor`); a refused row has none either.
///
/// [`Monotonicity::TrustedScopesOnly`]: crate::policy_floor::Monotonicity::TrustedScopesOnly
fn settle<'a>(
    underscore: &'a KeyOutcome,
    kebab: &'a KeyOutcome,
) -> Result<Found<'a>, (Option<String>, Option<String>)> {
    match (underscore.effective.as_ref(), kebab.effective.as_ref()) {
        (Some(_), Some(_)) => Err((trusted_scope(underscore), trusted_scope(kebab))),
        (Some(value), None) => Ok(Found::Trusted {
            row: underscore,
            value,
        }),
        (None, Some(value)) => Ok(Found::Trusted { row: kebab, value }),
        (None, None) => Ok(Found::Nothing),
    }
}

/// Decide one setting into `field`: the trusted value when the setting can
/// take it (`read`), else the default `field` already holds (rules 4 and 5).
fn decide<T>(
    found: Found<'_>,
    read: fn(&SecurityValue) -> Option<T>,
    field: &mut T,
) -> SilenceDetectionSource {
    match found {
        Found::Nothing => SilenceDetectionSource::Default,
        Found::Trusted { row, value } => match read(value) {
            Some(read) => {
                *field = read;
                SilenceDetectionSource::Trusted {
                    key: row.key,
                    scope: trusted_scope(row),
                }
            }
            None => SilenceDetectionSource::MalformedTrustedValue {
                key: row.key,
                scope: trusted_scope(row),
                value: value.clone(),
            },
        },
    }
}

/// A switch's value: a boolean, and nothing else. `"no"`, `0` or `"false"`
/// are not booleans; reading any of them as `false` is how a malformed value
/// would switch detection off.
fn switch(value: &SecurityValue) -> Option<bool> {
    match value {
        SecurityValue::Bool(on) => Some(*on),
        SecurityValue::Text(_) | SecurityValue::List(_) | SecurityValue::Count(_) => None,
    }
}

/// A threshold's value: duration text in the `[anti_halting]` grammar
/// ([`parse_anti_halting_duration`]). A bare number reaches the floor as its
/// text (`threshold = 5` as `"5"`) and is refused for its missing unit.
fn threshold(value: &SecurityValue) -> Option<Duration> {
    match value {
        SecurityValue::Text(text) => parse_anti_halting_duration(text),
        SecurityValue::Bool(_) | SecurityValue::List(_) | SecurityValue::Count(_) => None,
    }
}

/// The trusted scope behind a row's effective value, where the floor names
/// one: the trusted scope it kept over an ignored untrusted value, or the
/// winning scope when that one is trusted.
fn trusted_scope(row: &KeyOutcome) -> Option<String> {
    match &row.constraint {
        Constraint::UntrustedValueIgnored { trusted_scope, .. } => trusted_scope.clone(),
        _ => row
            .requesting_scope
            .as_ref()
            .filter(|scope| scope.tier != ConfigScopeTier::Untrusted)
            .map(|scope| scope.tag.clone()),
    }
}

/// The untrusted value a row's floor ignored, if it ignored one.
fn ignored_value(row: &KeyOutcome) -> Option<IgnoredSilenceDetectionValue> {
    match &row.constraint {
        Constraint::UntrustedValueIgnored { by_scope, .. } => Some(IgnoredSilenceDetectionValue {
            key: row.key,
            by_scope: by_scope.clone(),
        }),
        _ => None,
    }
}

/// The most terms one `[anti_halting]` duration may have. A bound rather
/// than no bound: the parser runs on configuration text, and nothing legible
/// needs more than `"1h30m15s250ms"`.
const MAX_DURATION_TERMS: usize = 8;

/// Parse a duration in the `[anti_halting]` grammar: one or more
/// `<digits><unit>` terms (`"250ms"`, `"30s"`, `"10m"`, `"1h30m"`), every
/// term with a unit of humantime's vocabulary, at most
/// [`MAX_DURATION_TERMS`] of them. `None` for anything else, a bare number
/// included (`specs/Configuration.md`: "`threshold` **requires a unit**, like
/// every other `[anti_halting]` duration").
///
/// The same grammar as `ah-command-trace-server`'s
/// `anti_halting::config::duration_text::parse`, which deserializes the
/// table; the two must accept the same text, or a threshold this accessor
/// reads would differ from the one the settings show.
pub fn parse_anti_halting_duration(text: &str) -> Option<Duration> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = Duration::ZERO;
    for _ in 0..MAX_DURATION_TERMS {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        if digits == 0 {
            return None;
        }
        let value: u64 = rest[..digits].parse().ok()?;
        rest = rest[digits..].trim_start();
        // Every term carries a unit: a trailing value without one is the bare
        // number this grammar refuses.
        let unit = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        if unit == 0 {
            return None;
        }
        total = total.checked_add(duration_term(value, &rest[..unit])?)?;
        rest = rest[unit..].trim_start();
        if rest.is_empty() {
            return Some(total);
        }
    }
    None
}

/// `value` of one unit of humantime's vocabulary, or `None` for a unit the
/// grammar does not know, which refuses the whole duration rather than
/// guessing.
fn duration_term(value: u64, unit: &str) -> Option<Duration> {
    let seconds = match unit {
        "ms" | "msec" | "msecs" | "millis" | "millisecond" | "milliseconds" => {
            return Some(Duration::from_millis(value));
        }
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
        "d" | "day" | "days" => 86_400,
        _ => return None,
    };
    value.checked_mul(seconds).map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::policy_floor::{
        GrantFloor, KeyClass, KeyRequest, Monotonicity, ScopeRef, SessionPolicy,
        apply_policy_floor, apply_scope_floor, classify_key,
    };

    fn configured(tag: &str) -> ScopeRef {
        ScopeRef::new(tag, ConfigScopeTier::Configured)
    }

    fn untrusted(tag: &str) -> ScopeRef {
        ScopeRef::new(tag, ConfigScopeTier::Untrusted)
    }

    /// A report over every security-critical key, with `histories` for the
    /// keys named and nothing for the rest, as a launch builds it.
    fn report(
        histories: &[(SecurityCriticalKey, Vec<(ScopeRef, SecurityValue)>)],
    ) -> PolicyFloorReport {
        let requests: Vec<KeyRequest> = SecurityCriticalKey::ALL
            .iter()
            .map(|key| KeyRequest {
                key: *key,
                history: histories
                    .iter()
                    .find(|(named, _)| named == key)
                    .map(|(_, history)| history.clone())
                    .unwrap_or_default(),
            })
            .collect();
        apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED)
    }

    /// Each setting names a trusted-scopes-only key under both spellings of
    /// `[anti_halting]`, in [`ANTI_HALTING_TABLES`] order; and every key the
    /// closed set declares in the detector's part of the table is a setting
    /// or `on_silence`, so a detector key declared later cannot be missing
    /// from the accessor (the 2026-12-10 issue: a repository could switch
    /// off the investigation a trusted scope asked for by turning detection
    /// off).
    #[test]
    fn silence_detection_key_scope_each_setting_names_a_key_under_both_spellings() {
        let mut keys = Vec::new();
        for setting in SilenceDetectionSetting::ALL {
            for (table, key) in ANTI_HALTING_TABLES.iter().zip(setting.keys()) {
                let dotted = format!("{table}.{}", setting.path());
                assert_eq!(key.dotted(), dotted);
                assert_eq!(SecurityCriticalKey::from_dotted(&dotted), Some(key));
                assert_eq!(classify_key(&dotted), KeyClass::SecurityCritical(key));
                assert_eq!(key.lattice(), Monotonicity::TrustedScopesOnly, "{dotted}");
                assert_eq!(key.grant_floor(), GrantFloor::LatticeOnly, "{dotted}");
                // A repository's value is ignored over the user's, and alone.
                let (value, constraint) = apply_scope_floor(&KeyRequest {
                    key,
                    history: vec![
                        (configured("user"), SecurityValue::Bool(true)),
                        (untrusted("repo"), SecurityValue::Bool(false)),
                    ],
                });
                assert_eq!(value, Some(SecurityValue::Bool(true)), "{dotted}");
                assert_eq!(
                    constraint,
                    Constraint::UntrustedValueIgnored {
                        by_scope: "repo".to_string(),
                        trusted_scope: Some("user".to_string()),
                    },
                    "{dotted}"
                );
                let (value, _) = apply_scope_floor(&KeyRequest::single(
                    key,
                    untrusted("repo"),
                    SecurityValue::text("9999h"),
                ));
                assert_eq!(value, None, "{dotted}");
                keys.push(key);
            }
        }
        let distinct: HashSet<SecurityCriticalKey> = keys.iter().copied().collect();
        assert_eq!(distinct.len(), 8);

        for key in SecurityCriticalKey::ALL {
            for table in ANTI_HALTING_TABLES {
                let Some(path) = key.dotted().strip_prefix(&format!("{table}.")) else {
                    continue;
                };
                let detector = path == "enabled"
                    || (path.starts_with("proxy_silence.")
                        && !path.starts_with("proxy_silence.investigator."));
                if detector && path != "proxy_silence.on_silence" {
                    assert!(
                        distinct.contains(key),
                        "{} is a detector key the accessor does not name",
                        key.dotted()
                    );
                }
            }
        }
    }

    /// With nothing set, every setting is its default, decided as such.
    #[test]
    fn silence_detection_key_scope_nothing_set_reads_the_defaults() {
        let settings = SilenceDetectionSettings::from_floor(&report(&[])).expect("no refusal");
        assert_eq!(
            (
                settings.anti_halting_enabled,
                settings.proxy_silence_enabled,
                settings.threshold,
                settings.unattended_only,
            ),
            (true, false, Duration::from_secs(600), true)
        );
        assert!(!settings.watches());
        assert_eq!(settings.decisions.len(), SilenceDetectionSetting::ALL.len());
        for decision in &settings.decisions {
            assert_eq!(decision.source, SilenceDetectionSource::Default);
            assert!(decision.ignored.is_empty());
        }
    }

    /// A report that was not built over the detector's keys is refused, not
    /// read as the defaults.
    #[test]
    fn silence_detection_key_scope_a_report_without_the_keys_is_refused() {
        let partial = apply_policy_floor(
            &[KeyRequest {
                key: SecurityCriticalKey::AntiHaltingProxySilenceOnSilence,
                history: Vec::new(),
            }],
            SessionPolicy::UNRESTRICTED,
        );
        let refusal = SilenceDetectionSettings::from_floor(&partial).expect_err("refused");
        let SilenceDetectionRefusal::NotEvaluated(keys) = &refusal else {
            panic!("{refusal:?}");
        };
        assert_eq!(keys.len(), 8);
        assert!(refusal.to_string().contains("`anti-halting.proxy_silence.threshold`"));
    }

    /// The refusal names each ambiguous setting under both spellings and the
    /// scopes behind them.
    #[test]
    fn silence_detection_key_scope_the_ambiguity_names_both_spellings() {
        let [underscore, kebab] = SilenceDetectionSetting::ProxySilenceEnabled.keys();
        let refusal = SilenceDetectionSettings::from_floor(&report(&[
            (
                underscore,
                vec![(configured("system"), SecurityValue::Bool(true))],
            ),
            (
                kebab,
                vec![(configured("user"), SecurityValue::Bool(false))],
            ),
        ]))
        .expect_err("ambiguous");
        assert_eq!(
            refusal,
            SilenceDetectionRefusal::AmbiguousSpelling(vec![AmbiguousSilenceDetectionSetting {
                setting: SilenceDetectionSetting::ProxySilenceEnabled,
                underscore_scope: Some("system".to_string()),
                kebab_scope: Some("user".to_string()),
            }])
        );
        let message = refusal.to_string();
        for part in [
            "refused",
            "ambiguous",
            "`anti_halting.proxy_silence.enabled` (set by system)",
            "`anti-halting.proxy_silence.enabled` (set by user)",
        ] {
            assert!(message.contains(part), "{message}");
        }
    }

    /// The `[anti_halting]` duration grammar: units required, humantime's
    /// vocabulary, several terms, nothing else.
    #[test]
    fn silence_detection_key_scope_the_threshold_grammar_requires_a_unit() {
        for (text, expected) in [
            ("250ms", Duration::from_millis(250)),
            ("30s", Duration::from_secs(30)),
            ("10m", Duration::from_secs(600)),
            ("2 minutes", Duration::from_secs(120)),
            ("1h30m", Duration::from_secs(5_400)),
            ("1h30m15s250ms", Duration::from_millis(5_415_250)),
            ("1d", Duration::from_secs(86_400)),
            ("  9999h  ", Duration::from_secs(9_999 * 3_600)),
        ] {
            assert_eq!(
                parse_anti_halting_duration(text),
                Some(expected),
                "{text:?}"
            );
        }
        for text in [
            "",
            "   ",
            "5",
            "10m5",
            "m",
            "1.5h",
            "-5m",
            "5x",
            "ten minutes",
            "1s1s1s1s1s1s1s1s1s",
            "99999999999999999999s",
        ] {
            assert_eq!(parse_anti_halting_duration(text), None, "{text:?}");
        }
    }
}
