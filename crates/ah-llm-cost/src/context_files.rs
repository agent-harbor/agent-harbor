// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which files are still in a request's context, and which line ranges of
//! them (`specs/LLM-Request-Capture.md` LRC-AREQ4, "File attribution").
//!
//! A per-agent extractor reads only what the request still contains, so
//! content the agent dropped by compaction, context editing or truncation is
//! not listed, and a tool result replaced by a placeholder attributes nothing.
//! It pairs each tool call with its result by id
//! ([`crate::context_request`]) and attributes the call's tokens (the call's
//! input where it carries content, plus its result) to the file or files the
//! call concerns. Ranges are one-based, inclusive, and merged where they touch
//! or overlap; a file read twice counts twice (`calls`, and both texts in its
//! `fragments`), since both reads occupy the context.
//!
//! The recognised forms, each pinned by captured fixtures of the agent's
//! current version (`tests/fixtures/context-requests/`):
//!
//! | Agent | Forms |
//! | --- | --- |
//! | Claude Code | `Read`, `Edit`, `MultiEdit`, `NotebookEdit`, `Write`, `Grep`, `Glob`; `@`-mentions; memory files |
//! | Codex | `exec_command` running `cat`, `sed -n`, `head`, `tail`, `nl`, `rg -n`, `grep -n`, `apply_patch`; `AGENTS.md` instructions |
//! | OpenCode | `read`, `edit`, `write`, `patch`, `grep`, `glob` |
//!
//! Anything else is a tool result no extractor attributes
//! ([`Extraction::tool_results`] with `attributed: false`), which the breakdown
//! reports as `otherToolResults`.
//!
//! This module is wire-free (no HTTP, no REST types) so the proxy that holds
//! the request and the tests share it, and it never touches the file system:
//! the extractor reads what the request says, not what the files hold.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::context_request::{Attachment, Item, ItemKind, RequestSections, Role};
use crate::shell_words::{self, Command, Split};

/// The longest path the answer carries, in bytes (a longer one is cut at a
/// character boundary).
pub const MAX_PATH_BYTES: usize = 1024;

/// The placeholder Claude Code leaves where context editing cleared a tool
/// result (`[Old tool result content cleared]`, read off its 2.1.312 bundle).
pub const CLAUDE_CLEARED_RESULT: &str = "[Old tool result content cleared]";

/// The agent whose request shapes an extractor knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    /// Claude Code (`User-Agent: claude-cli/...`).
    ClaudeCode,
    /// OpenAI Codex (`User-Agent: codex_exec/...`, `codex_cli_rs/...`).
    Codex,
    /// OpenCode (`User-Agent: opencode/...`).
    OpenCode,
    /// Any other agent: no extractor, its tool results are `otherToolResults`.
    Other,
}

impl Agent {
    /// The agent that sent a request with this `User-Agent` header.
    pub fn from_user_agent(user_agent: &str) -> Self {
        let lower = user_agent.trim().to_ascii_lowercase();
        if lower.starts_with("claude-cli/") || lower.starts_with("claude-code/") {
            Self::ClaudeCode
        } else if lower.starts_with("codex") {
            Self::Codex
        } else if lower.starts_with("opencode/") {
            Self::OpenCode
        } else {
            Self::Other
        }
    }
}

/// How a call put a file in the context. The declaration order is the order the
/// REST contract lists a file's `access` in (`read`, `edit`, `write`, `search`,
/// `list`, `patch`, `mention`, `memory`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Access {
    /// Its content was read.
    Read,
    /// It was edited (the edit's strings and result are in the context).
    Edit,
    /// It was written (the whole new content is in the context).
    Write,
    /// A search printed lines of it.
    Search,
    /// A listing named it.
    List,
    /// A patch named it.
    Patch,
    /// The user `@`-mentioned it and the harness injected it.
    Mention,
    /// A memory file (`CLAUDE.md`, `AGENTS.md`, what they import).
    Memory,
}

impl Access {
    /// The REST contract's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Search => "search",
            Self::List => "list",
            Self::Patch => "patch",
            Self::Mention => "mention",
            Self::Memory => "memory",
        }
    }
}

/// A one-based, inclusive range of lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineRange {
    /// The first line.
    pub start: u32,
    /// The last line (at least `start`).
    pub end: u32,
}

impl LineRange {
    /// A range, or `None` when `end < start` or `start` is 0.
    pub fn new(start: u32, end: u32) -> Option<Self> {
        (start >= 1 && end >= start).then_some(Self { start, end })
    }
}

/// Sort `ranges` and merge those that touch (`1-5` and `6-9` are `1-9`) or
/// overlap.
pub fn merge_ranges(mut ranges: Vec<LineRange>) -> Vec<LineRange> {
    ranges.sort();
    let mut merged: Vec<LineRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end.saturating_add(1) => {
                last.end = last.end.max(range.end);
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// One file in the context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContext {
    /// The path as the agent gave it (cut at [`MAX_PATH_BYTES`]).
    pub path: String,
    /// How the calls put it in the context.
    pub access: BTreeSet<Access>,
    /// The line ranges present, merged and sorted; `None` when no call gave
    /// any (the lines are unknown, or it is a whole file with no range to
    /// give: a memory file, a patch, a `Glob` listing, a `tail`).
    pub ranges: Option<Vec<LineRange>>,
    /// How many calls (or injections) put the file in the context.
    pub calls: u32,
    /// The texts that occupy the context on the file's behalf, one per
    /// contribution: a tool result, a call's content, a memory entry. The
    /// breakdown counts their tokens.
    pub fragments: Vec<String>,
}

/// One tool result of the request, whether or not an extractor attributed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultInfo {
    /// The tool's name (`unknown` when the result's call is not in the
    /// request, as after a compaction).
    pub tool: String,
    /// The conversation turn it belongs to.
    pub turn: u32,
    /// The result's text.
    pub text: String,
    /// Whether an extractor attributed it to a file.
    pub attributed: bool,
}

/// An attachment of the request with its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    /// The turn it belongs to.
    pub turn: u32,
    /// The attachment.
    pub attachment: Attachment,
}

/// What an extractor found in a request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Extraction {
    /// The files, in order of first appearance.
    pub files: Vec<FileContext>,
    /// Every tool result.
    pub tool_results: Vec<ToolResultInfo>,
    /// The attachments.
    pub attachments: Vec<AttachmentInfo>,
    /// The indices (into [`RequestSections::items`]) of the text items that
    /// are memory blocks (the memory part of the prompt).
    pub memory_items: BTreeSet<usize>,
}

/// One contribution to a file, before merging.
#[derive(Debug, Clone, Default)]
struct Contribution {
    path: String,
    access: Option<Access>,
    ranges: Vec<LineRange>,
    fragments: Vec<String>,
}

/// Accumulates contributions into [`FileContext`]s, merging by path.
#[derive(Default)]
struct Files {
    order: Vec<String>,
    by_path: BTreeMap<String, FileContext>,
}

impl Files {
    fn add(&mut self, contribution: Contribution) {
        let Contribution {
            path,
            access,
            ranges,
            fragments,
        } = contribution;
        let path = cut_path(path);
        if path.is_empty() {
            return;
        }
        let entry = self.by_path.entry(path.clone()).or_insert_with(|| {
            self.order.push(path.clone());
            FileContext {
                path,
                access: BTreeSet::new(),
                ranges: None,
                calls: 0,
                fragments: Vec::new(),
            }
        });
        entry.calls += 1;
        entry.access.extend(access);
        if !ranges.is_empty() {
            let mut all = entry.ranges.take().unwrap_or_default();
            all.extend(ranges);
            entry.ranges = Some(merge_ranges(all));
        }
        entry.fragments.extend(fragments);
    }

    fn finish(mut self) -> Vec<FileContext> {
        self.order.iter().filter_map(|path| self.by_path.remove(path)).collect()
    }
}

fn cut_path(mut path: String) -> String {
    if path.len() > MAX_PATH_BYTES {
        let mut end = MAX_PATH_BYTES;
        while !path.is_char_boundary(end) {
            end -= 1;
        }
        path.truncate(end);
    }
    path
}

/// Whether a tool result's text is a placeholder an agent left where it
/// dropped the content (so it attributes nothing): Claude Code's cleared-result
/// marker, or any short bracketed note such as `[output omitted]`.
pub fn is_placeholder(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed == CLAUDE_CLEARED_RESULT
        || (trimmed.len() <= 120 && trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// How an agent numbers the lines of a file it prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Numbering {
    /// `cat -n`: optional padding, the number, a tab (Claude Code `Read`,
    /// `nl -ba`).
    Tab,
    /// `N: text` (OpenCode `read`).
    Colon,
}

/// The line number a numbered line starts with, and how many characters its
/// prefix takes.
fn line_number(line: &str, numbering: Numbering) -> Option<u32> {
    let rest = line.trim_start_matches(' ');
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 9 {
        return None;
    }
    let after = &rest[digits..];
    let ok = match numbering {
        Numbering::Tab => after.starts_with('\t'),
        Numbering::Colon => after.starts_with(": ") || after == ":",
    };
    ok.then(|| rest[..digits].parse().ok()).flatten()
}

/// The range of the first run of consecutively numbered lines in `text`
/// (anything before the run, such as a preamble, and anything after it, such
/// as a trailing reminder, is skipped), and how many lines the run holds.
fn numbered_run(text: &str, numbering: Numbering) -> Option<(LineRange, u32)> {
    let mut start: Option<u32> = None;
    let mut last = 0;
    for line in text.lines() {
        match (line_number(line, numbering), start) {
            (Some(n), None) => {
                start = Some(n);
                last = n;
            }
            (Some(n), Some(_)) if n == last + 1 => last = n,
            // The run ended: a line that is not the next number.
            (_, Some(_)) => break,
            (None, None) => {}
        }
    }
    let first = start?;
    LineRange::new(first, last).map(|range| (range, last - first + 1))
}

/// The number of lines a written file's content has.
fn line_count(content: &str) -> u32 {
    let newlines = content.bytes().filter(|byte| *byte == b'\n').count();
    let trailing = !content.is_empty() && !content.ends_with('\n');
    u32::try_from(newlines + usize::from(trailing)).unwrap_or(u32::MAX)
}

fn string_arg(input: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str))
        .map(str::to_string)
}

fn u32_arg(input: &Value, key: &str) -> Option<u32> {
    input
        .get(key)
        .and_then(|value| value.as_u64().or_else(|| value.as_str().and_then(|s| s.parse().ok())))
        .and_then(|value| u32::try_from(value).ok())
}

/// The range an `offset`/`limit` pair names when a result printed no line
/// numbers (Claude Code's and OpenCode's `read`): `offset` is the first line
/// (one-based, default 1) and `limit` the count; without a `limit` the end is
/// unknown and there is no range.
fn offset_limit_range(input: &Value) -> Option<LineRange> {
    let limit = u32_arg(input, "limit")?;
    let offset = u32_arg(input, "offset").unwrap_or(1).max(1);
    LineRange::new(offset, offset.saturating_add(limit).saturating_sub(1))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Extract the files in the context of `sections`, as `agent`'s requests
/// carry them.
pub fn extract(agent: Agent, sections: &RequestSections) -> Extraction {
    let mut files = Files::default();
    let mut extraction = Extraction::default();

    // Calls by id, for pairing with results.
    let mut calls: BTreeMap<&str, (&str, &Value)> = BTreeMap::new();
    for item in &sections.items {
        if let ItemKind::ToolCall {
            id, name, input, ..
        } = &item.kind
        {
            calls.insert(id.as_str(), (name.as_str(), input));
        }
    }

    // Memory blocks and @-mentions are text items.
    for (index, item) in sections.items.iter().enumerate() {
        let ItemKind::Text {
            role: Role::User,
            text,
        } = &item.kind
        else {
            continue;
        };
        match agent {
            Agent::ClaudeCode => {
                if let Some(entries) = claude_memory_entries(text) {
                    extraction.memory_items.insert(index);
                    for entry in entries {
                        files.add(entry);
                    }
                } else if let Some(mention) = claude_mention(&sections.items, index) {
                    files.add(mention);
                }
            }
            Agent::Codex => {
                if let Some(entry) = codex_memory_entry(text) {
                    extraction.memory_items.insert(index);
                    files.add(entry);
                }
            }
            Agent::OpenCode | Agent::Other => {}
        }
    }

    for item in &sections.items {
        match &item.kind {
            ItemKind::Attachment(attachment) => extraction.attachments.push(AttachmentInfo {
                turn: item.turn,
                attachment: attachment.clone(),
            }),
            ItemKind::ToolResult {
                call_id,
                text,
                is_error,
            } => {
                let call = calls.get(call_id.as_str()).copied();
                let tool = call.map_or("unknown", |(name, _)| name).to_string();
                let attributable = !*is_error && !is_placeholder(text) && call.is_some();
                let contributions = match (attributable, call) {
                    (true, Some((name, input))) => attribute(agent, name, input, text),
                    _ => None,
                };
                let attributed = contributions.is_some();
                for contribution in contributions.into_iter().flatten() {
                    files.add(contribution);
                }
                extraction.tool_results.push(ToolResultInfo {
                    tool,
                    turn: item.turn,
                    text: text.clone(),
                    attributed,
                });
            }
            _ => {}
        }
    }

    extraction.files = files.finish();
    extraction
}

/// The contributions of one tool call and its result, or `None` when no
/// extractor of `agent` recognises the call (or its result is not one that
/// holds the file's content).
fn attribute(agent: Agent, tool: &str, input: &Value, result: &str) -> Option<Vec<Contribution>> {
    match agent {
        Agent::ClaudeCode => claude_tool(tool, input, result),
        Agent::Codex => codex_tool(tool, input, result),
        Agent::OpenCode => opencode_tool(tool, input, result),
        Agent::Other => None,
    }
}

fn one(contribution: Contribution) -> Option<Vec<Contribution>> {
    Some(vec![contribution])
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

fn claude_tool(tool: &str, input: &Value, result: &str) -> Option<Vec<Contribution>> {
    match tool {
        "Read" => {
            let path = string_arg(input, &["file_path"])?;
            // The numbers its result prints are exact even when the result
            // was cut at the tool's limits; the call's offset and limit only
            // when the result prints none.
            let ranges = numbered_run(result, Numbering::Tab)
                .map(|(range, _)| range)
                .or_else(|| offset_limit_range(input))
                .into_iter()
                .collect();
            one(Contribution {
                path,
                access: Some(Access::Read),
                ranges,
                fragments: vec![result.to_string()],
            })
        }
        "Edit" | "MultiEdit" => {
            let path = string_arg(input, &["file_path"])?;
            // The numbered snippet the result prints, when it prints one.
            let ranges = numbered_run(result, Numbering::Tab)
                .map(|(range, _)| range)
                .into_iter()
                .collect();
            let mut fragments = edit_strings(input);
            fragments.push(result.to_string());
            one(Contribution {
                path,
                access: Some(Access::Edit),
                ranges,
                fragments,
            })
        }
        "NotebookEdit" => {
            let path = string_arg(input, &["notebook_path", "file_path"])?;
            let mut fragments = Vec::new();
            fragments.extend(string_arg(input, &["new_source"]));
            fragments.push(result.to_string());
            one(Contribution {
                path,
                access: Some(Access::Edit),
                ranges: Vec::new(),
                fragments,
            })
        }
        "Write" => {
            let path = string_arg(input, &["file_path"])?;
            let content = string_arg(input, &["content"]).unwrap_or_default();
            let ranges = LineRange::new(1, line_count(&content)).into_iter().collect();
            one(Contribution {
                path,
                access: Some(Access::Write),
                ranges,
                fragments: vec![content, result.to_string()],
            })
        }
        "Grep" => {
            let mode =
                string_arg(input, &["output_mode"]).unwrap_or_else(|| "files_with_matches".into());
            match mode.as_str() {
                "content" => Some(search_lines(result)),
                // `files_with_matches` lists the file without ranges; `count`
                // prints `path:count`, which names the file the same way.
                _ => Some(listed_paths(result, Access::Search, true)),
            }
        }
        "Glob" => Some(listed_paths(result, Access::List, false)),
        _ => None,
    }
}

/// The old and new strings of an `Edit` or the edits of a `MultiEdit`, which
/// are the content the call carries.
fn edit_strings(input: &Value) -> Vec<String> {
    let mut strings = Vec::new();
    let mut push_edit = |edit: &Value| {
        for key in ["old_string", "new_string"] {
            if let Some(text) = edit.get(key).and_then(Value::as_str) {
                strings.push(text.to_string());
            }
        }
    };
    push_edit(input);
    for edit in input.get("edits").and_then(Value::as_array).into_iter().flatten() {
        push_edit(edit);
    }
    strings
}

/// Split a search output line into its path and line number: `path:12:text`
/// for a match, `path-12-text` for a context line (`known` are the paths
/// already seen on match lines, which decide the ambiguous `-` form).
fn split_search_line<'a>(
    line: &'a str,
    known: &BTreeSet<String>,
) -> Option<(&'a str, u32, &'a str)> {
    // A Windows drive prefix (`C:\...`) holds a colon that is not a separator.
    let skip =
        if line.len() > 2 && line.as_bytes()[1] == b':' && line.as_bytes()[0].is_ascii_alphabetic()
        {
            2
        } else {
            0
        };
    let bytes = line.as_bytes();
    let mut at = skip;
    while at < bytes.len() {
        if bytes[at] == b':' {
            let digits = bytes[at + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && digits <= 9 && bytes.get(at + 1 + digits) == Some(&b':') && at > 0 {
                let number = line[at + 1..at + 1 + digits].parse().ok()?;
                return Some((&line[..at], number, &line[at + 2 + digits..]));
            }
        }
        at += 1;
    }
    // A context line of a path already seen on a match line.
    for path in known {
        if let Some(rest) = line.strip_prefix(path.as_str()).and_then(|rest| rest.strip_prefix('-'))
        {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 && digits <= 9 && rest.as_bytes().get(digits) == Some(&b'-') {
                return Some((
                    &line[..path.len()],
                    rest[..digits].parse().ok()?,
                    &rest[digits + 1..],
                ));
            }
        }
    }
    None
}

/// The files a content-mode search result prints lines of, with those lines'
/// numbers as single-line ranges.
fn search_lines(result: &str) -> Vec<Contribution> {
    let mut known = BTreeSet::new();
    // First pass: the paths on match lines.
    for line in result.lines() {
        if let Some((path, _, _)) = split_search_line(line, &BTreeSet::new()) {
            known.insert(path.to_string());
        }
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_path: BTreeMap<String, Contribution> = BTreeMap::new();
    for line in result.lines() {
        let Some((path, number, _)) = split_search_line(line, &known) else {
            continue;
        };
        let entry = by_path.entry(path.to_string()).or_insert_with(|| {
            order.push(path.to_string());
            Contribution {
                path: path.to_string(),
                access: Some(Access::Search),
                ranges: Vec::new(),
                fragments: Vec::new(),
            }
        });
        entry.ranges.extend(LineRange::new(number, number));
        entry.fragments.push(line.to_string());
    }
    order.into_iter().filter_map(|path| by_path.remove(&path)).collect()
}

/// The paths a listing result names, one per line (`path:count` lines of a
/// count-mode search with `strip_count`), skipping the notes tools add.
fn listed_paths(result: &str, access: Access, strip_count: bool) -> Vec<Contribution> {
    result
        .lines()
        .map(str::trim_end)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with('(')
                && !line.starts_with('<')
                && !line.starts_with("No files found")
                && !line.starts_with("Found ")
                && line.len() <= MAX_PATH_BYTES
        })
        .map(|line| {
            let path = if strip_count {
                line.rsplit_once(':')
                    .filter(|(_, count)| {
                        !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit())
                    })
                    .map_or(line, |(path, _)| path)
            } else {
                line
            };
            Contribution {
                path: path.to_string(),
                access: Some(access),
                ranges: Vec::new(),
                fragments: vec![line.to_string()],
            }
        })
        .collect()
}

/// The memory files of Claude Code's "Codebase and user instructions" reminder
/// (`Contents of <path> (<description>):` entries), or `None` when `text` is
/// not that reminder.
fn claude_memory_entries(text: &str) -> Option<Vec<Contribution>> {
    const MARKER: &str = "Codebase and user instructions are shown below";
    let body = text.trim_start();
    let body = body.strip_prefix("<system-reminder>").map(str::trim_start).unwrap_or(body);
    if !body.starts_with(MARKER) {
        return None;
    }
    let mut entries: Vec<Contribution> = Vec::new();
    for line in text.lines() {
        let header = line
            .strip_prefix("Contents of ")
            .filter(|rest| rest.ends_with("):"))
            .and_then(|rest| rest.rfind(" (").map(|at| rest[..at].to_string()));
        match header {
            Some(path) => entries.push(Contribution {
                path,
                access: Some(Access::Memory),
                ranges: Vec::new(),
                fragments: vec![format!("{line}\n")],
            }),
            None => {
                if line.trim() != "</system-reminder>" {
                    if let Some(entry) = entries.last_mut() {
                        let fragment = entry.fragments.last_mut().expect("an entry has a fragment");
                        fragment.push_str(line);
                        fragment.push('\n');
                    }
                }
            }
        }
    }
    Some(entries)
}

/// An `@`-mention Claude Code injects: a reminder `Called the Read tool with
/// the following input: {...}` at `index`, followed by the reminder `Result of
/// calling the Read tool:` with the file's numbered lines.
fn claude_mention(items: &[Item], index: usize) -> Option<Contribution> {
    const CALLED: &str = "Called the Read tool with the following input: ";
    const RESULT: &str = "Result of calling the Read tool:";
    let text = |at: usize| match items.get(at).map(|item| &item.kind) {
        Some(ItemKind::Text { text, .. }) => Some(text.as_str()),
        _ => None,
    };
    let called = text(index)?;
    let rest = called.trim_start().strip_prefix("<system-reminder>")?.trim_start();
    let json = rest.strip_prefix(CALLED)?;
    let json = json.split("\n</system-reminder>").next()?.trim();
    let input: Value = serde_json::from_str(json).ok()?;
    let path = string_arg(&input, &["file_path"])?;
    let result = text(index + 1)?;
    let body = result
        .trim_start()
        .strip_prefix("<system-reminder>")?
        .trim_start()
        .strip_prefix(RESULT)?;
    let (range, _) = numbered_run(body, Numbering::Tab)?;
    Some(Contribution {
        path,
        access: Some(Access::Mention),
        ranges: vec![range],
        fragments: vec![called.to_string(), result.to_string()],
    })
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

fn codex_memory_entry(text: &str) -> Option<Contribution> {
    let rest = text.strip_prefix("# AGENTS.md instructions for ")?;
    let directory = rest.lines().next()?.trim();
    if directory.is_empty() {
        return None;
    }
    let path = if directory.ends_with('/') {
        format!("{directory}AGENTS.md")
    } else {
        format!("{directory}/AGENTS.md")
    };
    Some(Contribution {
        path,
        access: Some(Access::Memory),
        ranges: Vec::new(),
        fragments: vec![text.to_string()],
    })
}

/// The output of a Codex `exec_command` result and whether the command
/// succeeded. The result reads `Chunk ID: ...\nWall time: ...\nProcess exited
/// with code N\nOriginal token count: N\nOutput:\n<output>`; a result that does
/// not follow it is read whole (and attributes nothing it cannot prove).
fn codex_output(result: &str) -> Option<(&str, bool)> {
    let (head, output) = result.split_once("Output:\n")?;
    let exited_ok = head
        .lines()
        .find_map(|line| line.strip_prefix("Process exited with code "))
        .map(|code| code.trim() == "0");
    // A still-running command (`Process running with session ID ...`) has no
    // exit code yet: its output is not a finished read.
    Some((output, exited_ok.unwrap_or(false)))
}

fn codex_tool(tool: &str, input: &Value, result: &str) -> Option<Vec<Contribution>> {
    if tool != "exec_command" {
        return None;
    }
    let cmd = string_arg(input, &["cmd"])?;
    let (output, succeeded) = codex_output(result)?;
    // `apply_patch` answers in the nested form `Exit code: 0 ... Output: ...`.
    if !(succeeded || (cmd.trim_start().starts_with("apply_patch") && result.contains("Success.")))
    {
        return None;
    }
    let parsed = shell_words::split(&cmd).ok()?;
    shell_attribution(&parsed, output, result, 0)
}

/// The attribution of a parsed command line given what it printed.
fn shell_attribution(
    parsed: &Split,
    output: &str,
    whole_result: &str,
    depth: usize,
) -> Option<Vec<Contribution>> {
    let mut groups = shell_words::pipelines(parsed);
    // `cd dir && command`: the directory change prints nothing.
    groups.retain(|group| {
        !(group.len() == 1 && group[0].words.first().map(String::as_str) == Some("cd"))
    });
    let [group] = groups.as_slice() else {
        return None;
    };
    // `bash -lc 'script'`: attribute the script.
    if let [command] = group.as_slice() {
        if let Some(script) = shell_wrapper_script(command) {
            if depth >= 2 {
                return None;
            }
            let inner = shell_words::split(&script).ok()?;
            return shell_attribution(&inner, output, whole_result, depth + 1);
        }
    }
    match group.as_slice() {
        [command] => single_command(command, parsed, output, whole_result),
        // `nl -ba F | sed -n 'A,Bp'`: `nl`'s numbers survive the filter, so the
        // printed numbers are the range.
        [first, rest @ ..]
            if first.words.first().map(String::as_str) == Some("nl")
                && rest.iter().all(|c| {
                    matches!(
                        c.words.first().map(String::as_str),
                        Some("sed" | "head" | "tail")
                    )
                }) =>
        {
            let file = single_file_arg(
                &first.words[1..],
                &["-b", "-n", "-w", "-s", "-v", "-i", "-l"],
            )?;
            let ranges = numbered_run(output, Numbering::Tab)
                .map(|(range, _)| range)
                .into_iter()
                .collect();
            one(Contribution {
                path: file,
                access: Some(Access::Read),
                ranges,
                fragments: vec![whole_result.to_string()],
            })
        }
        _ => None,
    }
}

/// The script of `bash -c '...'` / `sh -lc '...'`.
fn shell_wrapper_script(command: &Command) -> Option<String> {
    let (program, args) = command.words.split_first()?;
    let name = program.rsplit('/').next().unwrap_or(program);
    if !matches!(name, "bash" | "sh" | "zsh" | "dash") {
        return None;
    }
    let flag = args.iter().position(|arg| {
        arg.starts_with('-')
            && !arg.starts_with("--")
            && arg[1..].chars().all(|c| c.is_ascii_alphabetic())
            && arg.contains('c')
    })?;
    args.get(flag + 1).cloned()
}

/// The arguments of a command that are not flags (and not the value of a flag
/// that takes one, `value_flags`).
fn positional(args: &[String], value_flags: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if arg == "--" {
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            // `-n 5` takes its value from the next word; `-n5` carries it.
            skip = value_flags.contains(&arg.as_str());
            continue;
        }
        out.push(arg.clone());
    }
    out
}

fn single_file_arg(args: &[String], value_flags: &[&str]) -> Option<String> {
    let mut files = positional(args, value_flags);
    (files.len() == 1).then(|| files.remove(0))
}

fn single_command(
    command: &Command,
    parsed: &Split,
    output: &str,
    whole_result: &str,
) -> Option<Vec<Contribution>> {
    let (program, args) = command.words.split_first()?;
    let output_lines = u32::try_from(output.lines().count()).unwrap_or(u32::MAX);
    let read = |path: String, ranges: Vec<LineRange>| {
        one(Contribution {
            path,
            access: Some(Access::Read),
            ranges,
            fragments: vec![whole_result.to_string()],
        })
    };
    // A command whose standard output went to a file printed no content.
    if command.redirected && program != "apply_patch" {
        return None;
    }
    match program.as_str() {
        "apply_patch" => {
            let patch = match command.heredoc {
                Some(slot) => parsed.heredocs.get(slot)?.clone(),
                None => args.first()?.clone(),
            };
            let mut contributions = patch_contributions(&patch);
            // The patch's result belongs to the call too: with the first file.
            contributions.first_mut()?.fragments.push(whole_result.to_string());
            Some(contributions)
        }
        "cat" => {
            // One file: its whole content is the output.
            let file = single_file_arg(args, &[])?;
            read(file, LineRange::new(1, output_lines).into_iter().collect())
        }
        "sed" => {
            let silent = args.iter().any(|arg| {
                arg == "-n"
                    || (arg.starts_with('-')
                        && !arg.starts_with("--")
                        && arg.contains('n')
                        && !arg.contains('i'))
            });
            if !silent || args.iter().any(|arg| arg.starts_with("-i") || arg == "--in-place") {
                return None;
            }
            let mut words = positional(args, &["-e", "-f"]);
            // `-e SCRIPT` forms carry the script in a flag value.
            let scripts: Vec<String> = args
                .windows(2)
                .filter(|pair| pair[0] == "-e")
                .map(|pair| pair[1].clone())
                .collect();
            let (script, file) = if scripts.is_empty() {
                if words.len() != 2 {
                    return None;
                }
                let file = words.pop()?;
                (words.pop()?, file)
            } else {
                (scripts.join(";"), single_file_arg(args, &["-e", "-f"])?)
            };
            let ranges = sed_print_ranges(&script, output_lines)?;
            read(file, ranges)
        }
        "head" => {
            let file = single_file_arg(args, &["-n", "-c"])?;
            let count = head_tail_count(args, false);
            let ranges = match count {
                Some(HeadTail::Lines(n)) => {
                    LineRange::new(1, n.min(output_lines)).into_iter().collect()
                }
                // Bytes (`-c`) or no count: the first lines are known only by
                // what was printed.
                Some(HeadTail::Bytes) => Vec::new(),
                None => LineRange::new(1, 10.min(output_lines)).into_iter().collect(),
                Some(HeadTail::From(_)) => return None,
            };
            read(file, ranges)
        }
        "tail" => {
            let file = single_file_arg(args, &["-n", "-c"])?;
            // The range of a tail is unknown (it depends on the file's
            // length); only `-n +N` names where it starts.
            let ranges = match head_tail_count(args, true) {
                Some(HeadTail::From(start)) => {
                    LineRange::new(start, start.saturating_add(output_lines).saturating_sub(1))
                        .into_iter()
                        .collect()
                }
                _ => Vec::new(),
            };
            read(file, ranges)
        }
        "nl" => {
            let file = single_file_arg(args, &["-b", "-n", "-w", "-s", "-v", "-i", "-l"])?;
            let ranges = numbered_run(output, Numbering::Tab)
                .map(|(range, _)| range)
                .into_iter()
                .collect();
            read(file, ranges)
        }
        "rg" | "grep" | "egrep" | "fgrep" => grep_attribution(program, args, output),
        _ => None,
    }
}

/// What a `head`/`tail` count flag asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadTail {
    /// `-n N`: N lines.
    Lines(u32),
    /// `-n +N` (tail): from line N.
    From(u32),
    /// `-c N`: bytes.
    Bytes,
}

fn head_tail_count(args: &[String], tail: bool) -> Option<HeadTail> {
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let value = if arg == "-n" || arg == "--lines" {
            iter.next().map(String::as_str)
        } else if let Some(rest) = arg.strip_prefix("-n").filter(|rest| !rest.is_empty()) {
            Some(rest)
        } else if let Some(rest) = arg.strip_prefix("--lines=") {
            Some(rest)
        } else if arg == "-c" || arg == "--bytes" || arg.starts_with("-c") && arg.len() > 2 {
            return Some(HeadTail::Bytes);
        } else if arg.len() > 1
            && arg.starts_with('-')
            && arg[1..].bytes().all(|b| b.is_ascii_digit())
        {
            // The obsolete `-N` form.
            Some(&arg[1..])
        } else {
            continue;
        };
        let value = value?;
        if let Some(start) = value.strip_prefix('+').filter(|_| tail) {
            return start.parse().ok().map(HeadTail::From);
        }
        return value.parse().ok().map(HeadTail::Lines);
    }
    None
}

/// The ranges a `sed -n` script prints: `A,Bp`, `Ap`, `A,$p`, joined by `;` or
/// newlines. `$` as the end is resolved by what was printed; a script of any
/// other shape is not understood (`None`).
fn sed_print_ranges(script: &str, output_lines: u32) -> Option<Vec<LineRange>> {
    let mut ranges = Vec::new();
    let mut printed_so_far = 0u32;
    for part in script.split([';', '\n']).map(str::trim).filter(|p| !p.is_empty()) {
        let body = part.strip_suffix('p')?;
        let (first, last) = match body.split_once(',') {
            Some((first, last)) => (first.trim(), Some(last.trim())),
            None => (body.trim(), None),
        };
        let start: u32 = first.parse().ok()?;
        let end: u32 = match last {
            None => start,
            Some("$") => start
                .saturating_add(output_lines.saturating_sub(printed_so_far))
                .saturating_sub(1),
            Some(end) => end.parse().ok()?,
        };
        let range = LineRange::new(start, end)?;
        printed_so_far = printed_so_far.saturating_add(range.end - range.start + 1);
        ranges.push(range);
    }
    // A file shorter than the range prints fewer lines than it asked for: the
    // lines printed are the truth.
    if ranges.len() == 1 {
        let range = ranges[0];
        let asked = range.end - range.start + 1;
        if output_lines < asked {
            return Some(
                LineRange::new(range.start, range.start + output_lines.max(1) - 1)
                    .into_iter()
                    .collect(),
            )
            .filter(|r: &Vec<LineRange>| output_lines > 0 && !r.is_empty());
        }
    }
    (!ranges.is_empty()).then_some(ranges)
}

/// `rg -n` and `grep -n`: the files whose lines the output prints.
fn grep_attribution(program: &str, args: &[String], output: &str) -> Option<Vec<Contribution>> {
    // Line numbers need `-n` (`rg` prints them when stdout is a terminal, and
    // an agent's pipes are not one, so without `-n` there are none).
    let numbered = args.iter().any(|arg| {
        arg == "-n"
            || arg == "--line-number"
            || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('n'))
    });
    if !numbered {
        return None;
    }
    let value_flags: &[&str] = if program == "rg" {
        &[
            "-e",
            "-g",
            "--glob",
            "-t",
            "--type",
            "-A",
            "-B",
            "-C",
            "-m",
            "--max-count",
            "-f",
            "-j",
            "-M",
        ]
    } else {
        &["-e", "-f", "-A", "-B", "-C", "-m", "--include", "--exclude"]
    };
    let words = positional(args, value_flags);
    // The first positional is the pattern (unless `-e` gave it); the rest are
    // the paths searched.
    let explicit_pattern = args.iter().any(|arg| arg == "-e" || arg == "-f");
    let paths = &words[usize::from(!explicit_pattern).min(words.len())..];
    let by_lines = search_lines(output);
    if !by_lines.is_empty() {
        return Some(by_lines);
    }
    // One file searched: the output has no path prefix, only `N:text`.
    let [file] = paths else {
        return None;
    };
    let mut ranges = Vec::new();
    let mut fragments = Vec::new();
    for line in output.lines() {
        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && matches!(line.as_bytes().get(digits), Some(b':' | b'-')) {
            ranges.extend(line[..digits].parse().ok().and_then(|n| LineRange::new(n, n)));
            fragments.push(line.to_string());
        }
    }
    (!ranges.is_empty()).then(|| {
        vec![Contribution {
            path: file.clone(),
            access: Some(Access::Search),
            ranges,
            fragments,
        }]
    })
}

/// The files an `apply_patch` envelope names, each with its section of the
/// patch as its fragment (no ranges): <https://github.com/openai/codex/blob/main/codex-rs/apply-patch/apply_patch_tool_instructions.md>.
fn patch_contributions(patch: &str) -> Vec<Contribution> {
    let mut contributions: Vec<Contribution> = Vec::new();
    let mut current: Option<usize> = None;
    for line in patch.lines() {
        let header = ["*** Add File: ", "*** Update File: ", "*** Delete File: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix));
        if let Some(path) = header {
            contributions.push(Contribution {
                path: path.trim().to_string(),
                access: Some(Access::Patch),
                ranges: Vec::new(),
                fragments: vec![format!("{line}\n")],
            });
            current = Some(contributions.len() - 1);
        } else if let Some(target) = line.strip_prefix("*** Move to: ") {
            if let Some(at) = current {
                contributions[at].fragments[0].push_str(&format!("{line}\n"));
            }
            contributions.push(Contribution {
                path: target.trim().to_string(),
                access: Some(Access::Patch),
                ranges: Vec::new(),
                fragments: vec![format!("{line}\n")],
            });
            current = Some(contributions.len() - 1);
        } else if line.starts_with("*** End Patch") || line.starts_with("*** Begin Patch") {
            current = None;
        } else if let Some(at) = current {
            contributions[at].fragments[0].push_str(line);
            contributions[at].fragments[0].push('\n');
        }
    }
    contributions
}

// ---------------------------------------------------------------------------
// OpenCode
// ---------------------------------------------------------------------------

fn opencode_tool(tool: &str, input: &Value, result: &str) -> Option<Vec<Contribution>> {
    match tool {
        "read" => {
            let path = string_arg(input, &["filePath", "path"])?;
            // Only the lines of the `<content>` block are numbered.
            let content = result.split_once("<content>").map_or(result, |(_, rest)| rest);
            let ranges = numbered_run(content, Numbering::Colon)
                .map(|(range, _)| range)
                .or_else(|| offset_limit_range(input))
                .into_iter()
                .collect();
            one(Contribution {
                path,
                access: Some(Access::Read),
                ranges,
                fragments: vec![result.to_string()],
            })
        }
        "edit" => {
            let path = string_arg(input, &["filePath", "path"])?;
            let mut fragments: Vec<String> = ["oldString", "newString"]
                .iter()
                .filter_map(|key| string_arg(input, &[key]))
                .collect();
            fragments.push(result.to_string());
            one(Contribution {
                path,
                access: Some(Access::Edit),
                ranges: Vec::new(),
                fragments,
            })
        }
        "write" => {
            let path = string_arg(input, &["filePath", "path"])?;
            let content = string_arg(input, &["content"]).unwrap_or_default();
            let ranges = LineRange::new(1, line_count(&content)).into_iter().collect();
            one(Contribution {
                path,
                access: Some(Access::Write),
                ranges,
                fragments: vec![content, result.to_string()],
            })
        }
        "patch" | "apply_patch" => {
            let patch = string_arg(input, &["patchText", "patch", "input"])?;
            let mut contributions = patch_contributions(&patch);
            contributions.first_mut()?.fragments.push(result.to_string());
            Some(contributions)
        }
        "grep" => Some(opencode_grep(result)),
        "glob" => Some(listed_paths(result, Access::List, false)),
        _ => None,
    }
}

/// OpenCode's `grep` result: `Found N matches`, then for each file a line
/// `<path>:` followed by `  Line N: text` lines.
fn opencode_grep(result: &str) -> Vec<Contribution> {
    let mut order: Vec<String> = Vec::new();
    let mut by_path: BTreeMap<String, Contribution> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in result.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("Line ") {
            let (number, _) = rest.split_once(':').unwrap_or((rest, ""));
            if let (Some(path), Ok(number)) = (&current, number.trim().parse::<u32>()) {
                if let Some(entry) = by_path.get_mut(path) {
                    entry.ranges.extend(LineRange::new(number, number));
                    entry.fragments.push(line.to_string());
                }
            }
        } else if !line.starts_with(' ') && line.ends_with(':') && !line.starts_with("Found ") {
            let path = line.trim_end_matches(':').to_string();
            by_path.entry(path.clone()).or_insert_with(|| {
                order.push(path.clone());
                Contribution {
                    path: path.clone(),
                    access: Some(Access::Search),
                    ranges: Vec::new(),
                    fragments: Vec::new(),
                }
            });
            current = Some(path);
        }
    }
    order.into_iter().filter_map(|path| by_path.remove(&path)).collect()
}

#[cfg(test)]
#[path = "context_files_tests.rs"]
mod tests;
