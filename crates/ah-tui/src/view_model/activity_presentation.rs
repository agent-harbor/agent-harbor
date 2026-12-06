// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Agent Activity view's presentation rules (specs/Activity-Feed-
//! Presentation.md), from the table the WebUI reads too:
//! `assets/activity-presentation.json` (its `$comment` states the algorithm;
//! the WebUI's `presentActivity` is webui/shared/src/lib/activity-presentation.ts).
//!
//! The TUI's rows are already one per fact (a call and its result are one
//! `ToolUse`; an edit is one `AgentEdit`), and the view model keeps no
//! technical events, so what applies here is the classification (the tool and
//! shell-command tables), the coalescing of runs (AFP-AREQ3) and the levels
//! (AFP-AREQ4): 0 folds each turn's work into one summary row, 1 coalesces
//! runs of tool rows into a group row, 2 and 3 show every row. A group or a
//! summary expands in place into its members (AFP-AREQ1).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::view_model::task_execution::AgentActivityRow;
use ah_domain_types::task::ToolStatus;

const TABLE: &str = include_str!("../../../../assets/activity-presentation.json");

/// A row's category (step 1 of the table's algorithm).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    User,
    Message,
    Question,
    Read,
    Search,
    Edit,
    Command,
    Tool,
    Subagent,
    Other,
}

impl Category {
    fn key(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Message => "message",
            Self::Question => "question",
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Command => "command",
            Self::Tool => "tool",
            Self::Subagent => "subagent",
            Self::Other => "other",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "read" => Self::Read,
            "search" => Self::Search,
            "edit" => Self::Edit,
            "command" => Self::Command,
            "subagent" => Self::Subagent,
            "message" => Self::Message,
            "user" => Self::User,
            "question" => Self::Question,
            _ => Self::Tool,
        }
    }

    fn is_tool(self) -> bool {
        matches!(
            self,
            Self::Read | Self::Search | Self::Edit | Self::Command | Self::Tool
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LevelText {
    level: u8,
    name: String,
    /// A command's output lines at rest; `null`: all (AFP-AREQ4).
    #[serde(default, rename = "outputLines")]
    output_lines: Option<usize>,
    /// A message's lines at rest; `null`: all.
    #[serde(default, rename = "thoughtLines")]
    thought_lines: Option<usize>,
}

#[derive(Deserialize)]
struct CommandText {
    category: String,
    #[serde(rename = "match")]
    pattern: String,
}

#[derive(Deserialize)]
struct SummaryText {
    title: String,
    /// In the table's order (the order the summary names them).
    #[serde(deserialize_with = "ordered_map")]
    parts: Vec<(String, String)>,
}

/// A JSON object's entries in document order.
fn ordered_map<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, String)>, D::Error> {
    struct Entries;
    impl<'de> serde::de::Visitor<'de> for Entries {
        type Value = Vec<(String, String)>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an object of strings")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while let Some(entry) = map.next_entry::<String, String>()? {
                entries.push(entry);
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_map(Entries)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunsText {
    titles: HashMap<String, String>,
    summary: SummaryText,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TableText {
    default_verbosity: u8,
    levels: Vec<LevelText>,
    tools: HashMap<String, Vec<String>>,
    commands: Vec<CommandText>,
    /// The verb a shell call is titled by, by its category.
    #[serde(default)]
    verbs: HashMap<String, String>,
    runs: RunsText,
}

struct Table {
    default_verbosity: u8,
    level_names: Vec<String>,
    /// Each level's rest clamps: (output lines, message lines).
    level_clamps: Vec<(Option<usize>, Option<usize>)>,
    tools: HashMap<String, String>,
    commands: Vec<(Category, Regex)>,
    verbs: HashMap<String, String>,
    titles: HashMap<String, String>,
    summary_title: String,
    /// In the table's order.
    summary_parts: Vec<(String, String)>,
}

static TABLE_DATA: LazyLock<Table> = LazyLock::new(|| {
    let text: TableText =
        serde_json::from_str(TABLE).expect("assets/activity-presentation.json is a valid table");
    let mut tools = HashMap::new();
    for (category, names) in text.tools {
        for name in names {
            tools.insert(name, category.clone());
        }
    }
    let mut levels = text.levels;
    levels.sort_by_key(|level| level.level);
    Table {
        default_verbosity: text.default_verbosity,
        level_clamps: levels
            .iter()
            .map(|level| (level.output_lines, level.thought_lines))
            .collect(),
        level_names: levels.into_iter().map(|level| level.name).collect(),
        tools,
        commands: text
            .commands
            .into_iter()
            .map(|rule| {
                (
                    Category::from_key(&rule.category),
                    Regex::new(&rule.pattern).expect("a valid command pattern"),
                )
            })
            .collect(),
        verbs: text.verbs,
        titles: text.runs.titles,
        summary_title: text.runs.summary.title,
        summary_parts: text.runs.summary.parts,
    }
});

/// The default verbosity (AFP-AREQ4).
pub fn default_verbosity() -> u8 {
    TABLE_DATA.default_verbosity
}

/// The number of levels (4: Summary, Default, Detailed, Everything).
pub fn level_count() -> u8 {
    TABLE_DATA.level_names.len() as u8
}

/// A level's name.
pub fn level_name(level: u8) -> &'static str {
    TABLE_DATA.level_names.get(level as usize).map(String::as_str).unwrap_or("")
}

/// How many lines of a command's output a card shows at rest at `level`
/// (AFP-AREQ4); `None`: all of them.
pub fn output_lines_at_rest(level: u8) -> Option<usize> {
    TABLE_DATA.level_clamps.get(level as usize).and_then(|(output, _)| *output)
}

/// How many lines of a message (a thought, a prompt, a plan) a card shows
/// at rest at `level`; `None`: all of them.
pub fn message_lines_at_rest(level: u8) -> Option<usize> {
    TABLE_DATA.level_clamps.get(level as usize).and_then(|(_, message)| *message)
}

/// A row's category.
pub fn category(row: &AgentActivityRow) -> Category {
    match row {
        AgentActivityRow::UserInput { .. } => Category::User,
        AgentActivityRow::AgentQuestion(_) => Category::Question,
        AgentActivityRow::AgentThought { .. } | AgentActivityRow::Plan { .. } => Category::Message,
        AgentActivityRow::AgentRead { .. } => Category::Read,
        AgentActivityRow::AgentEdit { .. } | AgentActivityRow::AgentDeleted { .. } => {
            Category::Edit
        }
        AgentActivityRow::ToolUse {
            tool_name, command, ..
        } => match TABLE_DATA.tools.get(&tool_name.to_lowercase()).map(String::as_str) {
            Some("shell") | None if command.is_some() => {
                let command = command.as_deref().unwrap_or("");
                TABLE_DATA
                    .commands
                    .iter()
                    .find(|(_, re)| re.is_match(command))
                    .map(|(category, _)| *category)
                    .unwrap_or(Category::Command)
            }
            Some(key) => Category::from_key(key),
            None => Category::Tool,
        },
    }
}

fn failed(row: &AgentActivityRow) -> bool {
    matches!(
        row,
        AgentActivityRow::ToolUse {
            status: ToolStatus::Failed,
            ..
        }
    )
}

fn running(row: &AgentActivityRow) -> bool {
    matches!(
        row,
        AgentActivityRow::ToolUse {
            completed: false,
            ..
        }
    )
}

/// A row of the presented list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresentedRow {
    /// One activity row, by index.
    Row(usize),
    /// A coalesced run (level 1) or a turn's work (level 0): its header.
    Group(GroupRow),
}

/// A group's header: the members are activity row indices, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRow {
    /// The first member's index: the group's key.
    pub first: usize,
    pub members: Vec<usize>,
    /// Level 0's per-turn summary rather than a run.
    pub summary: bool,
    /// `Read 4 files`, `Worked`.
    pub title: String,
    /// `auth.rs, session.rs, +2`, `read 6 files · ran 4 commands`.
    pub detail: String,
    pub failed: usize,
    pub running: bool,
    pub expanded: bool,
}

fn plural(template: &str, n: usize) -> String {
    template
        .replace("{n}", &n.to_string())
        .replace("{s}", if n == 1 { "" } else { "s" })
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').find(|part| !part.is_empty()).unwrap_or(path)
}

fn subjects(names: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for name in names {
        if !name.is_empty() && !unique.contains(&name) {
            unique.push(name);
        }
    }
    let shown = unique.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
    if unique.len() > 2 {
        format!("{shown}, +{}", unique.len() - 2)
    } else {
        shown
    }
}

fn subject_of(row: &AgentActivityRow) -> String {
    match row {
        AgentActivityRow::AgentRead { file_path, .. }
        | AgentActivityRow::AgentEdit { file_path, .. }
        | AgentActivityRow::AgentDeleted { file_path, .. } => base_name(file_path).to_string(),
        AgentActivityRow::ToolUse {
            command, tool_name, ..
        } => command.clone().unwrap_or_else(|| tool_name.clone()),
        _ => String::new(),
    }
}

fn tool_label(row: &AgentActivityRow, category: Category) -> String {
    match row {
        AgentActivityRow::ToolUse { tool_name, .. }
            if TABLE_DATA.tools.get(&tool_name.to_lowercase()).map(String::as_str)
                != Some("shell") =>
        {
            tool_name.clone()
        }
        // A shell call (Codex's `exec_command`) by what it does, with the
        // table's verbs (Claude Code's tool names).
        _ => TABLE_DATA
            .verbs
            .get(category.key())
            .or_else(|| TABLE_DATA.verbs.get("command"))
            .cloned()
            .unwrap_or_else(|| "Bash".into()),
    }
}

fn group_row(
    rows: &[AgentActivityRow],
    members: Vec<usize>,
    expanded: &HashSet<usize>,
) -> GroupRow {
    let tools: Vec<usize> =
        members.iter().copied().filter(|&i| category(&rows[i]).is_tool()).collect();
    let categories: HashSet<Category> = tools.iter().map(|&i| category(&rows[i])).collect();
    let key = if categories.len() == 1 {
        categories.iter().next().map(|c| c.key()).unwrap_or("mixed")
    } else {
        "mixed"
    };
    let template = TABLE_DATA
        .titles
        .get(key)
        .or_else(|| TABLE_DATA.titles.get("mixed"))
        .cloned()
        .unwrap_or_default();
    let detail = if key == "mixed" {
        let mut parts: Vec<(String, usize)> = Vec::new();
        for &i in &tools {
            let name = tool_label(&rows[i], category(&rows[i]));
            match parts.last_mut() {
                Some((last, n)) if *last == name => *n += 1,
                _ => parts.push((name, 1)),
            }
        }
        parts
            .into_iter()
            .map(|(name, n)| {
                if n > 1 {
                    format!("{name} \u{d7}{n}")
                } else {
                    name
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else if key == "command" {
        let first = subject_of(&rows[tools[0]]);
        if tools.len() > 1 {
            format!("{first}, +{}", tools.len() - 1)
        } else {
            first
        }
    } else {
        subjects(tools.iter().map(|&i| subject_of(&rows[i])).collect())
    };
    let first = members[0];
    GroupRow {
        first,
        failed: tools.iter().filter(|&&i| failed(&rows[i])).count(),
        running: tools.last().is_some_and(|&i| running(&rows[i])),
        expanded: expanded.contains(&first),
        members,
        summary: false,
        title: plural(&template, tools.len()),
        detail,
    }
}

fn summary_row(
    rows: &[AgentActivityRow],
    members: Vec<usize>,
    expanded: &HashSet<usize>,
) -> GroupRow {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    for &i in &members {
        *counts.entry(category(&rows[i]).key()).or_default() += 1;
    }
    let mut parts: Vec<String> = TABLE_DATA
        .summary_parts
        .iter()
        .filter_map(|(key, template)| {
            counts.get(key.as_str()).filter(|n| **n > 0).map(|n| plural(template, *n))
        })
        .collect();
    let failed = members.iter().filter(|&&i| failed(&rows[i])).count();
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    let first = members[0];
    GroupRow {
        first,
        failed,
        running: members.last().is_some_and(|&i| running(&rows[i])),
        expanded: expanded.contains(&first),
        // The TUI's rows carry no times to sum: "Worked" without a duration.
        title: TABLE_DATA.summary_title.replace(" {duration}", "").replace("{duration}", ""),
        detail: parts.join(" \u{b7} "),
        members,
        summary: true,
    }
}

fn push_group(out: &mut Vec<PresentedRow>, group: GroupRow) {
    let expanded = group.expanded;
    let members = group.members.clone();
    out.push(PresentedRow::Group(group));
    if expanded {
        out.extend(members.into_iter().map(PresentedRow::Row));
    }
}

/// Level 1: runs of tool rows coalesced; a failed call breaks a run and is a
/// row of its own; a message between two calls of a run is folded into it only
/// when the table says it does not break runs (it does: AFP-AREQ3).
fn coalesce(
    rows: &[AgentActivityRow],
    indices: &[usize],
    expanded: &HashSet<usize>,
) -> Vec<PresentedRow> {
    let mut out = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let close = |out: &mut Vec<PresentedRow>, run: &mut Vec<usize>| {
        if run.len() >= 2 {
            push_group(out, group_row(rows, std::mem::take(run), expanded));
        } else {
            out.extend(run.drain(..).map(PresentedRow::Row));
        }
    };
    for &i in indices {
        let row = &rows[i];
        if category(row).is_tool() && !failed(row) {
            run.push(i);
        } else {
            close(&mut out, &mut run);
            out.push(PresentedRow::Row(i));
        }
    }
    close(&mut out, &mut run);
    out
}

/// The presented rows of `rows` at `verbosity`, with the groups `expanded`
/// (keyed by their first member) shown with their members after them.
pub fn present(
    rows: &[AgentActivityRow],
    verbosity: u8,
    expanded: &HashSet<usize>,
) -> Vec<PresentedRow> {
    let all: Vec<usize> = (0..rows.len()).collect();
    match verbosity {
        0 => {
            // Each turn (from the user's message or a question to the next):
            // its work in one summary row, its last message after it.
            let mut out = Vec::new();
            let mut work: Vec<usize> = Vec::new();
            let close = |out: &mut Vec<PresentedRow>, work: &mut Vec<usize>| {
                let last_message =
                    work.iter().rposition(|&i| category(&rows[i]) == Category::Message);
                let tail: Vec<usize> = match last_message {
                    Some(at) => work.split_off(at),
                    None => Vec::new(),
                };
                if !work.is_empty() {
                    push_group(out, summary_row(rows, std::mem::take(work), expanded));
                }
                out.extend(tail.into_iter().map(PresentedRow::Row));
            };
            for i in all {
                if matches!(category(&rows[i]), Category::User | Category::Question) {
                    close(&mut out, &mut work);
                    out.push(PresentedRow::Row(i));
                } else {
                    work.push(i);
                }
            }
            close(&mut out, &mut work);
            out
        }
        1 => coalesce(rows, &all, expanded),
        _ => all.into_iter().map(PresentedRow::Row).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, command: Option<&str>, status: ToolStatus) -> AgentActivityRow {
        AgentActivityRow::ToolUse {
            tool_name: name.into(),
            command: command.map(Into::into),
            tool_execution_id: format!("{name}-{command:?}"),
            last_line: Some("ok".into()),
            completed: true,
            status,
            pipeline: None,
            start_time: std::time::Instant::now(),
            end_time: None,
        }
    }

    fn read(path: &str) -> AgentActivityRow {
        AgentActivityRow::AgentRead {
            file_path: path.into(),
            range: None,
        }
    }

    fn thought(text: &str) -> AgentActivityRow {
        AgentActivityRow::AgentThought {
            thought: text.into(),
        }
    }

    #[test]
    fn afp_areq3b_a_codex_shell_call_is_named_by_the_tables_verbs() {
        let rows = vec![
            tool(
                "exec_command",
                Some("cat \"Cargo.toml\""),
                ToolStatus::Completed,
            ),
            tool("exec_command", Some("cargo test"), ToolStatus::Completed),
            tool("exec_command", Some("cargo build"), ToolStatus::Completed),
        ];
        let presented = present(&rows, 1, &HashSet::new());
        let PresentedRow::Group(group) = &presented[0] else {
            panic!("{presented:?}")
        };
        assert_eq!(group.detail, "Read, Bash \u{d7}2");
        assert!(!group.detail.contains("exec_command"));
    }

    #[test]
    fn afp_areq3_a_run_of_reads_is_one_row_and_a_failure_breaks_a_run() {
        let rows = vec![
            read("/w/src/auth.rs"),
            read("/w/src/session.rs"),
            read("/w/x.rs"),
            tool("Bash", Some("make a"), ToolStatus::Completed),
            tool("Bash", Some("make b"), ToolStatus::Completed),
            tool("Bash", Some("make c"), ToolStatus::Failed),
            tool(
                "exec_command",
                Some("cat \"Cargo.toml\""),
                ToolStatus::Completed,
            ),
        ];
        let presented = present(&rows, 1, &HashSet::new());
        let PresentedRow::Group(group) = &presented[0] else {
            panic!("{presented:?}")
        };
        assert_eq!(group.title, "Used 5 tools");
        assert_eq!(group.detail, "Read \u{d7}3, Bash \u{d7}2");
        assert_eq!(presented[1], PresentedRow::Row(5));
        assert_eq!(presented[2], PresentedRow::Row(6));
        assert_eq!(category(&rows[6]), Category::Read);

        let reads = present(&rows[..3], 1, &HashSet::new());
        let PresentedRow::Group(group) = &reads[0] else {
            panic!()
        };
        assert_eq!(
            (group.title.as_str(), group.detail.as_str()),
            ("Read 3 files", "auth.rs, session.rs, +1")
        );
        // Expanded, the group is followed by its members.
        let open = present(&rows[..3], 1, &HashSet::from([0]));
        assert_eq!(open.len(), 4);
        // Level 2 shows every row.
        assert_eq!(present(&rows, 2, &HashSet::new()).len(), rows.len());
    }

    #[test]
    fn afp_areq4_level_zero_is_one_summary_per_turn() {
        let rows = vec![
            AgentActivityRow::UserInput {
                author: "you".into(),
                content: "go".into(),
                input_type: crate::view_model::task_execution::InputType::Text,
                confirmed: true,
                timestamp: std::time::Instant::now(),
            },
            thought("reading"),
            read("a.rs"),
            tool("Bash", Some("cargo test"), ToolStatus::Failed),
            thought("done"),
        ];
        let presented = present(&rows, 0, &HashSet::new());
        assert_eq!(presented.len(), 3);
        let PresentedRow::Group(summary) = &presented[1] else {
            panic!()
        };
        assert!(summary.summary);
        assert_eq!(
            summary.detail,
            "read 1 file \u{b7} ran 1 command \u{b7} 1 message \u{b7} 1 failed"
        );
        assert_eq!(presented[2], PresentedRow::Row(4));
    }
}
