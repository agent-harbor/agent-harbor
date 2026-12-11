// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[anti_halting.process_timeouts]`: **how** a concluded stall reaches the
//! agent, and how often it is reminded while the command stays stuck
//! (`specs/Agent-Anti-Halting.md` § "Process Timeout Delivery and Periodic
//! Backoff"; Agent Notification Channel M11).
//!
//! The escalation ladder decides **whether** a command is stalled
//! (`[anti_halting.timeouts]`: `base_timeout`, the progress-aware extensions,
//! the diagnosis). This table decides what happens once it has:
//!
//! * **the delivery mode** of each conclusion — `monitor` (a class-1 event on
//!   the session's queue, streamed by `ah agent notifications`) or `auto_background`
//!   (the hung foreground command is taken over and the `[AH-ANTI-HALT]` block
//!   returned in its own tool result). [`ProcessTimeouts::resolve`] picks one
//!   per command from the configured [`ProcessTimeoutMode`], whether the
//!   command blocks a foreground tool call ([`CommandLaunch`]) and what the
//!   recorded agent's version-pinned capability record says about reading
//!   `ah agent notifications` output during one ([`ForegroundDeliveryCapability`]);
//! * **the reminder schedule** — while a concluded command stays alive, a
//!   reminder follows the previous notification of it after
//!   `Δt_k = min(initial_timeout × backoff_multiplier^k, max_notification_interval)`
//!   ([`BackoffSchedule`], [`ReminderSchedule`]).
//!
//! ## `initial_timeout` and `base_timeout` are different clocks
//!
//! `[anti_halting.timeouts] base_timeout` (5 minutes by default) is the
//! **detection** deadline: when the ladder starts on a command, before its
//! progress-aware extensions. `[anti_halting.process_timeouts]
//! initial_timeout` (60 seconds by default) is the first **delivery**
//! interval: how long after the conclusion — the first notification — the
//! first reminder follows. The process-timeout table configures delivery only
//! (the spec: "what is configurable under `[anti_halting.process_timeouts]` …
//! is **how** a non-terminating or stalled process timeout notification is
//! delivered"), so `initial_timeout` never moves the conclusion earlier or
//! later, and a command is never reported before the ladder concluded it.
//!
//! ## Time
//!
//! The reminder schedule reads a [`MonitorClock`]: [`SystemClock`] in
//! production, [`ManualClock`] where a test drives the schedule through hours
//! of fake time in microseconds. Nothing here sleeps or polls; whoever owns the
//! monitor checks it on its own tick, and a due reminder is acted on at the
//! first check at or after its due time.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_hang_diag::StallDelivery;
use serde::{Deserialize, Serialize};

use super::config::duration_text;

/// The default `initial_timeout`: the first reminder follows the conclusion
/// by a minute.
pub const DEFAULT_PROCESS_TIMEOUT_INITIAL: Duration = Duration::from_secs(60);

/// The default `backoff_multiplier`: each reminder interval doubles.
pub const DEFAULT_BACKOFF_MULTIPLIER: f64 = 2.0;

/// The default `max_notification_interval`: reminders are never more than
/// half an hour apart.
pub const DEFAULT_MAX_NOTIFICATION_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// `[anti_halting.process_timeouts] mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessTimeoutMode {
    /// Decided per command by the recorded agent's capability record and
    /// whether the command blocks a foreground tool call.
    #[default]
    Auto,
    /// Publish class-1 process-timeout events to the session's queue
    /// (`ah agent notifications`).
    Monitor,
    /// Take the hung foreground command over and return `[AH-ANTI-HALT]` in
    /// its tool result.
    AutoBackground,
}

impl ProcessTimeoutMode {
    /// The spelling the configuration uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Monitor => "monitor",
            Self::AutoBackground => "auto_background",
        }
    }

    /// Read the configuration's spelling (`auto-background` is accepted as
    /// well, since flags and environment variables spell words with dashes).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "auto" => Some(Self::Auto),
            "monitor" => Some(Self::Monitor),
            "auto_background" => Some(Self::AutoBackground),
            _ => None,
        }
    }
}

impl fmt::Display for ProcessTimeoutMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The keys of `[anti_halting.process_timeouts]`.
pub const PROCESS_TIMEOUT_KEYS: &[&str] = &[
    "mode",
    "initial_timeout",
    "backoff_multiplier",
    "max_notification_interval",
];

/// `[anti_halting.process_timeouts]` as the configuration writes it, with the
/// spec's defaults. Durations need a unit (`"60s"`, `"30m"`): a bare number is
/// refused, as everywhere in `[anti_halting]`.
///
/// [`Self::validated`] turns it into the [`ProcessTimeouts`] a monitor runs
/// with, reporting each value it could not use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessTimeoutSettings {
    /// How a concluded stall is delivered. Default `auto`.
    pub mode: ProcessTimeoutMode,
    /// The first reminder interval, after the conclusion. Default 60 s.
    #[serde(with = "duration_text", alias = "initial-timeout")]
    pub initial_timeout: Duration,
    /// How much each reminder interval grows. Default 2.0; at least 1.
    #[serde(alias = "backoff-multiplier")]
    pub backoff_multiplier: f64,
    /// The longest interval between two reminders. Default 30 minutes; never
    /// shorter than `initial_timeout`.
    #[serde(with = "duration_text", alias = "max-notification-interval")]
    pub max_notification_interval: Duration,
}

impl Default for ProcessTimeoutSettings {
    fn default() -> Self {
        Self {
            mode: ProcessTimeoutMode::Auto,
            initial_timeout: DEFAULT_PROCESS_TIMEOUT_INITIAL,
            backoff_multiplier: DEFAULT_BACKOFF_MULTIPLIER,
            max_notification_interval: DEFAULT_MAX_NOTIFICATION_INTERVAL,
        }
    }
}

/// A value of `[anti_halting.process_timeouts]` that could not be used as
/// written, and what is used instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessTimeoutProblem {
    /// The key (`initial_timeout`, `backoff_multiplier`,
    /// `max_notification_interval`).
    pub key: &'static str,
    /// What is wrong and what is used instead.
    pub message: String,
}

/// Why [`ProcessTimeoutSettings::apply_override`] refused a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessTimeoutOverrideError {
    /// The key is not one of [`PROCESS_TIMEOUT_KEYS`].
    #[error("{0:?} is not an [anti_halting.process_timeouts] key")]
    UnknownKey(String),
    /// The value does not parse for the key.
    #[error("{key} = {value:?} is not {expected}")]
    Invalid {
        /// The key.
        key: &'static str,
        /// The value as given.
        value: String,
        /// What the key takes.
        expected: &'static str,
    },
}

impl ProcessTimeoutSettings {
    /// The policy these settings select, and every value that could not be
    /// used as written (each replaced as its message says):
    ///
    /// * `initial_timeout` of zero — the default 60 s (a zero interval would
    ///   remind on every check);
    /// * `backoff_multiplier` below 1 or not a finite number — the default 2
    ///   (below 1 the reminders would grow **more** frequent the longer a
    ///   command stays stuck, the opposite of a backoff);
    /// * `max_notification_interval` shorter than `initial_timeout` — raised
    ///   to `initial_timeout`, so every reminder is that far apart (the cap
    ///   bounds the growth; it cannot undercut the first interval).
    #[must_use]
    pub fn validated(&self) -> (ProcessTimeouts, Vec<ProcessTimeoutProblem>) {
        let mut problems = Vec::new();
        let initial = if self.initial_timeout.is_zero() {
            problems.push(ProcessTimeoutProblem {
                key: "initial_timeout",
                message: format!(
                    "must be longer than zero; the default {} is used",
                    human(DEFAULT_PROCESS_TIMEOUT_INITIAL)
                ),
            });
            DEFAULT_PROCESS_TIMEOUT_INITIAL
        } else {
            self.initial_timeout
        };
        let multiplier = if self.backoff_multiplier.is_finite() && self.backoff_multiplier >= 1.0 {
            self.backoff_multiplier
        } else {
            problems.push(ProcessTimeoutProblem {
                key: "backoff_multiplier",
                message: format!(
                    "{} is not a number of at least 1 (below 1 reminders would grow more \
                     frequent); the default {DEFAULT_BACKOFF_MULTIPLIER} is used",
                    self.backoff_multiplier
                ),
            });
            DEFAULT_BACKOFF_MULTIPLIER
        };
        let cap = if self.max_notification_interval < initial {
            problems.push(ProcessTimeoutProblem {
                key: "max_notification_interval",
                message: format!(
                    "{} is shorter than initial_timeout ({}); reminders are {} apart",
                    human(self.max_notification_interval),
                    human(initial),
                    human(initial)
                ),
            });
            initial
        } else {
            self.max_notification_interval
        };
        (
            ProcessTimeouts {
                mode: self.mode,
                backoff: BackoffSchedule {
                    initial,
                    multiplier,
                    cap,
                },
            },
            problems,
        )
    }

    /// Override `key` with `value` as text — the form an environment
    /// variable or a command-line flag gives it — parsed as the configuration
    /// file's value would be (durations with a unit, the mode's spelling).
    ///
    /// # Errors
    ///
    /// An unknown key, or a value the key does not take; the settings are
    /// left unchanged.
    pub fn apply_override(
        &mut self,
        key: &str,
        value: &str,
    ) -> Result<(), ProcessTimeoutOverrideError> {
        let invalid =
            |key: &'static str, expected: &'static str| ProcessTimeoutOverrideError::Invalid {
                key,
                value: value.to_string(),
                expected,
            };
        match key.replace('-', "_").as_str() {
            "mode" => {
                self.mode = ProcessTimeoutMode::parse(value).ok_or_else(|| {
                    invalid("mode", "one of \"auto\", \"monitor\", \"auto_background\"")
                })?;
            }
            "initial_timeout" => {
                self.initial_timeout = duration_text::parse(value).ok_or_else(|| {
                    invalid(
                        "initial_timeout",
                        "a duration with a unit (\"60s\", \"2m\")",
                    )
                })?;
            }
            "backoff_multiplier" => {
                self.backoff_multiplier = value
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| invalid("backoff_multiplier", "a number"))?;
            }
            "max_notification_interval" => {
                self.max_notification_interval = duration_text::parse(value).ok_or_else(|| {
                    invalid(
                        "max_notification_interval",
                        "a duration with a unit (\"30m\", \"1h\")",
                    )
                })?;
            }
            other => return Err(ProcessTimeoutOverrideError::UnknownKey(other.to_string())),
        }
        Ok(())
    }
}

/// The validated `[anti_halting.process_timeouts]` a monitor runs with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessTimeouts {
    /// The configured mode.
    pub mode: ProcessTimeoutMode,
    /// The reminder intervals.
    pub backoff: BackoffSchedule,
}

impl Default for ProcessTimeouts {
    fn default() -> Self {
        ProcessTimeoutSettings::default().validated().0
    }
}

/// The reminder intervals: `Δt_k = min(initial × multiplier^k, cap)`, `k = 0`
/// being the interval between the conclusion and the first reminder.
///
/// Built only by [`ProcessTimeoutSettings::validated`], so `initial > 0`,
/// `multiplier >= 1` and `cap >= initial` always hold: the intervals never
/// shrink and never reach zero.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackoffSchedule {
    initial: Duration,
    multiplier: f64,
    cap: Duration,
}

impl BackoffSchedule {
    /// `Δt_k`: how long after the `k`-th notification of a command (the
    /// conclusion being the 0th) the next reminder follows.
    #[must_use]
    pub fn interval(&self, k: u32) -> Duration {
        // In floating point, saturating: `multiplier^k` overflows to infinity
        // long before `k` does, and the cap bounds the result either way.
        let exponent = i32::try_from(k).unwrap_or(i32::MAX);
        let seconds = self.initial.as_secs_f64() * self.multiplier.powi(exponent);
        if !seconds.is_finite() || seconds >= self.cap.as_secs_f64() {
            return self.cap;
        }
        Duration::try_from_secs_f64(seconds).map_or(self.cap, |interval| interval.min(self.cap))
    }

    /// `initial_timeout`.
    #[must_use]
    pub fn initial(&self) -> Duration {
        self.initial
    }

    /// `backoff_multiplier`.
    #[must_use]
    pub fn multiplier(&self) -> f64 {
        self.multiplier
    }

    /// `max_notification_interval`.
    #[must_use]
    pub fn cap(&self) -> Duration {
        self.cap
    }
}

/// When the reminders of one concluded command are due.
///
/// Anchored at the conclusion: reminder `r` is due `Δt_(r-1)` after reminder
/// `r - 1` was **due** (not after it was sent), so a reminder delayed by its
/// re-diagnosis or by a late check does not push the rest of the schedule
/// back. A check so late that the next slot has already passed restarts the
/// schedule from now instead of sending a burst of overdue reminders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReminderSchedule {
    backoff: BackoffSchedule,
    sent: u32,
    due: Instant,
}

impl ReminderSchedule {
    /// The schedule of a command concluded at `concluded_at`.
    #[must_use]
    pub fn start(backoff: BackoffSchedule, concluded_at: Instant) -> Self {
        Self {
            backoff,
            sent: 0,
            due: concluded_at + backoff.interval(0),
        }
    }

    /// When the next reminder is due.
    #[must_use]
    pub fn due(&self) -> Instant {
        self.due
    }

    /// Whether the next reminder is due at `now`.
    #[must_use]
    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.due
    }

    /// How many reminders have been sent.
    #[must_use]
    pub fn sent(&self) -> u32 {
        self.sent
    }

    /// The interval after the reminder about to be sent: `Δt_(sent + 1)`.
    #[must_use]
    pub fn next_interval(&self) -> Duration {
        self.backoff.interval(self.sent.saturating_add(1))
    }

    /// Record that the due reminder was sent at `now`; returns its number
    /// (1 for the first) and the interval until the next one.
    pub fn record_sent(&mut self, now: Instant) -> (u32, Duration) {
        self.sent = self.sent.saturating_add(1);
        let next_in = self.backoff.interval(self.sent);
        self.due += next_in;
        if self.due <= now {
            self.due = now + next_in;
        }
        (self.sent, next_in)
    }

    /// The due reminder was not sent (the command is ending, or could not be
    /// looked at): try again one interval from `now`, without counting it.
    pub fn defer(&mut self, now: Instant) {
        self.due = now + self.backoff.interval(self.sent);
    }
}

/// Whether a command blocks a **foreground** tool call of the agent.
///
/// A foreground tool call waits for the command; a command the agent launched
/// in the background — or moved there — does not hold the agent's turn, so
/// the agent can read `ah agent notifications` output whatever its harness. The
/// spec: processes "launched asynchronously or in the background (so no
/// foreground tool call is blocked waiting on stdout EOF)" use `monitor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandLaunch {
    /// Nothing the agent reported says its tool call returned: the call waits
    /// on the command.
    Foreground,
    /// The agent reported that the tool call which started the command
    /// returned while the command keeps running.
    Background {
        /// What the agent reported, for the log.
        evidence: String,
    },
}

/// What the recorded agent's version-pinned capability record says about a
/// foreground command: can the agent receive and act on `ah agent notifications`
/// output while one is in flight?
///
/// The live monitor's owner derives it from the agent's
/// `NotificationCapability` (`ah_agents::notification_capability`). An agent
/// whose record verifies no background stream-watching tool for its reported
/// version — or that is not known at all — cannot (the spec: "An agent with
/// no verified stream tool is treated the same way" as Claude Code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundDeliveryCapability {
    /// The agent receives and can act on `ah agent notifications` output while a
    /// foreground command runs.
    pub acts_during_foreground_command: bool,
    /// Why, for the log: the record's row and the reported version, or why
    /// there is none.
    pub basis: String,
}

impl ForegroundDeliveryCapability {
    /// An agent nothing is known about: like an agent with no verified stream
    /// tool, it is assumed to be blocked by a foreground command.
    #[must_use]
    pub fn unknown_agent(why: impl Into<String>) -> Self {
        Self {
            acts_during_foreground_command: false,
            basis: why.into(),
        }
    }
}

/// How one command's stall is delivered, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDelivery {
    /// The mode the command resolved to: [`ProcessTimeoutMode::Monitor`] or
    /// [`ProcessTimeoutMode::AutoBackground`], never `Auto`.
    pub mode: ProcessTimeoutMode,
    /// The delivery its conclusion records.
    pub delivery: StallDelivery,
    /// Why, for the log.
    pub reason: String,
}

impl ProcessTimeouts {
    /// The delivery of a stall in a command launched as `launch`, of an agent
    /// whose capability record says `agent`.
    ///
    /// In order:
    ///
    /// 1. a command launched in the background is delivered on the queue
    ///    (`monitor`) whatever the mode: no tool call waits on it, so there is
    ///    no tool result to carry `[AH-ANTI-HALT]`, and the agent's turn is
    ///    free to read the queue;
    /// 2. `mode = "monitor"` delivers on the queue;
    /// 3. `mode = "auto_background"` takes the foreground command over
    ///    (in-band);
    /// 4. `mode = "auto"` delivers on the queue when the agent acts on
    ///    `ah agent notifications` output during a foreground command, and in-band
    ///    when it cannot (Claude Code; every agent with no verified stream
    ///    tool, or an unverified version).
    #[must_use]
    pub fn resolve(
        &self,
        launch: &CommandLaunch,
        agent: &ForegroundDeliveryCapability,
    ) -> ResolvedDelivery {
        let monitor = |reason: String| ResolvedDelivery {
            mode: ProcessTimeoutMode::Monitor,
            delivery: StallDelivery::Monitor,
            reason,
        };
        let in_band = |reason: String| ResolvedDelivery {
            mode: ProcessTimeoutMode::AutoBackground,
            delivery: StallDelivery::InBand,
            reason,
        };
        match (launch, self.mode) {
            (CommandLaunch::Background { evidence }, _) => monitor(format!(
                "the command runs in the background ({evidence}): no foreground tool call waits \
                 on it"
            )),
            (CommandLaunch::Foreground, ProcessTimeoutMode::Monitor) => {
                monitor("[anti_halting.process_timeouts] mode = \"monitor\"".to_string())
            }
            (CommandLaunch::Foreground, ProcessTimeoutMode::AutoBackground) => {
                in_band("[anti_halting.process_timeouts] mode = \"auto_background\"".to_string())
            }
            (CommandLaunch::Foreground, ProcessTimeoutMode::Auto)
                if agent.acts_during_foreground_command =>
            {
                monitor(format!(
                    "mode = \"auto\": the agent acts on `ah agent notifications` output during a \
                     foreground command ({})",
                    agent.basis
                ))
            }
            (CommandLaunch::Foreground, ProcessTimeoutMode::Auto) => in_band(format!(
                "mode = \"auto\": a foreground command blocks the agent from reading `ah agent \
                 monitor` output ({})",
                agent.basis
            )),
        }
    }
}

/// The time the reminder schedule runs on.
pub trait MonitorClock: Send + Sync + fmt::Debug {
    /// Now.
    fn now(&self) -> Instant;
}

/// Real time.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl MonitorClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Time that moves only when told to: a test drives a reminder schedule
/// through hours with [`Self::advance`]. Clones share one time.
#[derive(Debug, Clone)]
pub struct ManualClock {
    now: Arc<Mutex<Instant>>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ManualClock {
    /// A clock standing at the real now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// Move the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        let mut now = self.now.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *now += by;
    }
}

impl MonitorClock for ManualClock {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// `duration` the way the configuration writes one.
fn human(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis > 0 && millis.is_multiple_of(3_600_000) {
        format!("{}h", millis / 3_600_000)
    } else if millis > 0 && millis.is_multiple_of(60_000) {
        format!("{}m", millis / 60_000)
    } else if millis.is_multiple_of(1_000) {
        format!("{}s", millis / 1_000)
    } else {
        format!("{millis}ms")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(json: serde_json::Value) -> ProcessTimeoutSettings {
        serde_json::from_value(json).expect("the table loads")
    }

    /// The spec's table loads with the spec's defaults (`auto`, 60 s, 2.0,
    /// 30 m), every key reads its documented spelling, and a duration without
    /// a unit is refused rather than read as seconds.
    #[test]
    fn test_process_timeout_settings_follow_the_spec() {
        let (defaults, problems) = ProcessTimeoutSettings::default().validated();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(defaults.mode, ProcessTimeoutMode::Auto);
        assert_eq!(defaults.backoff.initial(), Duration::from_secs(60));
        assert_eq!(defaults.backoff.multiplier(), 2.0);
        assert_eq!(defaults.backoff.cap(), Duration::from_secs(1800));
        assert_eq!(defaults, ProcessTimeouts::default());

        let configured = settings(serde_json::json!({
            "mode": "auto_background",
            "initial_timeout": "90s",
            "backoff_multiplier": 1.5,
            "max_notification_interval": "1h",
        }));
        assert_eq!(configured.mode, ProcessTimeoutMode::AutoBackground);
        let (policy, problems) = configured.validated();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(policy.backoff.initial(), Duration::from_secs(90));
        assert_eq!(policy.backoff.multiplier(), 1.5);
        assert_eq!(policy.backoff.cap(), Duration::from_secs(3600));
        for mode in ["auto", "monitor", "auto_background"] {
            let parsed = settings(serde_json::json!({ "mode": mode }));
            assert_eq!(parsed.mode.as_str(), mode);
        }
        assert!(
            serde_json::from_value::<ProcessTimeoutSettings>(
                serde_json::json!({ "initial_timeout": 60 })
            )
            .is_err(),
            "a bare number is ambiguous and refused"
        );
        assert!(
            serde_json::from_value::<ProcessTimeoutSettings>(
                serde_json::json!({ "mode": "sometimes" })
            )
            .is_err(),
            "an unknown mode is refused"
        );
    }

    /// Values that cannot be used are each reported and replaced as the
    /// report says: a zero `initial_timeout`, a `backoff_multiplier` below 1
    /// (or not finite), and a `max_notification_interval` below
    /// `initial_timeout`.
    #[test]
    fn test_process_timeout_settings_are_validated() {
        let (policy, problems) = settings(serde_json::json!({
            "initial_timeout": "0s",
            "backoff_multiplier": 0.5,
            "max_notification_interval": "30s",
        }))
        .validated();
        let said = |key: &str, needle: &str| {
            problems
                .iter()
                .any(|problem| problem.key == key && problem.message.contains(needle))
        };
        assert!(said("initial_timeout", "default 1m"), "{problems:?}");
        assert!(said("backoff_multiplier", "at least 1"), "{problems:?}");
        assert!(
            said("max_notification_interval", "shorter than initial_timeout"),
            "{problems:?}"
        );
        assert_eq!(policy.backoff.initial(), Duration::from_secs(60));
        assert_eq!(policy.backoff.multiplier(), 2.0);
        assert_eq!(
            policy.backoff.cap(),
            Duration::from_secs(60),
            "the cap is raised to the first interval"
        );

        let (policy, problems) = ProcessTimeoutSettings {
            backoff_multiplier: f64::NAN,
            ..ProcessTimeoutSettings::default()
        }
        .validated();
        assert_eq!(policy.backoff.multiplier(), 2.0);
        assert_eq!(problems.len(), 1);

        // A multiplier of exactly 1 is a valid (constant) schedule.
        let (policy, problems) = ProcessTimeoutSettings {
            backoff_multiplier: 1.0,
            ..ProcessTimeoutSettings::default()
        }
        .validated();
        assert!(problems.is_empty());
        assert_eq!(policy.backoff.interval(7), Duration::from_secs(60));
    }

    /// Environment variables and flags override a key as text, parsed as the
    /// file's value would be; an unknown key or an unusable value is refused
    /// and changes nothing.
    #[test]
    fn test_process_timeout_overrides_parse_like_the_file() {
        let mut settings = ProcessTimeoutSettings::default();
        settings.apply_override("mode", "monitor").expect("mode");
        settings.apply_override("initial-timeout", "2m").expect("initial");
        settings.apply_override("backoff_multiplier", " 3 ").expect("multiplier");
        settings.apply_override("max_notification_interval", "1h").expect("cap");
        assert_eq!(
            settings,
            ProcessTimeoutSettings {
                mode: ProcessTimeoutMode::Monitor,
                initial_timeout: Duration::from_secs(120),
                backoff_multiplier: 3.0,
                max_notification_interval: Duration::from_secs(3600),
            }
        );
        settings.apply_override("mode", "auto-background").expect("dashed mode");
        assert_eq!(settings.mode, ProcessTimeoutMode::AutoBackground);
        let before = settings.clone();
        assert!(matches!(
            settings.apply_override("mode", "always"),
            Err(ProcessTimeoutOverrideError::Invalid { key: "mode", .. })
        ));
        assert!(matches!(
            settings.apply_override("initial_timeout", "60"),
            Err(ProcessTimeoutOverrideError::Invalid {
                key: "initial_timeout",
                ..
            })
        ));
        assert!(matches!(
            settings.apply_override("warp", "9"),
            Err(ProcessTimeoutOverrideError::UnknownKey(_))
        ));
        assert_eq!(settings, before, "a refused override changes nothing");
    }

    /// `Δt_k = min(initial × multiplier^k, cap)`: 60 s, 2 m, 4 m, 8 m, 16 m,
    /// then capped at 30 m for good — also where `multiplier^k` overflows.
    #[test]
    fn test_backoff_intervals_grow_geometrically_up_to_the_cap() {
        let backoff = ProcessTimeouts::default().backoff;
        let minutes: Vec<f64> = (0..8).map(|k| backoff.interval(k).as_secs_f64() / 60.0).collect();
        assert_eq!(minutes, [1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 30.0]);
        assert_eq!(backoff.interval(u32::MAX), Duration::from_secs(1800));
    }

    /// The schedule is anchored at the conclusion and at each **due** time —
    /// a reminder sent late does not delay the next — and a check so late
    /// that the next slot already passed restarts from now, never bursting.
    #[test]
    fn test_reminder_schedule_is_anchored_and_never_bursts() {
        let backoff = ProcessTimeouts::default().backoff;
        let t0 = Instant::now();
        let mut schedule = ReminderSchedule::start(backoff, t0);
        assert_eq!(schedule.due(), t0 + Duration::from_secs(60));
        assert!(!schedule.is_due(t0 + Duration::from_secs(59)));
        assert!(schedule.is_due(t0 + Duration::from_secs(60)));
        // Sent 5 s late (the re-diagnosis took a while): the next slot is
        // still 60 s + 120 s after the conclusion.
        assert_eq!(
            schedule.record_sent(t0 + Duration::from_secs(65)),
            (1, Duration::from_secs(120))
        );
        assert_eq!(schedule.due(), t0 + Duration::from_secs(180));
        // A check an hour late: one reminder now, the next a full interval on.
        let late = t0 + Duration::from_secs(3600);
        assert_eq!(schedule.record_sent(late), (2, Duration::from_secs(240)));
        assert_eq!(schedule.due(), late + Duration::from_secs(240));
        // A deferred slot is retried an interval later, uncounted.
        schedule.defer(late);
        assert_eq!(schedule.sent(), 2);
        assert_eq!(schedule.due(), late + Duration::from_secs(240));
    }

    #[test]
    fn manual_clock_moves_only_when_told() {
        let clock = ManualClock::new();
        let shared = clock.clone();
        let start = clock.now();
        assert_eq!(clock.now(), start);
        shared.advance(Duration::from_secs(3600));
        assert_eq!(clock.now(), start + Duration::from_secs(3600));
    }

    /// A refused value's message names its durations the way the
    /// configuration writes them — whole hours in `h`, whole minutes in `m`,
    /// whole seconds in `s` (zero included), anything else in `ms` — so the
    /// operator recognises the value they wrote.
    #[test]
    fn test_process_timeout_problems_name_durations_as_the_configuration_writes_them() {
        let message = |json: serde_json::Value| {
            let (_, problems) = settings(json).validated();
            match problems.as_slice() {
                [problem] if problem.key == "max_notification_interval" => problem.message.clone(),
                other => panic!("expected one max_notification_interval problem, got {other:?}"),
            }
        };
        assert_eq!(
            message(serde_json::json!({
                "initial_timeout": "2h",
                "max_notification_interval": "1h",
            })),
            "1h is shorter than initial_timeout (2h); reminders are 2h apart"
        );
        assert_eq!(
            message(serde_json::json!({ "max_notification_interval": "0s" })),
            "0s is shorter than initial_timeout (1m); reminders are 1m apart"
        );
        assert_eq!(
            message(serde_json::json!({
                "initial_timeout": "90s",
                "max_notification_interval": "1500ms",
            })),
            "1500ms is shorter than initial_timeout (90s); reminders are 90s apart"
        );
    }

    /// A mode displays as the spelling the configuration takes, so a message
    /// that names one can be pasted back into `[anti_halting.process_timeouts]`.
    #[test]
    fn test_process_timeout_modes_display_as_the_configuration_spells_them() {
        for mode in [
            ProcessTimeoutMode::Auto,
            ProcessTimeoutMode::Monitor,
            ProcessTimeoutMode::AutoBackground,
        ] {
            let shown = mode.to_string();
            assert_eq!(shown, mode.as_str());
            assert_eq!(ProcessTimeoutMode::parse(&shown), Some(mode));
        }
        assert_eq!(
            ProcessTimeoutMode::AutoBackground.to_string(),
            "auto_background"
        );
    }
}
