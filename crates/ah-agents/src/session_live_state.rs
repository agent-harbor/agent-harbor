// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Still-active scheduled and background work of a source session, and what
//! a migration does with it (`specs/Native-Session-Migration.md` R7, trap
//! T8).
//!
//! A session file carries history, not live state: a recurring schedule or a
//! background command belongs to the source agent's process. The per-agent
//! extractors (AntiGravity: [`crate::agy_session::live_state`]) produce
//! [`LiveStateItem`]s; this module decides each item's
//! [`LiveStateDisposition`] for a target agent, renders the text report, and
//! assembles the Claude Code re-arm prompt.
//!
//! The re-arm prompt is meant to be passed as the first prompt of the resumed
//! session (`claude --resume <id> '<prompt>'`). It is never injected into the
//! session file: a re-arm has to run against the live session, and an
//! injected user turn would only sit in the history until the operator typed
//! something. Nothing here writes Claude Code's `scheduled_tasks.json`, whose
//! schema is undocumented.

use std::fmt;

use serde::Serialize;

use ah_core::AgentType;

/// What kind of live work an item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStateKind {
    /// A recurring schedule (AntiGravity `schedule` with `CronExpression`).
    RecurringCron,
    /// A one-shot timer (AntiGravity `schedule` with `DurationSeconds`,
    /// usually with a `TimerCondition` naming a background task).
    OneShotWait,
    /// A command still running in the background (AntiGravity
    /// `run_command`).
    BackgroundCommand,
}

impl fmt::Display for LiveStateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LiveStateKind::RecurringCron => "recurring cron",
            LiveStateKind::OneShotWait => "one-shot wait",
            LiveStateKind::BackgroundCommand => "background command",
        })
    }
}

/// What the migration does with an item (R7's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStateDisposition {
    /// The target can re-create it; the re-arm prompt says how.
    Rearm,
    /// It cannot travel; the report and the re-arm prompt say so.
    Dropped,
}

impl fmt::Display for LiveStateDisposition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LiveStateDisposition::Rearm => "rearm",
            LiveStateDisposition::Dropped => "dropped",
        })
    }
}

/// Where the status that made an item live came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStatusSource {
    /// The source's authoritative store (AntiGravity `steps.status`).
    Database,
    /// The transcript mirror, used when there is no readable database or it
    /// has no row for the step.
    Transcript,
}

impl fmt::Display for LiveStatusSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LiveStatusSource::Database => "database",
            LiveStatusSource::Transcript => "transcript",
        })
    }
}

/// One item of still-active scheduled or background work in the source
/// (R7). The first five fields are the ones R7 names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveStateItem {
    pub kind: LiveStateKind,
    /// The cron expression (recurring), or the delay as `<N>s` (one-shot).
    pub schedule: Option<String>,
    /// The prompt the schedule fires.
    pub prompt: Option<String>,
    /// The source agent's task ID.
    pub source_task_id: Option<String>,
    /// `None` when there is no target to decide for (`session-file inspect`).
    pub disposition: Option<LiveStateDisposition>,
    /// The command line of a background command.
    pub command: Option<String>,
    /// What a one-shot wait waits on (AntiGravity `TimerCondition`, usually
    /// a background task ID).
    pub timer_condition: Option<String>,
    /// The source step that made the call.
    pub source_step_index: u64,
    /// Where the `RUNNING` status that makes the item live was read.
    pub status_from: LiveStatusSource,
}

impl LiveStateItem {
    /// A one-line description: what it is, its schedule, prompt or command,
    /// and the source task.
    pub fn describe(&self) -> String {
        let mut out = self.kind.to_string();
        match self.kind {
            LiveStateKind::RecurringCron => {
                if let Some(schedule) = &self.schedule {
                    out.push_str(&format!(" {}", quoted(schedule)));
                }
            }
            LiveStateKind::OneShotWait => {
                if let Some(schedule) = &self.schedule {
                    out.push_str(&format!(" after {schedule}"));
                }
                if let Some(condition) = &self.timer_condition {
                    out.push_str(&format!(" on {}", quoted(condition)));
                }
            }
            LiveStateKind::BackgroundCommand => {
                if let Some(command) = &self.command {
                    out.push_str(&format!(" `{command}`"));
                }
            }
        }
        if let Some(prompt) = &self.prompt {
            out.push_str(&format!(", prompt {}", quoted(prompt)));
        }
        if let Some(task) = &self.source_task_id {
            out.push_str(&format!(" (source task {task})"));
        }
        out
    }
}

/// A string as a JSON string literal: unambiguous for any content
/// (quotes, newlines) in a report or a prompt.
fn quoted(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

/// R7's mapping for `target`. Claude Code re-creates recurring crons with
/// `CronCreate`; everything else, and every item for a target with no
/// re-arm mechanism, is dropped.
pub fn disposition_for(kind: LiveStateKind, target: &AgentType) -> LiveStateDisposition {
    match (kind, target) {
        (LiveStateKind::RecurringCron, AgentType::ClaudeCode) => LiveStateDisposition::Rearm,
        _ => LiveStateDisposition::Dropped,
    }
}

/// `items` with their dispositions for `target`.
pub fn with_dispositions(mut items: Vec<LiveStateItem>, target: &AgentType) -> Vec<LiveStateItem> {
    for item in &mut items {
        item.disposition = Some(disposition_for(item.kind, target));
    }
    items
}

/// How long Claude Code keeps a recurring `CronCreate` job.
pub const CLAUDE_RECURRING_CRON_EXPIRY: &str = "7 days";

/// The Claude Code re-arm prompt for `items` (R7): it says the session was
/// migrated from `source_agent`, lists what to re-create with `CronCreate`
/// (same cron expression and prompt, with the 7-day expiry of recurring
/// jobs), and what was dropped. `source_live` says whether the source agent
/// still runs (R6), which decides what is said about background commands.
///
/// `None` when there is nothing to re-arm or drop.
pub fn claude_rearm_prompt(
    source_agent: &str,
    items: &[LiveStateItem],
    source_live: bool,
) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let disposition = |item: &LiveStateItem| {
        item.disposition
            .unwrap_or_else(|| disposition_for(item.kind, &AgentType::ClaudeCode))
    };
    let rearm: Vec<&LiveStateItem> = items
        .iter()
        .filter(|item| disposition(item) == LiveStateDisposition::Rearm)
        .collect();
    let dropped: Vec<&LiveStateItem> = items
        .iter()
        .filter(|item| disposition(item) == LiveStateDisposition::Dropped)
        .collect();

    let mut out = format!(
        "This session was migrated from {source_agent} with `ah session migrate`. Scheduled and \
         background work does not travel in a session file, so the live work of the source is listed \
         below.\n"
    );
    if !rearm.is_empty() {
        out.push_str(&format!(
            "\nRe-create these recurring jobs now with CronCreate, using exactly the cron \
             expression and prompt given. Recurring CronCreate jobs expire after \
             {CLAUDE_RECURRING_CRON_EXPIRY}; re-create them then if the work must go on.\n"
        ));
        for (n, item) in rearm.iter().enumerate() {
            out.push_str(&format!(
                "{}. cron: {}\n   prompt: {}\n",
                n + 1,
                quoted(item.schedule.as_deref().unwrap_or_default()),
                quoted(item.prompt.as_deref().unwrap_or_default()),
            ));
            if let Some(task) = &item.source_task_id {
                out.push_str(&format!("   (was source task {task})\n"));
            }
        }
    }
    if !dropped.is_empty() {
        out.push_str(
            "\nDropped, not re-created (tell the user about them; do not re-create them unless \
             asked):\n",
        );
        for item in dropped {
            out.push_str(&format!(
                "- {}: {}\n",
                item.describe(),
                drop_reason(item, source_live)
            ));
        }
    }
    Some(out.trim_end().to_string())
}

/// Why `item` was dropped, for the re-arm prompt.
fn drop_reason(item: &LiveStateItem, source_live: bool) -> &'static str {
    match item.kind {
        LiveStateKind::BackgroundCommand if source_live => {
            "it ran under the process of the source agent, which is still running, so the \
             command may still be alive under it"
        }
        LiveStateKind::BackgroundCommand => {
            "it ran under the process of the source agent and is not running in this session"
        }
        LiveStateKind::OneShotWait => {
            "it waited on a task of the process of the source agent, which this session does \
             not have"
        }
        LiveStateKind::RecurringCron => "the target agent cannot re-create recurring schedules",
    }
}

/// The text form of a live-state report: a summary for the `Live state:`
/// line and one indented line per item.
pub fn format_live_state(live_state: Option<&[LiveStateItem]>) -> (String, Vec<String>) {
    match live_state {
        None => (
            "not checked (no live-state extractor for this source agent)".to_string(),
            Vec::new(),
        ),
        Some([]) => (
            "none (checked: no live scheduled or background work)".to_string(),
            Vec::new(),
        ),
        Some(items) => {
            let sources: std::collections::BTreeSet<String> =
                items.iter().map(|item| item.status_from.to_string()).collect();
            let summary = format!(
                "{} item(s) (statuses from the {})",
                items.len(),
                sources.into_iter().collect::<Vec<_>>().join(" and ")
            );
            let lines = items
                .iter()
                .map(|item| {
                    let disposition = item
                        .disposition
                        .map(|d| d.to_string())
                        .unwrap_or_else(|| "live".to_string());
                    format!("{disposition:<8} {}", item.describe())
                })
                .collect();
            (summary, lines)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: LiveStateKind) -> LiveStateItem {
        LiveStateItem {
            kind,
            schedule: None,
            prompt: None,
            source_task_id: Some(format!("task-{kind:?}")),
            disposition: None,
            command: None,
            timer_condition: None,
            source_step_index: 1,
            status_from: LiveStatusSource::Database,
        }
    }

    fn cron() -> LiveStateItem {
        LiveStateItem {
            schedule: Some("*/10 * * * *".into()),
            prompt: Some("Say \"hi\"\nthen report".into()),
            ..item(LiveStateKind::RecurringCron)
        }
    }

    fn command() -> LiveStateItem {
        LiveStateItem {
            command: Some("cargo build --release".into()),
            ..item(LiveStateKind::BackgroundCommand)
        }
    }

    fn wait() -> LiveStateItem {
        LiveStateItem {
            schedule: Some("600s".into()),
            prompt: Some("Check the build".into()),
            timer_condition: Some("task-bg".into()),
            ..item(LiveStateKind::OneShotWait)
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_rearms_only_recurring_crons() {
        let claude = AgentType::ClaudeCode;
        let items = with_dispositions(vec![cron(), wait(), command()], &claude);
        let dispositions: Vec<_> = items.iter().map(|item| item.disposition).collect();
        assert_eq!(
            dispositions,
            vec![
                Some(LiveStateDisposition::Rearm),
                Some(LiveStateDisposition::Dropped),
                Some(LiveStateDisposition::Dropped)
            ]
        );
        let codex = with_dispositions(vec![cron()], &AgentType::Codex);
        assert_eq!(codex[0].disposition, Some(LiveStateDisposition::Dropped));
        let json = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(json["kind"], "recurring_cron");
        assert_eq!(json["disposition"], "rearm");
        assert_eq!(json["status_from"], "database");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rearm_prompt_lists_crons_and_drops() {
        let items = with_dispositions(vec![cron(), wait(), command()], &AgentType::ClaudeCode);
        let prompt = claude_rearm_prompt("AntiGravity (agy)", &items, true).unwrap();
        for needle in [
            "migrated from AntiGravity (agy)",
            "CronCreate",
            "\"*/10 * * * *\"",
            // The prompt is JSON-quoted, so quotes and newlines are explicit.
            r#""Say \"hi\"\nthen report""#,
            "expire after 7 days",
            "Dropped",
            "one-shot wait after 600s",
            "`cargo build --release`",
            "may still be alive",
        ] {
            assert!(prompt.contains(needle), "{needle} missing in:\n{prompt}");
        }
        // The fixed text has no single quote, so the shell-quoted resume
        // command stays one readable '...' word.
        assert!(!prompt.contains('\''), "{prompt}");
        let not_live = claude_rearm_prompt("agy", &items, false).unwrap();
        assert!(!not_live.contains("may still be alive"));
        assert!(not_live.contains("not running in this session"));

        let only_dropped = with_dispositions(vec![command()], &AgentType::ClaudeCode);
        let prompt = claude_rearm_prompt("agy", &only_dropped, false).unwrap();
        assert!(
            !prompt.contains("CronCreate"),
            "nothing to re-create:\n{prompt}"
        );
        assert!(prompt.contains("Dropped"));

        assert_eq!(claude_rearm_prompt("agy", &[], true), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn text_report_says_not_checked_none_or_lists_items() {
        assert!(format_live_state(None).0.starts_with("not checked"));
        assert!(format_live_state(Some(&[])).0.starts_with("none"));
        let items = with_dispositions(vec![cron(), command()], &AgentType::ClaudeCode);
        let (summary, lines) = format_live_state(Some(&items));
        assert!(summary.starts_with("2 item(s)"), "{summary}");
        assert!(summary.contains("database"));
        assert!(lines[0].starts_with("rearm") && lines[0].contains("*/10 * * * *"));
        assert!(lines[1].starts_with("dropped") && lines[1].contains("cargo build"));
    }
}
