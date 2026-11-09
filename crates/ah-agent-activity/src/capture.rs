// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The restart capture (Live-Upgrades.md § The restart capture, LU-AREQ9):
//! the `session.restart.capture` event the runner writes before every restart.
//!
//! Commands, prompts and queued input pass through the secret shielding's
//! detector before they are written, and are replaced by `[redacted]`.
//! Environments are never captured, and the draft never is. A class the agent's
//! declaration does not observe is written as `"unobservable"`, never as empty.

use std::sync::OnceLock;

use ah_credentials::secret_patterns::find_assigned_secret_spans;
use regex::{Captures, Regex};
use serde::{Serialize, Serializer};

use crate::record::{ActivityItem, ActivityRecord, Observed, Ui};

/// The replacement for every span the shielding detects.
const REDACTED: &str = "[redacted]";

/// Why the runner restarted the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartCause {
    /// An agent upgrade at a safe checkpoint or `ah upgrade --now`.
    Upgrade,
    /// A supervisor restart (Agent-Session-Supervision.md).
    SupervisorRestart,
    /// A crash, OOM, vanished process, host reboot or maintenance recovery.
    Recovery,
}

/// The agent a session ran when it stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AgentIdentity {
    pub software: String,
    pub version: String,
}

/// Which classes the agent's live-upgrade declaration can observe. A class not
/// observed is captured as `"unobservable"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureSources {
    pub background: bool,
    pub watchers: bool,
    pub schedules: bool,
    pub ui: bool,
    pub queued_input: bool,
}

/// Everything the capture needs besides the record itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureInput {
    pub cause: RestartCause,
    pub captured_at: String,
    pub runner_generation: u64,
    pub agent: AgentIdentity,
    pub sources: CaptureSources,
    /// What the agent's own report says about its state (`agent_report` of the
    /// capture). `available` is false when the declaration names no report.
    pub agent_report: AgentReportCapture,
    /// Discrepancies logged for this session so far.
    pub discrepancies: usize,
    /// The age of the snapshot the record comes from, when it is stale.
    pub stale_age_ms: Option<u64>,
}

/// The agent's own report, as the capture records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AgentReportCapture {
    pub available: bool,
    pub detail: String,
}

/// A captured value, or the marker for a class no source can observe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Captured<T> {
    Value(T),
    Unobservable,
}

impl<T: Serialize> Serialize for Captured<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Captured::Value(value) => value.serialize(serializer),
            Captured::Unobservable => serializer.serialize_str("unobservable"),
        }
    }
}

/// The screen as captured: which state it shows and what the menu or dialog
/// says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UiCapture {
    pub screen: &'static str,
    pub menu: Option<String>,
    pub dialog: Option<String>,
}

/// The `session.restart.capture` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RestartCapture {
    pub kind: &'static str,
    pub cause: RestartCause,
    pub captured_at: String,
    pub runner_generation: u64,
    pub agent: AgentIdentity,
    pub background: Captured<Vec<ActivityItem>>,
    pub watchers: Captured<Vec<ActivityItem>>,
    pub schedules: Captured<Vec<ActivityItem>>,
    pub ui: Captured<UiCapture>,
    pub queued_input: Captured<Vec<String>>,
    pub agent_report: AgentReportCapture,
    pub discrepancies: usize,
    /// Set when the capture was built from a snapshot written before the process
    /// died (an unplanned restart), with the snapshot's age.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale: Option<Stale>,
}

/// The age of the activity snapshot a capture was built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Stale {
    pub age_ms: u64,
}

impl RestartCapture {
    /// The capture of a planned restart, built from `tracker` at the stop (an
    /// upgrade's `PrepareUpgrade` writes it before it stops the agent, LU-M6;
    /// an unplanned restart builds its capture from the last snapshot instead,
    /// [`crate::recovery_capture`]). `captured_at` is the stop's RFC 3339 time.
    /// The classes read are those of the agent's declaration; an agent the spec
    /// does not name observes none.
    pub fn at_stop(
        tracker: &crate::tracker::ActivityTracker,
        cause: RestartCause,
        software: &str,
        version: &str,
        runner_generation: u64,
        captured_at: &str,
    ) -> Self {
        let sources = crate::declaration::declaration_for_software(software)
            .map_or_else(CaptureSources::default, |declaration| {
                declaration.capture_sources()
            });
        Self::capture(
            tracker.record(),
            &CaptureInput {
                cause,
                captured_at: captured_at.to_string(),
                runner_generation,
                agent: AgentIdentity {
                    software: software.to_string(),
                    version: version.to_string(),
                },
                sources,
                agent_report: AgentReportCapture {
                    available: false,
                    detail: "the declaration names no report the runner reads".to_string(),
                },
                discrepancies: tracker.discrepancies().len(),
                stale_age_ms: None,
            },
        )
    }

    /// Captures `record` for a restart described by `input`. Only the classes
    /// `input.sources` observes are read; the draft is never read.
    pub fn capture(record: &ActivityRecord, input: &CaptureInput) -> Self {
        let sources = input.sources;
        Self {
            kind: "session.restart.capture",
            cause: input.cause,
            captured_at: input.captured_at.clone(),
            runner_generation: input.runner_generation,
            agent: input.agent.clone(),
            background: class(&record.background, sources.background),
            watchers: class(&record.watchers, sources.watchers),
            schedules: class(&record.schedules, sources.schedules),
            ui: ui(&record.ui, sources.ui),
            queued_input: queued(&record.queued_input, sources.queued_input),
            agent_report: input.agent_report.clone(),
            discrepancies: input.discrepancies,
            stale: input.stale_age_ms.map(|age_ms| Stale { age_ms }),
        }
    }
}

/// Captures one item class, redacting each item. An unobservable class is
/// recorded as unobservable whether the record could not read it or the
/// declaration does not observe it.
fn class(field: &Observed, observable: bool) -> Captured<Vec<ActivityItem>> {
    match field {
        Observed::Known(items) if observable => {
            Captured::Value(items.iter().map(redact_item).collect())
        }
        _ => Captured::Unobservable,
    }
}

/// The queued prompts, as the spec writes them: a list of their redacted texts.
fn queued(field: &Observed, observable: bool) -> Captured<Vec<String>> {
    match field {
        Observed::Known(items) if observable => Captured::Value(
            items.iter().filter_map(|item| item.text.as_deref().map(redact_text)).collect(),
        ),
        _ => Captured::Unobservable,
    }
}

fn ui(ui: &Ui, observable: bool) -> Captured<UiCapture> {
    let screen = match ui {
        Ui::IdlePrompt => "idle-prompt",
        Ui::Menu(_) => "menu",
        Ui::Question => "question",
        Ui::Permission => "permission",
        Ui::Dialog(_) => "dialog",
        Ui::Unknown => return Captured::Unobservable,
    };
    if !observable {
        return Captured::Unobservable;
    }
    Captured::Value(UiCapture {
        screen,
        menu: match ui {
            Ui::Menu(title) => Some(redact_text(title)),
            _ => None,
        },
        dialog: match ui {
            Ui::Dialog(title) => Some(redact_text(title)),
            _ => None,
        },
    })
}

pub(crate) fn redact_item(item: &ActivityItem) -> ActivityItem {
    ActivityItem {
        command: item.command.as_deref().map(redact_text),
        text: item.text.as_deref().map(redact_text),
        ..item.clone()
    }
}

/// Replaces every secret the shielding detector finds in `text` with
/// `[redacted]`.
///
/// Two passes. First, the value of every secret-named assignment is replaced
/// whole, so `DB_PASSWORD=hunter2` and `password="correct horse battery"` lose
/// their entire value. The shielding detector's word boundary misses a keyword
/// that follows an underscore, and it stops at whitespace inside quotes. Then
/// the detector finds the credential formats it knows (tokens, keys, PEM
/// blocks) anywhere in what is left. Spans are replaced from the end so earlier
/// offsets stay valid.
pub fn redact_text(text: &str) -> String {
    let assigned = keyword_assignment()
        .replace_all(text, |caps: &Captures| format!("{}{REDACTED}", &caps[1]))
        .into_owned();
    let mut out = assigned.clone();
    for span in find_assigned_secret_spans(&assigned).iter().rev() {
        if out.is_char_boundary(span.start) && out.is_char_boundary(span.end) {
            out.replace_range(span.start..span.end, REDACTED);
        }
    }
    out
}

/// A secret-named key, an `=` or `:` (optionally after a closing quote, as in
/// JSON), then the value. Group 1 keeps the key and separator; group 2 is the
/// value: a double-quoted or single-quoted string, or a bare run.
fn keyword_assignment() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r#"(?i)([A-Za-z0-9_\-]*(?:password|passwd|token|secret|api[_-]?key|private[_-]?key|credential)[A-Za-z0-9_\-]*"?\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s"',;&<>]+)"#,
        )
        .expect("the keyword-assignment pattern is a valid regular expression")
    })
}
