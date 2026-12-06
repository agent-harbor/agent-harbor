// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **screen-facts facet** of the capability model
//! (`specs/Agent-Capability-Model.md` ACM-AREQ2, § Status-Row Facts on the
//! Agent's Screen).
//!
//! For each `(agent, version-scope)` the model records which of Agent
//! Harbor's status-row facts the agent's own TUI already shows: its model,
//! the session's cost, the spending rate, the context occupancy, the
//! account's limits or runway. The terminal session viewer hides a built-in
//! widget whose fact the session's agent shows
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ16) by asking
//! [`screen_facts`]; it has no case of its own for any agent.
//!
//! The facet is a property of the agent's footer, not of a mode, so it is
//! keyed on the agent and its version only. Versions resolve by the question
//! registry's rules ([`super::capabilities::resolve_version_scoped`]): an
//! `Exact` entry wins, else the newest `From` change point at or below the
//! version, else an `Any` fallback. A version no entry covers answers **no
//! record**, which is not the same as "shows nothing": the viewer hides
//! nothing for either, and the upkeep check reports a release with no record.
//!
//! [`recognize_screen_facts`] reads a captured screen as text, and
//! [`screen_facts_diff`] compares what it recognizes with the record; the
//! upkeep workflow (ACM-AREQ1, step (b)) runs it on each new release's
//! capture, and its lines join [`super::upkeep::UpkeepTestReport::facet_diff`].

use ah_domain_types::AgentSoftware;

use super::capabilities::{VersionScope, resolve_version_scoped};

/// One of Agent Harbor's status-row facts an agent may show on its own
/// screen, named as the status-row widget it hides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScreenFact {
    /// The model's name, as served to the agent: hides `{model}`.
    Model,
    /// The session's cost in money: hides `{cost}`.
    Cost,
    /// The spending rate in money per unit of time: hides `{cost-rate}`.
    CostRate,
    /// The context window's occupancy (or what is left of it), as a share:
    /// hides `{context}`.
    Context,
    /// The account's limit use, its reset, or the time left before a limit:
    /// hides `{runway}`.
    Runway,
}

impl ScreenFact {
    /// Every fact, in the order of the spec's table.
    pub const ALL: &'static [ScreenFact] = &[
        ScreenFact::Model,
        ScreenFact::Cost,
        ScreenFact::CostRate,
        ScreenFact::Context,
        ScreenFact::Runway,
    ];

    /// The name of the fact, which is the name of the status-row widget it
    /// hides (`specs/Session-Viewer-Status-Bar.md` § Configuration).
    pub fn widget_name(self) -> &'static str {
        match self {
            ScreenFact::Model => "model",
            ScreenFact::Cost => "cost",
            ScreenFact::CostRate => "cost-rate",
            ScreenFact::Context => "context",
            ScreenFact::Runway => "runway",
        }
    }
}

/// One record: the facts an agent's screen shows within a version scope, and
/// the captured screen the record rests on.
#[derive(Debug, Clone)]
pub struct ScreenFactsEntry {
    /// The agent the record describes.
    pub agent: AgentSoftware,
    /// The versions it covers.
    pub versions: VersionScope,
    /// The facts its screen shows; empty when it shows none.
    pub facts: &'static [ScreenFact],
    /// The capture the record rests on (ACM: "each citing the captured screen
    /// it rests on").
    pub evidence: &'static str,
}

/// The authored records (`specs/Agent-Capability-Model.md` § Status-Row Facts
/// on the Agent's Screen). An agent with no entry has no record.
pub const SCREEN_FACTS: &[ScreenFactsEntry] = &[
    // The operator's decision of 2026-12-02: agy shows its model. From 1.3.5,
    // whose footer ends in the model's name, right-aligned.
    ScreenFactsEntry {
        agent: AgentSoftware::AntiGravity,
        versions: VersionScope::From("1.3.5"),
        facts: &[ScreenFact::Model],
        evidence: "crates/ah-agent-activity/tests/fixtures/idle-prompts/agy-idle.screen: \
                   `? for shortcuts … gpt-6-astra`",
    },
    // Claude Code's footer is its permission-mode line; none of the facts.
    ScreenFactsEntry {
        agent: AgentSoftware::Claude,
        versions: VersionScope::Any,
        facts: &[],
        evidence: "crates/ah-agent-activity/tests/fixtures/idle-prompts/claude-after-turn.screen: \
                   `⏵⏵ auto mode on (shift+tab to cycle)`",
    },
];

/// The facts `agent`'s screen shows at `version`, or `None` when no record
/// covers that version (or the agent has no record at all).
pub fn screen_facts(agent: AgentSoftware, version: Option<&str>) -> Option<&'static [ScreenFact]> {
    let entries = SCREEN_FACTS.iter().filter(move |entry| entry.agent == agent);
    resolve_version_scoped(entries, version, |entry| &entry.versions).map(|entry| entry.facts)
}

/// The facts the footer of a captured `screen` (its text, row by row) shows,
/// given the model the session's provider served (`served_model`, empty when
/// unknown). Only the footer counts ([`screen_footer`]): what the agent keeps
/// on screen, not what its start-up banner or the conversation printed once
/// and scrolls away (Claude Code's banner names its model; its footer does
/// not).
///
/// - [`ScreenFact::Model`]: the served model's name appears on the screen;
/// - [`ScreenFact::CostRate`]: a money figure followed by `/h`, `/hr` or
///   `/min` (`$4.20/h`);
/// - [`ScreenFact::Cost`]: a money figure that is not a rate (`$3.12`);
/// - [`ScreenFact::Context`]: a percentage on a row that names `context`
///   (`45% context left`);
/// - [`ScreenFact::Runway`]: a row that names a limit's reset or use
///   (`resets in 1h40m`, `usage limit`).
///
/// The recognizers read text only, so they suit the upkeep check of a
/// release's capture; the viewer never runs them.
pub fn recognize_screen_facts(screen: &str, served_model: &str) -> Vec<ScreenFact> {
    let footer = screen_footer(screen);
    let screen = footer.as_str();
    let mut found = Vec::new();
    let served_model = served_model.trim();
    if !served_model.is_empty() && screen.contains(served_model) {
        found.push(ScreenFact::Model);
    }
    let (mut cost, mut rate) = (false, false);
    for line in screen.lines() {
        for (start, _) in line.match_indices('$') {
            let Some(end) = money_figure_end(line, start + 1) else {
                continue;
            };
            let after = &line[end..];
            if ["/h", "/hr", "/min"].iter().any(|unit| after.starts_with(unit)) {
                rate = true;
            } else {
                cost = true;
            }
        }
    }
    if cost {
        found.push(ScreenFact::Cost);
    }
    if rate {
        found.push(ScreenFact::CostRate);
    }
    if screen
        .lines()
        .any(|line| line.to_ascii_lowercase().contains("context") && has_percentage(line))
    {
        found.push(ScreenFact::Context);
    }
    if screen.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("resets in") || lower.contains("usage limit") || lower.contains("rate limit")
    }) {
        found.push(ScreenFact::Runway);
    }
    found
}

/// How many of the bottom non-blank rows make a footer when the screen has
/// no rule row to mark one.
const FOOTER_ROWS_WITHOUT_A_RULE: usize = 3;

/// The footer of a captured `screen`: the non-blank rows below its last rule
/// row (the bottom rule of the agent's prompt box, as Claude Code and agy
/// draw it), or its last [`FOOTER_ROWS_WITHOUT_A_RULE`] non-blank rows when it
/// has no rule row. A rule row is a non-blank row whose glyphs are all rule
/// characters: the Box Drawing and Block Elements blocks and ASCII `-`, `_`,
/// `=` (the rule rows of `specs/Session-Viewer-Status-Bar.md` § Gutters).
pub fn screen_footer(screen: &str) -> String {
    let rows: Vec<&str> = screen.lines().filter(|row| !row.trim().is_empty()).collect();
    let is_rule = |row: &str| {
        row.chars().filter(|ch| !ch.is_whitespace()).all(|ch| {
            ('\u{2500}'..='\u{257F}').contains(&ch)
                || ('\u{2580}'..='\u{259F}').contains(&ch)
                || matches!(ch, '-' | '_' | '=')
        })
    };
    let start = match rows.iter().rposition(|row| is_rule(row)) {
        Some(rule) => rule + 1,
        None => rows.len().saturating_sub(FOOTER_ROWS_WITHOUT_A_RULE),
    };
    rows[start..].join("\n")
}

/// The end of a money figure's digits starting at byte `start` of `line`
/// (`12`, `3.12`, `0.0792`), or `None` when no digit starts there.
fn money_figure_end(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == start {
        return None;
    }
    if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    Some(end)
}

/// Whether `line` holds a percentage: one to three digits right before `%`.
fn has_percentage(line: &str) -> bool {
    line.match_indices('%').any(|(at, _)| {
        let before = &line.as_bytes()[..at];
        let digits = before.iter().rev().take_while(|byte| byte.is_ascii_digit()).count();
        (1..=3).contains(&digits)
    })
}

/// The facet-diff lines (ACM-AREQ1 step (b)) for one captured `screen` of
/// `agent` at `version`: a fact recognized but not recorded, a fact recorded
/// but not recognized, or no record at all. Empty when the record and the
/// screen agree.
pub fn screen_facts_diff(
    agent: AgentSoftware,
    version: Option<&str>,
    screen: &str,
    served_model: &str,
) -> Vec<String> {
    let release = format!(
        "{} {}",
        agent.cli_arg(),
        version.unwrap_or("(unknown version)")
    );
    let Some(recorded) = screen_facts(agent, version) else {
        return vec![format!(
            "{release}: no screen-facts record covers this version"
        )];
    };
    let recognized = recognize_screen_facts(screen, served_model);
    let mut lines = Vec::new();
    for fact in ScreenFact::ALL {
        match (recognized.contains(fact), recorded.contains(fact)) {
            (true, false) => lines.push(format!(
                "{release}: screen shows {}, recorded: not shown",
                fact.widget_name()
            )),
            (false, true) => lines.push(format!(
                "{release}: screen does not show {}, recorded: shown",
                fact.widget_name()
            )),
            _ => {}
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recognizers_read_each_fact() {
        let screen = "  Opus 4.7 · $3.12 · $4.20/h\n  45% context left\n  resets in 1h40m\n";
        assert_eq!(
            recognize_screen_facts(screen, "Opus 4.7"),
            [
                ScreenFact::Model,
                ScreenFact::Cost,
                ScreenFact::CostRate,
                ScreenFact::Context,
                ScreenFact::Runway,
            ]
        );
        // A percentage not about the context, a dollar sign without a figure,
        // and an unknown served model recognize nothing.
        assert!(recognize_screen_facts("progress 45%\nprice: $ tbd\n", "").is_empty());
        // A rate alone is not a cost.
        assert_eq!(
            recognize_screen_facts("spend $0.80/min", ""),
            [ScreenFact::CostRate]
        );
    }

    /// The footer is what is below the last rule, else the last rows; the
    /// banner above does not count.
    #[test]
    fn only_the_footer_counts() {
        let screen = "  Claude Code v2\n  Opus 5.5 · API Usage Billing\n\
                      ────────\n❯ \n────────\n  ⏵⏵ auto mode on\n";
        assert_eq!(screen_footer(screen), "  ⏵⏵ auto mode on");
        assert!(recognize_screen_facts(screen, "Opus 5.5").is_empty());
        let no_rule = "banner gpt-x\na\nb\nc\n";
        assert_eq!(screen_footer(no_rule), "a\nb\nc");
    }

    #[test]
    fn widget_names_are_the_status_row_widgets() {
        let names: Vec<&str> = ScreenFact::ALL.iter().map(|fact| fact.widget_name()).collect();
        assert_eq!(names, ["model", "cost", "cost-rate", "context", "runway"]);
    }
}
