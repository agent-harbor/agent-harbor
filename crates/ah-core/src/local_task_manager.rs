// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Task Manager - Direct Task Execution
//!
//! This module provides the LocalTaskManager implementation that executes tasks
//! directly on the local machine without snapshot caching. It's designed for
//! local development and testing scenarios where users want immediate agent execution.
//!
//! Tasks are executed through the configured multiplexer (tmux, kitty, etc.) to provide
//! proper terminal window management and session isolation.

use crate::db::DatabaseManager;
use crate::task_manager::{
    PlanEntry, PlanEntryStatus, SaveDraftResult, SessionEvent, TaskLaunchCommand,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult,
};
use crate::task_manager_ipc::{BoxedIpcStream, IpcListener as TaskManagerListener};
use crate::task_manager_wire::{TaskManagerMessage, task_manager_socket_path};
use ah_domain_types::{
    AgentChoice, LogLevel, TaskExecution, TaskInfo, TaskState, ToolStatus, WorkspacePrepareOutput,
};
use ah_local_db::models::DraftRecord;
use ah_mux_core::{
    CommandOptions, Multiplexer, SplitDirection, SplitMode, WindowId, WindowOptions,
};
use ah_tui_multiplexer::{AwMultiplexer, LayoutConfig, PaneRole};
use async_trait::async_trait;
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as TokioMutex, broadcast, mpsc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiParseState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Extracts plain-text lines from streamed PTY bytes, stripping ANSI control sequences.
///
/// This is intentionally minimal and only needs to support "last N lines" style activity
/// rendering in the dashboard. It does not attempt to reconstruct a full terminal screen.
#[derive(Debug)]
struct PtyLineExtractor {
    state: AnsiParseState,
    current: Vec<u8>,
    last_partial_status_line: Option<String>,
}

impl Default for PtyLineExtractor {
    fn default() -> Self {
        Self {
            state: AnsiParseState::Ground,
            current: Vec::new(),
            last_partial_status_line: None,
        }
    }
}

impl PtyLineExtractor {
    fn push(&mut self, data: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();

        for &byte in data {
            match byte {
                b'\n' => {
                    if let Some(line) = self.finish_line() {
                        lines.push(line);
                    }
                }
                b'\r' => {
                    // Treat carriage returns as "line updates": flush the current line if it has
                    // meaningful content, then start a new line.
                    if let Some(line) = self.finish_line() {
                        lines.push(line);
                    }
                }
                0x08 => {
                    // Backspace: best-effort remove the last visible character.
                    let _ = self.current.pop();
                }
                _ => self.push_byte(byte),
            }
        }

        lines
    }

    fn flush_pending_line(&mut self) -> Option<String> {
        self.finish_line()
    }

    fn maybe_partial_status_line(&mut self) -> Option<String> {
        if self.current.is_empty() {
            return None;
        }

        let mut line = String::from_utf8_lossy(&self.current).into_owned();
        const MAX_BYTES: usize = 4096;
        if line.len() > MAX_BYTES {
            let mut end = MAX_BYTES;
            while end > 0 && !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
        }
        let line = line.trim_end().to_string();
        if line.is_empty() {
            return None;
        }

        let lower = line.to_ascii_lowercase();
        let looks_like_live_status = lower.contains("for shortcuts")
            || lower.contains("context left")
            || lower.contains("esc to interrupt")
            || lower.contains("working(");
        if !looks_like_live_status {
            return None;
        }

        if self.last_partial_status_line.as_deref() == Some(line.as_str()) {
            return None;
        }
        self.last_partial_status_line = Some(line.clone());
        Some(line)
    }

    fn finish_line(&mut self) -> Option<String> {
        if self.current.is_empty() {
            return None;
        }
        let mut line = String::from_utf8_lossy(&self.current).into_owned();
        self.current.clear();
        self.last_partial_status_line = None;
        // Avoid embedding trailing whitespace noise in the dashboard.
        const MAX_BYTES: usize = 4096;
        if line.len() > MAX_BYTES {
            let mut end = MAX_BYTES;
            while end > 0 && !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
        }
        let line = line.trim_end().to_string();
        if line.is_empty() { None } else { Some(line) }
    }

    fn push_byte(&mut self, byte: u8) {
        match self.state {
            AnsiParseState::Ground => {
                if byte == 0x1b {
                    self.state = AnsiParseState::Escape;
                    return;
                }
                if byte.is_ascii_control() && byte != b'\t' {
                    return;
                }
                self.current.push(byte);
            }
            AnsiParseState::Escape => {
                self.state = match byte {
                    b'[' => AnsiParseState::Csi,
                    b']' => AnsiParseState::Osc,
                    _ => AnsiParseState::Ground,
                };
            }
            AnsiParseState::Csi => {
                // CSI sequences end with a final byte in the range 0x40..=0x7E.
                if (0x40..=0x7e).contains(&byte) {
                    self.state = AnsiParseState::Ground;
                }
            }
            AnsiParseState::Osc => {
                // OSC sequences end with BEL, or ST (ESC \\).
                match byte {
                    0x07 => self.state = AnsiParseState::Ground,
                    0x1b => self.state = AnsiParseState::OscEscape,
                    _ => {}
                }
            }
            AnsiParseState::OscEscape => {
                self.state = if byte == b'\\' {
                    AnsiParseState::Ground
                } else {
                    AnsiParseState::Osc
                };
            }
        }
    }
}

/// Classifies PTY log lines for idle/active status transitions.
///
/// Some agent UIs (Codex, Claude CLI) communicate state through terminal
/// output patterns rather than structured protocol messages. This classifier
/// detects those patterns and emits appropriate `TaskState` transitions
/// alongside the `Log` events already produced by `PtyLineExtractor`.
///
/// The classifier is stateful: it tracks the current assumed state and the
/// previous log line to avoid redundant transitions and to handle multi-line
/// patterns (e.g. Codex prompt hint following an answer line).
#[derive(Debug)]
struct PtyStatusClassifier {
    current_state: TaskState,
    previous_line: Option<String>,
}

impl PtyStatusClassifier {
    fn new(initial_state: TaskState) -> Self {
        Self {
            current_state: initial_state,
            previous_line: None,
        }
    }

    /// Classify a PTY log line and return a state transition if one is detected.
    ///
    /// Returns `Some(TaskState)` when the line triggers a transition, `None` otherwise.
    /// The caller is responsible for emitting the corresponding `SessionEvent::Status`.
    fn classify_line(&mut self, line: &str) -> Option<TaskState> {
        let result = if log_indicates_waiting_for_user_input(line)
            || log_indicates_codex_turn_complete(self.previous_line.as_deref(), line)
            || log_indicates_claude_code_turn_complete(self.previous_line.as_deref(), line)
        {
            if self.current_state != TaskState::Paused {
                Some(TaskState::Paused)
            } else {
                None
            }
        } else if log_indicates_agent_turn_active(line) {
            let should_resume = should_apply_running_marker_from_log(
                self.current_state,
                self.previous_line.as_deref(),
                line,
            );
            if should_resume && self.current_state != TaskState::Running {
                Some(TaskState::Running)
            } else {
                None
            }
        } else {
            None
        };

        // Update internal state tracking.
        if let Some(new_state) = result {
            self.current_state = new_state;
        }
        self.previous_line = Some(line.to_string());

        result
    }
}

// ── PTY log line classification helpers ────────────────────────────────────
//
// These functions detect idle/active agent state from plain-text PTY output.
// They were originally in the TUI view model but belong here because the
// local task manager is the producer of PTY log events and is best positioned
// to classify them at the source.

/// Returns `true` if the log line indicates the agent is waiting for user input
/// (login prompt, authentication required, or explicit "waiting for reprompt" messages).
fn log_indicates_waiting_for_user_input(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    let hints = [
        "waiting for user input",
        "waiting for input",
        "waiting for human feedback",
        "waiting for intervention",
        "waiting for reprompt",
        "waiting for a reprompt",
        "awaiting reprompt",
        "awaiting user input",
        "awaiting your input",
        "ready for reprompt",
        "needs reprompt",
        "needs a reprompt",
        "waiting for follow-up prompt",
        "waiting for next prompt",
        "needs your input",
        "requires your input",
        "authentication required",
        "not authenticated",
        "unauthorized",
        "api error: 401",
        "please run /login",
        "oauth token has expired",
        "run codex login",
        "run `codex login`",
    ];
    hints.iter().any(|hint| normalized.contains(hint))
}

/// Returns `true` if the log line contains markers indicating the agent is
/// actively working (e.g. "Working(...)" spinner or "esc to interrupt").
fn log_indicates_agent_turn_active(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("esc to interrupt") || lower.contains("working(")
}

/// Returns `true` if the message contains a Codex-style prompt hint
/// (e.g. "? for shortcuts ... context left").
fn log_contains_codex_prompt_hint(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("for shortcuts")
        && (lower.contains("context left") || lower.contains("? for shortcuts"))
}

/// Returns `true` if the line starts with a user prompt marker.
///
/// Recognized prompt characters:
/// - `›` (U+203A) — Codex prompt marker
/// - `❯` (U+276F) — Claude Code prompt marker
fn log_is_user_prompt_line(message: &str) -> bool {
    let trimmed = message.trim_start();
    trimmed.starts_with('›') || trimmed.starts_with('❯')
}

/// Returns `true` if the line is a user reprompt line (user prompt without
/// the Codex shortcuts hint that accompanies the idle prompt).
fn log_is_user_reprompt_line(message: &str) -> bool {
    log_is_user_prompt_line(message) && !log_contains_codex_prompt_hint(message)
}

/// Returns `true` if the line is an agent activity status line starting with
/// a bullet character (e.g. `•`, `·`, `*`, `●`).
fn log_is_agent_activity_status_line(message: &str) -> bool {
    let trimmed = message.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };

    matches!(
        first,
        '•' | '·' | '*' | '✻' | '✢' | '✽' | '✶' | '✳' | '✴' | '✸' | '●'
    )
}

/// Returns `true` if the line contains a Claude Code idle prompt hint.
///
/// Claude Code shows `❯` (U+276F) as its input prompt when waiting for the user.
/// Unlike Codex which appends "? for shortcuts ... context left", Claude Code
/// just shows the bare `❯` prompt or `❯` followed by placeholder text.
fn log_contains_claude_code_prompt_hint(message: &str) -> bool {
    let trimmed = message.trim_start();
    trimmed.starts_with('❯')
}

/// Detects Claude Code turn completion from two adjacent PTY lines.
///
/// Claude Code signals turn completion by printing an answer line (usually
/// `●`-prefixed) followed by either:
/// - A horizontal separator line (`───...`) and then the `❯` prompt, or
/// - The `❯` prompt directly after the answer.
///
/// Since the PTY extractor may merge or split these across lines, we detect:
/// 1. Current line is the `❯` prompt AND previous was an answer or separator
/// 2. Current line contains both `●` answer and `❯` prompt (merged line)
fn log_indicates_claude_code_turn_complete(
    previous_message: Option<&str>,
    message: &str,
) -> bool {
    // Claude Code's prompt character
    let is_claude_prompt = log_contains_claude_code_prompt_hint(message);

    if is_claude_prompt {
        // If this is a prompt line and the previous was an answer or separator, it's idle
        if let Some(prev) = previous_message {
            let prev_trimmed = prev.trim_start();
            let prev_is_answer = prev_trimmed.starts_with('●');
            // Horizontal separator lines are all `─` characters (U+2500)
            let prev_is_separator = prev_trimmed.len() > 3
                && prev_trimmed.chars().all(|c| c == '─' || c == '—' || c == '-');
            if prev_is_answer || prev_is_separator {
                return true;
            }
        }
    }

    // Single merged line containing both answer bullet and prompt
    let trimmed = message.trim_start();
    if trimmed.starts_with('●') && message.contains('❯') {
        return true;
    }

    false
}

/// Returns `true` if the message is a "bare" running marker — a line that
/// consists only of spinner/working tokens without additional context.
/// These are often stale redraws from a previous completed turn.
fn log_is_bare_running_marker(message: &str) -> bool {
    let mut normalized = message.to_ascii_lowercase();
    normalized.retain(|ch| !ch.is_whitespace());
    if normalized.is_empty() {
        return false;
    }

    // Keep only the explicit spinner/running tokens; if anything remains,
    // this line carries additional context and is not a stale bare marker.
    let mut stripped = normalized.clone();
    stripped = stripped.replace("working(", "");
    stripped = stripped.replace("esctointerrupt", "");
    stripped = stripped.replace("•", "");
    stripped = stripped.replace("·", "");
    stripped = stripped.replace("*", "");
    stripped = stripped.replace("(", "");
    stripped = stripped.replace(")", "");
    stripped = stripped.replace(":", "");
    stripped = stripped.replace(".", "");
    stripped = stripped.replace("-", "");

    stripped.chars().all(|ch| ch.is_ascii_digit() || ch == 's')
}

/// Extract the user prompt text (after `›` or `❯`) stripped of shortcuts hints.
///
/// Recognizes both Codex (`›` U+203A) and Claude Code (`❯` U+276F) prompt
/// markers and returns the user's prompt text in lowercase for comparison.
fn extract_user_prompt_signature(message: &str) -> Option<String> {
    // Try Codex prompt marker first, then Claude Code
    let (start, marker_len) = message
        .find('›')
        .map(|pos| (pos, '›'.len_utf8()))
        .or_else(|| message.find('❯').map(|pos| (pos, '❯'.len_utf8())))?;
    let after_prompt = &message[start + marker_len..];
    let lower_after_prompt = after_prompt.to_ascii_lowercase();

    let end = lower_after_prompt
        .find("? for shortcuts")
        .or_else(|| lower_after_prompt.find("for shortcuts"))
        .unwrap_or(after_prompt.len());
    let prompt = after_prompt[..end].trim();
    if prompt.is_empty() {
        return None;
    }

    Some(prompt.to_ascii_lowercase())
}

/// Extract the Codex-specific prompt signature (only if the line contains the
/// prompt hint).
fn extract_codex_prompt_signature(message: &str) -> Option<String> {
    if !log_contains_codex_prompt_hint(message) {
        return None;
    }
    extract_user_prompt_signature(message)
}

/// Determines whether a "running" marker from PTY output should actually
/// transition the task from idle to running.
///
/// When the task is already paused (idle), bare spinner redraws from a previous
/// turn should not flip the state. A genuine resume requires evidence of a
/// new user reprompt or spinner lines with meaningful additional content.
fn should_apply_running_marker_from_log(
    current_state: TaskState,
    previous_message: Option<&str>,
    message: &str,
) -> bool {
    if current_state != TaskState::Paused {
        return true;
    }

    // Real reprompts from Codex can surface as a spinner-only activity line without
    // an explicit "› user prompt" line in the event stream. Treat those as resume.
    if log_indicates_agent_turn_active(message) && !log_contains_codex_prompt_hint(message) {
        // A pure "Working(...) esc to interrupt" marker is often a stale redraw
        // from the previous completed turn; keep idle in that narrow case.
        if !log_is_bare_running_marker(message) {
            return true;
        }

        // Spinner-prefixed activity lines are stronger evidence of a fresh turn.
        if log_is_agent_activity_status_line(message) {
            return true;
        }
    }

    let codex_idle_context = previous_message.is_some_and(log_contains_codex_prompt_hint)
        || log_contains_codex_prompt_hint(message);
    if !codex_idle_context {
        return true;
    }

    if log_is_user_reprompt_line(message) {
        return true;
    }

    if previous_message.is_some_and(log_is_user_reprompt_line) {
        return true;
    }

    let current_prompt_signature = extract_codex_prompt_signature(message);
    if let Some(current_prompt_signature) = current_prompt_signature {
        let previous_prompt_signature = previous_message.and_then(extract_codex_prompt_signature);
        if let Some(previous_prompt_signature) = previous_prompt_signature {
            if previous_prompt_signature == current_prompt_signature {
                // Re-prompting with identical text can keep the same codex prompt signature.
                // If we just saw the idle prompt line and now receive an active marker, treat
                // this as a fresh turn instead of stale idle redraw.
                let previous_was_idle_prompt_line = previous_message.is_some_and(|line| {
                    log_is_user_prompt_line(line) && log_contains_codex_prompt_hint(line)
                });
                if previous_was_idle_prompt_line && log_indicates_agent_turn_active(message) {
                    return true;
                }
                return false;
            }
            return true;
        }
        return true;
    }

    false
}

/// Detects Codex turn completion from two adjacent PTY lines.
///
/// Codex signals turn completion by printing an answer line (usually bullet-prefixed)
/// followed by the idle prompt hint (`› ... ? for shortcuts ... context left`).
/// This function detects that two-line pattern as well as single merged lines
/// containing both the answer and the prompt hint.
fn log_indicates_codex_turn_complete(previous_message: Option<&str>, message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();

    let assistant_answer_line = |line: &str| {
        let trimmed = line.trim_start();
        trimmed.starts_with('•')
            && !log_indicates_agent_turn_active(line)
            && !line.to_ascii_lowercase().contains("tip:")
    };

    let has_prompt_hint = log_contains_codex_prompt_hint(&normalized);
    let line_is_active = log_indicates_agent_turn_active(message);

    if line_is_active {
        // Active lines without codex prompt hints are always in-flight activity.
        if !has_prompt_hint {
            return false;
        }

        // Some snapshots merge stale running markers with the prompt hint immediately after
        // an assistant answer. Keep this as a completion signal.
        if previous_message.is_some_and(assistant_answer_line) {
            return true;
        }

        // If an active merged line follows the codex idle prompt line, prefer treating it
        // as a potential reprompt turn (even with the same prompt signature).
        if previous_message.is_some_and(|line| {
            log_is_user_prompt_line(line) && log_contains_codex_prompt_hint(line)
        }) {
            return false;
        }

        // If prompt signatures match, this is likely stale redraw of the same idle prompt.
        // If they differ, treat it as a new reprompt turn and let running heuristics resume.
        let current_prompt_signature = extract_codex_prompt_signature(message);
        let previous_prompt_signature = previous_message.and_then(extract_user_prompt_signature);
        return current_prompt_signature
            .zip(previous_prompt_signature)
            .map(|(current, previous)| current == previous)
            .unwrap_or(false);
    }

    // Single noisy PTY line may contain both the answer and the idle prompt hint.
    if has_prompt_hint && assistant_answer_line(message) {
        return true;
    }

    // More commonly in Codex, answer and prompt are split across adjacent lines:
    //   • Hi. How can I help?
    //   › Use /skills ... ? for shortcuts ... context left
    if !has_prompt_hint {
        return false;
    }

    previous_message
        .is_some_and(|line| assistant_answer_line(line) || log_is_user_prompt_line(line))
}

/// Truncate a string for log messages, preserving char boundaries.
#[allow(dead_code)]
fn truncate_for_log(value: &str) -> String {
    const MAX_LEN: usize = 160;
    if value.len() <= MAX_LEN {
        return value.to_string();
    }
    let mut end = MAX_LEN;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

fn expand_user_shell_template(template: &str, working_dir: &Path) -> String {
    let workspace =
        crate::agent_executor::AgentExecutor::shell_escape(working_dir.to_string_lossy().as_ref());
    template.replace("{workspace}", &workspace)
}

fn default_user_shell() -> Option<String> {
    fn env_non_empty(key: &str) -> Option<String> {
        std::env::var(key).ok().and_then(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
    }

    env_non_empty("SHELL").or_else(|| env_non_empty("COMSPEC"))
}

fn resolve_user_shell(template: Option<&str>, working_dir: &Path) -> String {
    if let Some(template) = template {
        let trimmed = template.trim();
        if !trimmed.is_empty() {
            return expand_user_shell_template(trimmed, working_dir);
        }
    }

    default_user_shell().unwrap_or_else(|| "bash".to_string())
}

fn preferred_user_bin_dirs(home: &Path) -> Vec<std::path::PathBuf> {
    vec![
        home.join(".local").join("bin"),
        home.join(".cargo").join("bin"),
        home.join(".npm-global").join("bin"),
        home.join(".local").join("share").join("pnpm"),
        home.join("bin"),
    ]
}

fn prefer_user_bin_dirs_in_path(original_path: &str) -> String {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return original_path.to_string();
    };

    let preferred_dirs: Vec<std::path::PathBuf> =
        preferred_user_bin_dirs(&home).into_iter().filter(|dir| dir.is_dir()).collect();
    if preferred_dirs.is_empty() {
        return original_path.to_string();
    }

    let preferred_set: HashSet<std::path::PathBuf> = preferred_dirs.iter().cloned().collect();
    let existing_dirs: Vec<std::path::PathBuf> = std::env::split_paths(original_path).collect();

    // Preserve non-preferred PATH entries in original order, deduplicated.
    let mut rest: Vec<std::path::PathBuf> = Vec::new();
    let mut rest_seen: HashSet<std::path::PathBuf> = HashSet::new();
    for dir in existing_dirs {
        if preferred_set.contains(&dir) {
            continue;
        }
        if rest_seen.insert(dir.clone()) {
            rest.push(dir);
        }
    }

    let mut result_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut seen: HashSet<std::path::PathBuf> = HashSet::new();

    for dir in preferred_dirs {
        if seen.insert(dir.clone()) {
            result_dirs.push(dir);
        }
    }

    for dir in rest {
        if seen.insert(dir.clone()) {
            result_dirs.push(dir);
        }
    }

    std::env::join_paths(&result_dirs)
        .ok()
        .and_then(|joined| joined.into_string().ok())
        .unwrap_or_else(|| original_path.to_string())
}

const TMUX_TASKS_WINDOW_TITLE: &str = "ah-tasks";
const TMUX_TASKS_WINDOW_BG_STYLE: &str = "bg=colour238";
const TMUX_TASKS_HISTORY_LIMIT: &str = "200000";
const TMUX_TERM_BCE_FRIENDLY: &str = "screen-256color-bce";
const TMUX_SHARED_TASKS_MAX_PANES: usize = 12;

#[derive(Debug, Clone)]
struct SharedTasksWindowState {
    window_id: WindowId,
}

fn best_effort_set_tmux_pane_title(pane_id: &str, title: &str) {
    let _ = std::process::Command::new("tmux")
        .args(["select-pane", "-t", pane_id, "-T", title])
        .status();
}

fn best_effort_set_tmux_pane_user_option(pane_id: &str, option: &str, value: &str) {
    let _ = std::process::Command::new("tmux")
        .args(["set-option", "-p", "-t", pane_id, option, value])
        .status();
}

fn best_effort_tag_tmux_task_pane(pane_id: &str, task_id: &str, session_id: &str) {
    // Use per-pane user options so the dashboard can reliably "step into" task panes even when
    // window names are auto-renamed or the agent updates terminal titles.
    // Ref: https://man.openbsd.org/tmux.1 (FORMATS and user options via "#{@option}")
    best_effort_set_tmux_pane_user_option(pane_id, "@ah_task_id", task_id);
    best_effort_set_tmux_pane_user_option(pane_id, "@ah_session_id", session_id);
}

fn best_effort_disable_tmux_window_auto_rename(window_id: &str) {
    let _ = std::process::Command::new("tmux")
        .args([
            "set-window-option",
            "-t",
            window_id,
            "automatic-rename",
            "off",
        ])
        .status();
    let _ = std::process::Command::new("tmux")
        .args(["set-window-option", "-t", window_id, "allow-rename", "off"])
        .status();
}

fn best_effort_set_tmux_window_background(window_id: &str) {
    // Some agent CLIs (notably Codex) render background colours only behind drawn characters.
    // When the window background is left as the terminal default, "empty" lines can show up as
    // black, producing distracting stripes between rendered content. We set a dark-grey
    // background to match Codex's default UI background (ANSI 256 colour 238).
    let _ = std::process::Command::new("tmux")
        .args([
            "set-window-option",
            "-t",
            window_id,
            "window-style",
            TMUX_TASKS_WINDOW_BG_STYLE,
        ])
        .status();
    let _ = std::process::Command::new("tmux")
        .args([
            "set-window-option",
            "-t",
            window_id,
            "window-active-style",
            TMUX_TASKS_WINDOW_BG_STYLE,
        ])
        .status();
}

fn best_effort_enable_tmux_window_mouse(window_id: &str) {
    // `mouse` is a session option in tmux, not a window option.
    // Derive the owning session from "<session>:<window-index>" targets.
    let session_target = window_id
        .split_once(':')
        .map(|(session, _)| session)
        .filter(|session| !session.is_empty())
        .unwrap_or(window_id);

    // Enable wheel scrolling via tmux copy-mode in task windows.
    let _ = std::process::Command::new("tmux")
        .args(["set-option", "-t", session_target, "mouse", "on"])
        .status();

    // Ensure sufficient scrollback in task windows so copy-mode has useful history
    // even for verbose agent output.
    let _ = std::process::Command::new("tmux")
        .args([
            "set-window-option",
            "-t",
            window_id,
            "history-limit",
            TMUX_TASKS_HISTORY_LIMIT,
        ])
        .status();
}

fn terminfo_entry_exists(term: &str) -> bool {
    let Some(first_byte) = term.as_bytes().first().copied() else {
        return false;
    };

    // ncurses stores terminfo entries under a directory derived from the first byte of the name:
    // - alphabetic: `<dir>/<first-char>/<term>`
    // - otherwise:  `<dir>/<hex>/<term>`
    // Ref: https://invisible-island.net/ncurses/man/terminfo.5.html
    let subdir = if first_byte.is_ascii_alphabetic() {
        String::from_utf8_lossy(&[first_byte]).to_string()
    } else {
        format!("{first_byte:02x}")
    };

    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("TERMINFO") {
        if !dir.is_empty() {
            dirs.push(std::path::PathBuf::from(dir));
        }
    }
    if let Some(dirs_var) = std::env::var_os("TERMINFO_DIRS") {
        for dir in dirs_var.to_string_lossy().split(':') {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                dirs.push(std::path::PathBuf::from(trimmed));
            }
        }
    }

    // Common fallbacks (TERMINFO_DIRS isn't always set, and TERMINFO may be unset).
    dirs.push(std::path::PathBuf::from("/etc/terminfo"));
    dirs.push(std::path::PathBuf::from("/usr/share/terminfo"));
    dirs.push(std::path::PathBuf::from("/lib/terminfo"));
    dirs.push(std::path::PathBuf::from("/usr/lib/terminfo"));

    dirs.into_iter().any(|dir| dir.join(&subdir).join(term).exists())
}

fn wrap_command_with_tmux_term_bce(command: &str) -> String {
    // Some terminal UIs rely on background-colour erase (BCE) semantics to keep the "canvas"
    // background consistent when clearing regions of the screen. In practice, tmux defaults
    // panes to TERM=tmux-256color, but that entry does not advertise BCE. This can show up as
    // black "stripes" on fully blank lines between rendered content.
    //
    // tmux will always reset TERM for panes, even if we pass `-e TERM=...` at window creation.
    // Instead, wrap the launched command so the agent process itself sees a BCE-friendly TERM.
    if terminfo_entry_exists(TMUX_TERM_BCE_FRIENDLY) {
        format!("env TERM={} {}", TMUX_TERM_BCE_FRIENDLY, command)
    } else {
        command.to_string()
    }
}

/// Generic Local task manager implementation that executes tasks through a multiplexer
///
/// This implementation runs agents directly from the current filesystem state,
/// without the snapshot caching complexity used by the server. Tasks are executed
/// through the configured multiplexer (tmux, kitty, etc.) to provide proper terminal
/// window management and session isolation.
pub struct GenericLocalTaskManager<M: Multiplexer + Send + Sync + 'static> {
    agent_executor: std::sync::Arc<crate::AgentExecutor>,
    db_manager: DatabaseManager,
    multiplexer: AwMultiplexer<M>,
    tui_user_shell: Option<String>,
    /// Shared tasks window for tmux split-mode launches. Keeps the dashboard window separate.
    shared_tasks_window: Arc<Mutex<Option<SharedTasksWindowState>>>,
    /// Single shared socket listener for all recording tasks
    shared_listener: Arc<TokioMutex<Option<TaskManagerListener>>>,
    /// Broadcast channels for distributing events to task subscribers
    event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
    /// Channels for sending control/input messages back to recorders
    recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    /// Tracks sessions for which a stop was requested so we can map exit into Cancelled.
    stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
    /// Flag to track if the accept loop is running
    accept_loop_running: Arc<Mutex<bool>>,
    /// Handle to the accept loop task
    accept_loop_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl<M> GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    /// Update the MCP config path for the agent executor
    pub fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.agent_executor.set_mcp_config_path(mcp_config_path);
    }

    /// Create a new generic local task manager with the specified multiplexer
    pub async fn new(
        config: crate::AgentExecutionConfig,
        multiplexer: M,
        tui_user_shell: Option<String>,
    ) -> anyhow::Result<Self> {
        let agent_executor = std::sync::Arc::new(crate::AgentExecutor::new(config));
        let db_manager = DatabaseManager::new().await?;
        let multiplexer = AwMultiplexer::new(multiplexer);
        let shared_listener = Arc::new(TokioMutex::new(None));
        let event_senders = Arc::new(Mutex::new(HashMap::new()));
        let recorder_senders = Arc::new(Mutex::new(HashMap::new()));
        let stop_requested_sessions = Arc::new(Mutex::new(HashSet::new()));
        let accept_loop_running = Arc::new(Mutex::new(false));
        let accept_loop_handle = Arc::new(Mutex::new(None));
        let shared_tasks_window = Arc::new(Mutex::new(None));
        Ok(Self {
            agent_executor,
            db_manager,
            multiplexer,
            tui_user_shell,
            shared_tasks_window,
            shared_listener,
            event_senders,
            recorder_senders,
            stop_requested_sessions,
            accept_loop_running,
            accept_loop_handle,
        })
    }

    /// Get a clone of the database manager
    pub fn db_manager(&self) -> DatabaseManager {
        self.db_manager.clone()
    }

    /// Ensure the shared listener is created and the accept loop is running
    async fn ensure_shared_listener(&self) -> anyhow::Result<()> {
        {
            let mut accept_loop_running = self.accept_loop_running.lock().unwrap();
            if *accept_loop_running {
                // Already running, nothing to do
                return Ok(());
            }
            // Reserve startup so concurrent callers don't race listener creation.
            *accept_loop_running = true;
        }

        let socket_path = task_manager_socket_path();
        tracing::debug!(
            "Creating task manager socket listener: {}",
            socket_path.display()
        );

        #[cfg(unix)]
        {
            // Clean up any stale socket file.
            let _ = std::fs::remove_file(&socket_path);
        }

        let listener = TaskManagerListener::bind(&socket_path).map_err(|e| {
            let mut accept_loop_running = self.accept_loop_running.lock().unwrap();
            *accept_loop_running = false;
            anyhow::anyhow!(
                "Failed to bind task manager socket {}: {}",
                socket_path.display(),
                e
            )
        })?;

        // Store the listener
        {
            let mut shared_listener = self.shared_listener.lock().await;
            *shared_listener = Some(listener);
        }

        // Clone the necessary Arcs for the accept loop
        let shared_listener = Arc::clone(&self.shared_listener);
        let event_senders = Arc::clone(&self.event_senders);
        let recorder_senders = Arc::clone(&self.recorder_senders);
        let stop_requested_sessions = Arc::clone(&self.stop_requested_sessions);
        let accept_loop_running = Arc::clone(&self.accept_loop_running);

        // Start the accept loop
        let handle = tokio::spawn(async move {
            Self::run_accept_loop(
                shared_listener,
                event_senders,
                recorder_senders,
                stop_requested_sessions,
                accept_loop_running,
            )
            .await;
        });

        // Store the handle
        {
            let mut accept_loop_handle = self.accept_loop_handle.lock().unwrap();
            *accept_loop_handle = Some(handle);
        }

        Ok(())
    }

    /// Run the accept loop that handles all incoming recorder connections
    async fn run_accept_loop(
        shared_listener: Arc<TokioMutex<Option<TaskManagerListener>>>,
        event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
        recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
        accept_loop_running: Arc<Mutex<bool>>,
    ) {
        // Accept connections and spawn handlers concurrently so multiple sessions can stream
        // events at the same time.

        while *accept_loop_running.lock().unwrap() {
            let listener_opt = {
                let mut guard = shared_listener.lock().await;
                match guard.as_mut() {
                    Some(listener) => Some(listener.accept().await),
                    None => None,
                }
            };

            match listener_opt {
                Some(Ok(stream)) => {
                    tracing::debug!("Accepted recorder connection");

                    // Clone the event_senders for the connection handler
                    let event_senders = Arc::clone(&event_senders);
                    let recorder_senders = Arc::clone(&recorder_senders);
                    let stop_requested_sessions = Arc::clone(&stop_requested_sessions);

                    // Handle this connection concurrently by spawning a new task
                    tokio::spawn(Self::handle_recorder_connection(
                        stream,
                        event_senders,
                        recorder_senders,
                        stop_requested_sessions,
                    ));
                }
                Some(Err(e)) => {
                    tracing::warn!("Failed to accept connection: {}", e);
                    // Continue the loop unless it's a permanent error
                    if e.kind() == std::io::ErrorKind::NotConnected {
                        break;
                    }
                    // Add a small delay to prevent busy looping on errors
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                None => {
                    tracing::error!("Shared listener is None");
                    break;
                }
            }

            // Check if we should still be running after each connection
            if !*accept_loop_running.lock().unwrap() {
                break;
            }
        }

        tracing::debug!("Accept loop ended");
    }

    /// Inject raw bytes into the running recorder PTY for the given session, if connected.
    pub async fn inject_input(&self, task_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let sender = {
            let guard = self.recorder_senders.lock().unwrap();
            guard.get(task_id).cloned()
        };

        if let Some(tx) = sender {
            tx.send(TaskManagerMessage::InjectInput(bytes.to_vec()))
                .map_err(|e| anyhow::anyhow!("failed to queue inject message: {}", e))?;
        } else {
            tracing::warn!(
                "No recorder connection available for task {}; cannot inject input",
                task_id
            );
        }
        Ok(())
    }

    /// Handle a single recorder connection
    async fn handle_recorder_connection(
        mut stream: BoxedIpcStream,
        event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
        recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
    ) {
        // First, read the session ID (length-prefixed)
        let session_id = match Self::read_session_id(&mut stream).await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("Failed to read session ID from recorder: {}", e);
                return;
            }
        };

        tracing::debug!("Recorder connected for session: {}", session_id);

        // Split stream for bidirectional use
        let (mut reader, mut writer) = tokio::io::split(stream);

        // Register a sender for control messages back to this recorder
        let (tx, mut rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
        {
            let mut senders = recorder_senders.lock().unwrap();
            if let Some(_old) = senders.insert(session_id.clone(), tx) {
                tracing::debug!(
                    "Replacing existing recorder sender for session {} (multiple connections)",
                    session_id
                );
            }
        }

        // Writer task
        let writer_session = session_id.clone();
        let writer_senders = Arc::clone(&recorder_senders);
        let writer_handle = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Err(e) = msg.write_to(&mut writer).await {
                    tracing::warn!(
                        "Failed to write message to recorder {}: {}",
                        writer_session,
                        e
                    );
                    break;
                }
            }
            let mut guard = writer_senders.lock().unwrap();
            guard.remove(&writer_session);
        });

        // Get the broadcast sender for this session
        let sender = {
            let event_senders_guard = event_senders.lock().unwrap();
            event_senders_guard.get(&session_id).cloned()
        };

        if sender.is_none() {
            tracing::warn!("No broadcast sender found for session: {}", session_id);
            return;
        }

        let sender = sender.unwrap();
        let mut pty_lines = PtyLineExtractor::default();
        let mut pty_classifier = PtyStatusClassifier::new(TaskState::Running);
        let mut exit_status_reported = false;

        // Now read events from the stream and broadcast them
        loop {
            let mut len_buf = [0u8; 4];
            if let Err(e) = reader.read_exact(&mut len_buf).await {
                tracing::debug!("Socket read error for session {}: {}", session_id, e);
                break;
            }
            let len = u32::from_le_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            if let Err(e) = reader.read_exact(&mut buf).await {
                tracing::warn!(
                    "Failed to read event data from socket for session {}: {}",
                    session_id,
                    e
                );
                break;
            }

            // First try the new envelope format, fall back to legacy SessionEvent
            match <TaskManagerMessage as ssz::Decode>::from_ssz_bytes(&buf) {
                Ok(TaskManagerMessage::SessionEvent(session_event)) => {
                    // Create a readable version of the session event for logging
                    let event_description = match &session_event {
                        ah_rest_api_contract::types::SessionEvent::Error(e) => {
                            format!("Error({})", String::from_utf8_lossy(&e.message))
                        }
                        ah_rest_api_contract::types::SessionEvent::Status(s) => {
                            format!("Status({:?})", s.status)
                        }
                        ah_rest_api_contract::types::SessionEvent::FileEdit(_) => {
                            "FileEdit".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::FileRead(_) => {
                            "FileRead".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ToolUse(_) => {
                            "ToolUse".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ToolResult(_) => {
                            "ToolResult".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Log(_) => "Log".to_string(),
                        ah_rest_api_contract::types::SessionEvent::Thought(_) => {
                            "Thought".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Diff(_) => "Diff".to_string(),
                        ah_rest_api_contract::types::SessionEvent::UserInput(_) => {
                            "UserInput".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Plan(_) => "Plan".to_string(),
                        ah_rest_api_contract::types::SessionEvent::TurnComplete(_) => {
                            "TurnComplete".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Workspace(w) => {
                            format!("Workspace({:?})", w.status)
                        }
                    };
                    tracing::trace!(
                        "Received session event from recorder for session {}: {}",
                        session_id,
                        event_description
                    );
                    if let Some(task_event) = convert_api_session_event(session_event) {
                        if let SessionEvent::Status { status, .. } = &task_event {
                            let is_final = matches!(
                                status,
                                TaskState::Completed
                                    | TaskState::Failed
                                    | TaskState::Cancelled
                                    | TaskState::Merged
                            );
                            if is_final {
                                exit_status_reported = true;
                                if let Ok(mut guard) = stop_requested_sessions.lock() {
                                    guard.remove(&session_id);
                                }
                            }
                        }
                        let _ = sender.send(task_event);
                    }
                }
                Ok(TaskManagerMessage::InjectInput(_)) => {
                    tracing::warn!(
                        "Unexpected InjectInput from recorder for session {}",
                        session_id
                    );
                }
                Ok(TaskManagerMessage::PtyData(data)) => {
                    // Convert raw PTY bytes into best-effort plaintext log lines so the dashboard
                    // can display "last N lines" live activity, even when no structured
                    // SessionEvent::Log events are emitted by the agent.
                    for line in pty_lines.push(&data) {
                        let _ = sender.send(SessionEvent::Log {
                            level: LogLevel::Info,
                            message: line.clone(),
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        // Classify the PTY line for idle/active status transitions and
                        // emit a Status event upstream so the TUI does not need to
                        // re-parse log lines with its own heuristics.
                        if let Some(new_state) = pty_classifier.classify_line(&line) {
                            let _ = sender.send(SessionEvent::Status {
                                status: new_state,
                                ts: Utc::now(),
                            });
                        }
                    }

                    // Some interactive UIs (including Codex) keep the prompt/status line without
                    // trailing newline while idle. Emit relevant partial status lines so the
                    // dashboard can transition Running <-> Idle without waiting for process exit.
                    if let Some(line) = pty_lines.maybe_partial_status_line() {
                        let _ = sender.send(SessionEvent::Log {
                            level: LogLevel::Info,
                            message: line.clone(),
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        if let Some(new_state) = pty_classifier.classify_line(&line) {
                            let _ = sender.send(SessionEvent::Status {
                                status: new_state,
                                ts: Utc::now(),
                            });
                        }
                    }
                }
                Ok(TaskManagerMessage::PtyResize(_)) => {
                    // follower plumbing not yet wired; ignore resize
                }
                Ok(TaskManagerMessage::CommandChunk(_)) => {
                    // piped output not handled in local manager yet
                }
                Ok(TaskManagerMessage::PtyExit(code)) => {
                    // Flush any trailing output that didn't end with a newline.
                    if let Some(line) = pty_lines.flush_pending_line() {
                        let _ = sender.send(SessionEvent::Log {
                            level: LogLevel::Info,
                            message: line,
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                    }
                    if !exit_status_reported {
                        exit_status_reported = true;
                        let stop_requested = stop_requested_sessions
                            .lock()
                            .ok()
                            .is_some_and(|guard| guard.contains(&session_id));
                        let (status, level, message) = if stop_requested {
                            (
                                TaskState::Cancelled,
                                LogLevel::Info,
                                "Task cancelled".to_string(),
                            )
                        } else if code == 0 {
                            (
                                TaskState::Completed,
                                LogLevel::Info,
                                "Process completed successfully".to_string(),
                            )
                        } else if code == u32::MAX {
                            (
                                TaskState::Failed,
                                LogLevel::Error,
                                "Process exited with unknown status".to_string(),
                            )
                        } else {
                            (
                                TaskState::Failed,
                                LogLevel::Error,
                                format!("Process exited with status {}", code),
                            )
                        };
                        let _ = sender.send(SessionEvent::Log {
                            level,
                            message,
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        let _ = sender.send(SessionEvent::Status {
                            status,
                            ts: Utc::now(),
                        });
                        if stop_requested {
                            if let Ok(mut guard) = stop_requested_sessions.lock() {
                                guard.remove(&session_id);
                            }
                        }
                    }
                }
                Ok(TaskManagerMessage::Signal(_)) => {
                    // control path not used in local manager
                }
                Ok(TaskManagerMessage::ExitStatus(code)) => {
                    if !exit_status_reported {
                        exit_status_reported = true;
                        let stop_requested = stop_requested_sessions
                            .lock()
                            .ok()
                            .is_some_and(|guard| guard.contains(&session_id));
                        let (status, level, message) = if stop_requested {
                            (
                                TaskState::Cancelled,
                                LogLevel::Info,
                                "Task cancelled".to_string(),
                            )
                        } else if code == 0 {
                            (
                                TaskState::Completed,
                                LogLevel::Info,
                                "Process completed successfully".to_string(),
                            )
                        } else if code == u32::MAX {
                            (
                                TaskState::Failed,
                                LogLevel::Error,
                                "Process exited with unknown status".to_string(),
                            )
                        } else {
                            (
                                TaskState::Failed,
                                LogLevel::Error,
                                format!("Process exited with status {}", code),
                            )
                        };
                        let _ = sender.send(SessionEvent::Log {
                            level,
                            message,
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        let _ = sender.send(SessionEvent::Status {
                            status,
                            ts: Utc::now(),
                        });
                        if stop_requested {
                            if let Ok(mut guard) = stop_requested_sessions.lock() {
                                guard.remove(&session_id);
                            }
                        }
                    }
                }
                Err(_) => {
                    match <ah_rest_api_contract::types::SessionEvent as ssz::Decode>::from_ssz_bytes(
                        &buf,
                    ) {
                        Ok(session_event) => {
                            if let Some(task_event) = convert_api_session_event(session_event) {
                                let _ = sender.send(task_event);
                            }
                        }
                        Err(e2) => {
                            tracing::warn!(
                                "Failed to decode message from recorder for session {}: {:?}",
                                session_id,
                                e2
                            );
                            break;
                        }
                    }
                }
            }
        }

        if let Some(line) = pty_lines.flush_pending_line() {
            let _ = sender.send(SessionEvent::Log {
                level: LogLevel::Info,
                message: line,
                tool_execution_id: None,
                ts: Utc::now(),
            });
        }

        if !exit_status_reported {
            let stop_requested = stop_requested_sessions
                .lock()
                .ok()
                .is_some_and(|guard| guard.contains(&session_id));
            let (status, level, message) = if stop_requested {
                (
                    TaskState::Cancelled,
                    LogLevel::Info,
                    "Task cancelled".to_string(),
                )
            } else {
                (
                    TaskState::Failed,
                    LogLevel::Error,
                    "Recorder disconnected unexpectedly; marking task as failed".to_string(),
                )
            };
            let _ = sender.send(SessionEvent::Log {
                level,
                message,
                tool_execution_id: None,
                ts: Utc::now(),
            });
            let _ = sender.send(SessionEvent::Status {
                status,
                ts: Utc::now(),
            });
            if let Ok(mut guard) = stop_requested_sessions.lock() {
                guard.remove(&session_id);
            }
        }

        // Ensure sender mapping is cleaned up if writer task hasn't already
        {
            let mut guard = recorder_senders.lock().unwrap();
            guard.remove(&session_id);
        }
        let _ = writer_handle.await;

        tracing::debug!("Recorder connection closed for session: {}", session_id);
    }

    /// Read the session ID from the recorder connection
    async fn read_session_id(stream: &mut BoxedIpcStream) -> anyhow::Result<String> {
        // Read length-prefixed session ID
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;

        let mut id_buf = vec![0u8; len];
        stream.read_exact(&mut id_buf).await?;

        String::from_utf8(id_buf).map_err(|e| anyhow::anyhow!("Invalid UTF-8 in session ID: {}", e))
    }
}

#[async_trait]
impl<M> TaskManager for GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.agent_executor.set_mcp_config_path(mcp_config_path);
    }

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        tracing::info!(
            "Starting task launch for description: {} with {} model(s)",
            params.description(),
            params.models().len()
        );

        let is_tmux = self.multiplexer.inner().id() == "tmux";

        // For local mode, we run agents directly from the current filesystem state
        // without snapshot caching. Tasks are executed through the configured multiplexer
        // to provide proper terminal window management and session isolation.

        // Disable recording if configured globally (e.g., when fs-snapshots is set to disable)
        if self.agent_executor.config().recording_disabled {
            // Note: record field is now immutable, we can't modify it
            tracing::info!("Recording disabled by configuration");
        }

        let base_task_id = params.task_id().to_string();

        // Use the repository path from the starting point if available.
        // This allows tasks to be launched in a different repository than where the TUI was started.
        // For FilesystemSnapshot or when no repository is specified, fall back to the process cwd.
        let starting_dir = {
            let repo_path = params.repository();
            let process_cwd =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

            if repo_path.is_empty() {
                tracing::debug!(
                    "No repository path in starting point, using process cwd: {}",
                    process_cwd.display()
                );
                process_cwd
            } else {
                let repo_dir = std::path::PathBuf::from(repo_path);
                if repo_dir != process_cwd {
                    tracing::info!(
                        "Task will execute in selected repository '{}' (different from TUI start directory '{}')",
                        repo_dir.display(),
                        process_cwd.display()
                    );
                }
                repo_dir
            }
        };

        tracing::info!(
            "Using base task ID: {}, starting directory: {}",
            base_task_id,
            starting_dir.display()
        );

        // Prepare isolated workspace if not in-place mode
        let (working_dir, workspace_prepare_output) = if *params.working_copy_mode()
            != crate::WorkingCopyMode::InPlace
        {
            tracing::info!("Preparing isolated workspace using ah workspace prepare command");

            // Get the full path to the ah binary
            let ah_path = match crate::agent_executor::ah_full_path() {
                Ok(path) => path,
                Err(e) => {
                    return TaskLaunchResult::Failure {
                        error: format!("Failed to get ah path: {}", e),
                    };
                }
            };

            // Construct the workspace prepare command with --json flag for machine-readable output
            let working_copy_arg = match params.working_copy_mode() {
                crate::WorkingCopyMode::Auto => "auto",
                crate::WorkingCopyMode::CowOverlay => "cow-overlay",
                crate::WorkingCopyMode::Worktree => "worktree",
                crate::WorkingCopyMode::InPlace => "in-place",
            };

            let mut cmd_args = vec![
                ah_path.clone(),
                "agent".to_string(),
                "workspace".to_string(),
                "prepare".to_string(),
                "--json".to_string(),
                "--working-copy".to_string(),
                working_copy_arg.to_string(),
                "--cwd".to_string(),
                starting_dir.to_string_lossy().to_string(),
            ];

            // Add fs-snapshots parameter if specified
            if let Some(fs_snapshots) = params.fs_snapshots() {
                cmd_args.push("--fs-snapshots".to_string());
                cmd_args.push(fs_snapshots.to_string());
            }

            // Add task-id parameter for branch creation
            // This ensures the agent works on an isolated branch from the start
            let task_id = params.task_id();
            if !task_id.is_empty() {
                cmd_args.push("--task-id".to_string());
                cmd_args.push(task_id.to_string());
                tracing::debug!(
                    task_id = %task_id,
                    "Passing task ID for branch creation in prepared workspace"
                );
            }

            // Add base-branch parameter if a branch is specified in the starting point
            // This ensures the task branch is created from the user-selected branch,
            // not whatever branch happens to be checked out in the repository
            let branch = params.branch();
            if !branch.is_empty() {
                cmd_args.push("--base-branch".to_string());
                cmd_args.push(branch.to_string());
                tracing::debug!(
                    base_branch = %branch,
                    "Passing base branch for task branch creation"
                );
            }

            tracing::debug!("Executing workspace prepare command: {:?}", cmd_args);

            // Execute the workspace prepare command and capture output
            let output =
                match std::process::Command::new(&cmd_args[0]).args(&cmd_args[1..]).output() {
                    Ok(output) => output,
                    Err(e) => {
                        return TaskLaunchResult::Failure {
                            error: format!("Failed to execute workspace prepare command: {}", e),
                        };
                    }
                };

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return TaskLaunchResult::Failure {
                    error: format!("Workspace preparation failed: {}", stderr),
                };
            }

            // Parse the JSON output to extract the workspace path
            let stdout = match String::from_utf8(output.stdout.clone()) {
                Ok(s) => s,
                Err(e) => {
                    return TaskLaunchResult::Failure {
                        error: format!("Failed to parse workspace prepare output as UTF-8: {}", e),
                    };
                }
            };

            let workspace_output: WorkspacePrepareOutput = match serde_json::from_str(&stdout) {
                Ok(output) => output,
                Err(e) => {
                    return TaskLaunchResult::Failure {
                        error: format!(
                            "Failed to parse workspace prepare JSON output: {}. Output was: {}",
                            e,
                            stdout.trim()
                        ),
                    };
                }
            };

            tracing::info!(
                "Prepared isolated workspace at: {} (mode: {}, provider: {}{})",
                workspace_output.exec_path.display(),
                workspace_output.working_copy,
                workspace_output.provider,
                workspace_output
                    .task_branch
                    .as_ref()
                    .map(|b| format!(", task_branch: {}", b))
                    .unwrap_or_default()
            );
            let exec_path = workspace_output.exec_path.clone();
            (exec_path, Some(workspace_output))
        } else {
            tracing::info!("Using in-place mode, no workspace isolation");
            (starting_dir.clone(), None)
        };

        // Store the working directory for later use (e.g., copy button in TUI)
        let working_dir_for_task = working_dir.clone();

        // Determine the working copy mode and provider strings for the event
        let (working_copy_str, provider_str) =
            if let Some(ref workspace_out) = workspace_prepare_output {
                // Values captured during workspace preparation
                (
                    workspace_out.working_copy.clone(),
                    workspace_out.provider.clone(),
                )
            } else {
                ("in_place".to_string(), "none".to_string())
            };

        // Extract working copy mode and snapshot from starting point
        let (_working_copy_mode, snapshot_id) = match params.starting_point() {
            crate::task_manager::StartingPoint::RepositoryBranch { .. } => {
                // For repository branches, use the specified working copy mode
                (*params.working_copy_mode(), None)
            }
            crate::task_manager::StartingPoint::RepositoryCommit { .. } => {
                // For specific commits, we would need to checkout that commit
                // For now, fall back to in-place mode
                tracing::warn!(
                    "RepositoryCommit starting point not fully implemented, using in-place mode"
                );
                (crate::WorkingCopyMode::InPlace, None)
            }
            crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } => {
                // For filesystem snapshots, always use auto mode
                (crate::WorkingCopyMode::Auto, Some(snapshot_id.clone()))
            }
        };

        // Launch a task for each model instance (respecting count)
        let mut launched_task_ids = Vec::new();
        let mut launched_working_dirs = Vec::new();
        let mut errors = Vec::new();
        let mut global_instance_index = 0;
        let mut session_plans = Vec::new();

        for (model_index, model) in params.models().iter().enumerate() {
            for instance_index in 0..model.count {
                // Generate unique session ID for this model instance
                let session_id = if params.models().len() == 1 && model.count == 1 {
                    // Single model, single instance - use base task ID
                    base_task_id.clone()
                } else if model.count == 1 {
                    // Single instance per model - use model index
                    format!("{}-{}", base_task_id, model_index)
                } else {
                    // Multiple instances - use global instance index
                    format!("{}-{}", base_task_id, global_instance_index)
                };

                tracing::info!(
                    "Launching task for agent '{:?}' with version '{}' and model '{}' (instance {}/{}) with session ID: {}",
                    model.agent.software,
                    model.agent.version,
                    model.model,
                    instance_index + 1,
                    model.count,
                    session_id
                );

                global_instance_index += 1;

                // For recording, ensure the shared socket listener is set up
                let task_manager_socket_path = if params.record() {
                    let name = task_manager_socket_path().to_string_lossy().to_string();
                    tracing::debug!("Using task manager socket: {}", name);

                    // Ensure the shared listener is created and accept loop is running
                    if let Err(e) = self.ensure_shared_listener().await {
                        errors.push(format!(
                            "Failed to setup shared listener for {}: {}",
                            session_id, e
                        ));
                        continue;
                    }

                    // Create broadcast channel for this task's events
                    {
                        let mut event_senders = self.event_senders.lock().unwrap();
                        let (tx, _rx) = broadcast::channel(100); // Buffer size of 100 events
                        event_senders.insert(session_id.clone(), tx);
                    }

                    Some(name)
                } else {
                    None
                };

                // Get the agent command line from the executor with advanced options
                let agent_cmd_args = match self.agent_executor.get_agent_command_with_options(
                    &params,
                    model,
                    crate::agent_executor::AgentCommandContext {
                        session_id: &session_id,
                        cwd: Some(&working_dir),
                        snapshot_id: snapshot_id.clone(),
                        task_manager_socket_path: task_manager_socket_path.as_deref(),
                        session_socket_path: None,
                    },
                ) {
                    Ok(cmd) => cmd,
                    Err(e) => {
                        tracing::error!(
                            "Failed to generate agent command for {}: {}",
                            session_id,
                            e
                        );
                        // Clean up broadcast channel if it was created
                        if params.record() {
                            let mut event_senders = self.event_senders.lock().unwrap();
                            event_senders.remove(&session_id);
                        }
                        errors.push(format!(
                            "Failed to generate agent command for {}: {}",
                            session_id, e
                        ));
                        continue;
                    }
                };

                let agent_cmd_inner = agent_cmd_args
                    .iter()
                    .map(|arg| crate::agent_executor::AgentExecutor::shell_escape(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                let agent_cmd_inner = if is_tmux {
                    wrap_command_with_tmux_term_bce(&agent_cmd_inner)
                } else {
                    agent_cmd_inner
                };

                tracing::info!(
                    "Generated agent command for {}: {}",
                    session_id,
                    agent_cmd_inner
                );

                session_plans.push((session_id, agent_cmd_inner));
            }
        }

        if let Some(shell_template) = self.tui_user_shell.as_deref() {
            let resolved = resolve_user_shell(Some(shell_template), &working_dir);
            tracing::info!(
                command = %resolved,
                "TUI shell pane command configured but disabled (agent-only layout)"
            );
        }

        let split_direction = match *params.split_mode() {
            SplitMode::Horizontal => SplitDirection::Horizontal,
            SplitMode::Vertical => SplitDirection::Vertical,
            SplitMode::Auto | SplitMode::None => SplitDirection::Auto,
        };

        let mut window_id: Option<String> = None;
        let mut split_source: Option<String> = None;

        // Capture current PATH to inject into tmux panes so agent binaries can be found.
        // This is critical when the TUI runs inside a nix-shell or direnv that adds
        // agent binaries (codex, claude, etc.) to PATH - tmux panes don't inherit
        // these by default.
        //
        // Also propagate a curated set of environment variables that agents commonly rely on
        // (API keys, SSH agent socket, etc.). tmux servers may outlive the shell that set these
        // variables, so new panes might miss them unless we inject them explicitly.
        //
        // Also propagate COLORTERM (or provide a best-effort fallback) to preserve truecolor
        // detection in agent CLIs.
        let mut env_vars: Vec<(String, String)> = Vec::new();
        let mut env_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut push_env = |key: &str, value: String| {
            let value = value.trim().to_string();
            if value.is_empty() {
                return;
            }
            if env_seen.insert(key.to_string()) {
                env_vars.push((key.to_string(), value));
            }
        };

        if let Ok(path) = std::env::var("PATH") {
            // Prefer user-local installs (e.g. ~/.local/bin) ahead of nix-shell PATH entries so
            // wrappers like `codex-acp` resolve the expected `codex` binary.
            push_env("PATH", prefer_user_bin_dirs_in_path(&path));
        }
        let tmux_client_termname = || -> Option<String> {
            std::env::var_os("TMUX")?;
            let output = std::process::Command::new("tmux")
                .args(["display-message", "-p", "#{client_termname}"])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let termname = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if termname.is_empty() {
                None
            } else {
                Some(termname)
            }
        };

        let colorterm_to_inject = std::env::var("COLORTERM").ok().and_then(|val| {
            let trimmed = val.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        let colorterm_to_inject = colorterm_to_inject.or_else(|| {
            let termname = tmux_client_termname().or_else(|| std::env::var("TERM").ok())?;
            let termname = termname.trim();
            if termname.is_empty() {
                return None;
            }
            let term_lower = termname.to_ascii_lowercase();
            let likely_truecolor = term_lower.contains("xterm")
                || term_lower.contains("tmux")
                || term_lower.contains("screen")
                || term_lower.contains("kitty")
                || term_lower.contains("wezterm")
                || term_lower.contains("ghostty")
                || term_lower.contains("alacritty")
                || term_lower.contains("foot");
            likely_truecolor.then_some("truecolor".to_string())
        });
        if let Some(colorterm) = colorterm_to_inject {
            push_env("COLORTERM", colorterm);
        }

        // Agent Harbor & agent credentials / runtime environment.
        //
        // These are intentionally explicit to avoid passing the entire environment through to tmux,
        // but still cover common agent CLIs and auth flows.
        for key in [
            // User/session identity and config roots (required for agent CLIs that store login
            // state under HOME/XDG directories, e.g. Claude Code).
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
            // Desktop/keyring context for OAuth-backed CLI logins.
            "DBUS_SESSION_BUS_ADDRESS",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "XDG_CURRENT_DESKTOP",
            "BROWSER",
            // SSH auth forwarding for git operations.
            "SSH_AUTH_SOCK",
            "SSH_AGENT_PID",
            "SSH_ASKPASS",
            "GIT_ASKPASS",
            "GIT_SSH_COMMAND",
            // Common GitHub auth variables.
            "GH_TOKEN",
            "GITHUB_TOKEN",
            // OpenAI/Codex auth variables (common names).
            "OPENAI_API_KEY",
            "OPENAI_API_BASE",
            "OPENAI_BASE_URL",
            "OPENAI_ORG_ID",
            "OPENAI_PROJECT",
            // Azure OpenAI.
            "AZURE_OPENAI_API_KEY",
            "AZURE_OPENAI_ENDPOINT",
            // Anthropic/Claude auth variables.
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            // Proxy settings (some environments require these for network egress).
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
        ] {
            if let Ok(value) = std::env::var(key) {
                push_env(key, value);
            }
        }

        // Propagate all AH_* variables (Agent Harbor configuration), including ACP helper vars.
        for (key, value) in std::env::vars() {
            if key.starts_with("AH_") || key.starts_with("CLAUDE_") || key.starts_with("CODEX_") {
                push_env(&key, value);
            }
        }
        let env_vars = if env_vars.is_empty() {
            None
        } else {
            Some(env_vars)
        };

        // Convert env vars to borrowed slices for multiplexer calls that need &str pairs.
        let env_owned: Vec<(String, String)> = env_vars.clone().unwrap_or_default();
        let env_refs: Vec<(&str, &str)> =
            env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let env_slice: Option<&[(&str, &str)]> = if env_refs.is_empty() {
            None
        } else {
            Some(env_refs.as_slice())
        };

        // For tmux: do NOT split the dashboard window. Instead:
        // - Single-session tasks go into a shared "ah-tasks" window (panes per task).
        // - Multi-session tasks (e.g., arena mode) get a dedicated task window so the
        //   related panes stay adjacent and easy to focus as a unit.
        let total_sessions = params.models().iter().map(|model| model.count).sum::<usize>();
        let use_shared_tasks_window = is_tmux && total_sessions == 1;
        let tmux_shared_window_has_capacity = |window_id: &WindowId| -> bool {
            match self.multiplexer.inner().list_panes(window_id) {
                Ok(panes) => {
                    let pane_count = panes.len();
                    if pane_count >= TMUX_SHARED_TASKS_MAX_PANES {
                        tracing::info!(
                            window_id = %window_id,
                            pane_count,
                            pane_cap = TMUX_SHARED_TASKS_MAX_PANES,
                            "Shared tmux tasks window reached pane capacity; rotating to a fresh shared window"
                        );
                        false
                    } else {
                        true
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        window_id = %window_id,
                        error = %err,
                        "Failed to inspect tmux shared tasks window panes; proceeding with split attempt"
                    );
                    true
                }
            }
        };

        for (session_id, agent_cmd_inner) in session_plans {
            if window_id.is_none() {
                let mut layout_split_mode = *params.split_mode();

                if is_tmux && !use_shared_tasks_window {
                    // For multi-session launches in tmux, always use a dedicated window to avoid
                    // splitting the dashboard pane. Additional sessions will still be split within
                    // the dedicated task window below.
                    layout_split_mode = SplitMode::None;
                }

                if use_shared_tasks_window {
                    let shared_snapshot = self.shared_tasks_window.lock().unwrap().clone();

                    let (tasks_window_id, first_agent_pane) = match shared_snapshot {
                        None => {
                            // First task in this TUI session:
                            // - If an `ah-tasks` window already exists, split a new pane there.
                            // - Otherwise create it and start the agent in the initial pane.
                            let existing_window = self
                                .multiplexer
                                .inner()
                                .list_windows(Some(TMUX_TASKS_WINDOW_TITLE))
                                .ok()
                                .and_then(|windows| {
                                    windows
                                        .into_iter()
                                        .rev()
                                        .find(|window| tmux_shared_window_has_capacity(window))
                                });

                            if let Some(window_id) = existing_window {
                                best_effort_disable_tmux_window_auto_rename(&window_id);
                                best_effort_set_tmux_window_background(&window_id);
                                best_effort_enable_tmux_window_mouse(&window_id);

                                match self.multiplexer.inner().split_pane(
                                    Some(&window_id),
                                    None,
                                    split_direction,
                                    Some(50),
                                    &CommandOptions {
                                        cwd: Some(&working_dir),
                                        env: env_slice,
                                    },
                                    Some(&agent_cmd_inner),
                                ) {
                                    Ok(pane_id) => {
                                        let mut shared = self.shared_tasks_window.lock().unwrap();
                                        *shared = Some(SharedTasksWindowState {
                                            window_id: window_id.clone(),
                                        });

                                        (window_id, pane_id)
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to split existing shared tmux tasks window; falling back to per-task window"
                                        );
                                        (String::new(), String::new())
                                    }
                                }
                            } else {
                                let window_opts = WindowOptions {
                                    title: Some(TMUX_TASKS_WINDOW_TITLE),
                                    cwd: Some(&working_dir),
                                    profile: None,
                                    init_command: Some(&agent_cmd_inner),
                                    // Keep the dashboard focused unless explicitly requested.
                                    focus: params.focus(),
                                    env: env_slice,
                                };

                                match self.multiplexer.inner().open_window(&window_opts) {
                                    Ok(window_id) => {
                                        best_effort_disable_tmux_window_auto_rename(&window_id);
                                        best_effort_set_tmux_window_background(&window_id);
                                        best_effort_enable_tmux_window_mouse(&window_id);
                                        let first_pane = self
                                            .multiplexer
                                            .inner()
                                            .list_panes(&window_id)
                                            .ok()
                                            .and_then(|panes| panes.into_iter().next())
                                            .unwrap_or_else(|| window_id.clone());

                                        let mut shared = self.shared_tasks_window.lock().unwrap();
                                        *shared = Some(SharedTasksWindowState {
                                            window_id: window_id.clone(),
                                        });

                                        (window_id, first_pane)
                                    }
                                    Err(err) => {
                                        // Fall back to per-task window creation below.
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to create shared tmux tasks window; falling back to per-task window"
                                        );
                                        (String::new(), String::new())
                                    }
                                }
                            }
                        }
                        Some(shared) => {
                            // Subsequent task: create a new pane in the shared tasks window.
                            // Target the window, not a pane, so tmux picks a currently live pane.
                            if !tmux_shared_window_has_capacity(&shared.window_id) {
                                let mut shared_state = self.shared_tasks_window.lock().unwrap();
                                *shared_state = None;
                                (String::new(), String::new())
                            } else {
                                match self.multiplexer.inner().split_pane(
                                    Some(&shared.window_id),
                                    None,
                                    split_direction,
                                    Some(50),
                                    &CommandOptions {
                                        cwd: Some(&working_dir),
                                        env: env_slice,
                                    },
                                    Some(&agent_cmd_inner),
                                ) {
                                    Ok(pane_id) => {
                                        best_effort_disable_tmux_window_auto_rename(
                                            &shared.window_id,
                                        );
                                        best_effort_set_tmux_window_background(&shared.window_id);
                                        best_effort_enable_tmux_window_mouse(&shared.window_id);
                                        (shared.window_id, pane_id)
                                    }
                                    Err(err) => {
                                        // Clear cached state and fall back to per-task window creation below.
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to split shared tmux tasks window; falling back to per-task window"
                                        );
                                        let mut shared_state =
                                            self.shared_tasks_window.lock().unwrap();
                                        *shared_state = None;
                                        (String::new(), String::new())
                                    }
                                }
                            }
                        }
                    };

                    if !tasks_window_id.is_empty() && !first_agent_pane.is_empty() {
                        let pane_title = format!("ah-task-{}", session_id);
                        best_effort_set_tmux_pane_title(&first_agent_pane, &pane_title);
                        best_effort_tag_tmux_task_pane(
                            &first_agent_pane,
                            &base_task_id,
                            &session_id,
                        );

                        window_id = Some(tasks_window_id);
                        split_source = Some(first_agent_pane);
                        tracing::info!("Task launched successfully with ID: {}", session_id);
                        launched_task_ids.push(session_id);
                        continue;
                    }

                    // Shared-window attempt failed. Never split the dashboard window as a
                    // fallback; use a dedicated task window instead.
                    layout_split_mode = SplitMode::None;
                }

                let layout_config = LayoutConfig {
                    task_id: &base_task_id,
                    working_dir: &working_dir,
                    editor_cmd: None,
                    agent_cmd: &agent_cmd_inner,
                    log_cmd: None, // No separate log command for now
                    split_mode: layout_split_mode,
                    focus: params.focus(),
                    env: env_vars.clone(),
                };

                let layout_result = match self.multiplexer.create_task_layout(&layout_config) {
                    Ok(layout) => Ok(layout),
                    Err(err) if !matches!(layout_config.split_mode, SplitMode::None) => {
                        tracing::warn!(
                            session_id = %session_id,
                            error = %err,
                            "Split layout failed; falling back to a new window"
                        );
                        let fallback_config = LayoutConfig {
                            task_id: &base_task_id,
                            working_dir: &working_dir,
                            editor_cmd: None,
                            agent_cmd: &agent_cmd_inner,
                            log_cmd: None,
                            split_mode: SplitMode::None,
                            focus: layout_config.focus,
                            env: env_vars.clone(),
                        };
                        self.multiplexer.create_task_layout(&fallback_config)
                    }
                    Err(err) => Err(err),
                };

                match layout_result {
                    Ok(layout_handle) => {
                        if is_tmux {
                            best_effort_disable_tmux_window_auto_rename(&layout_handle.window_id);
                            // Keep blank rows visually consistent with rendered rows in agent TUIs.
                            best_effort_set_tmux_window_background(&layout_handle.window_id);
                            best_effort_enable_tmux_window_mouse(&layout_handle.window_id);
                        }
                        let agent_pane = layout_handle
                            .panes
                            .get(&PaneRole::Agent)
                            .cloned()
                            .unwrap_or_else(|| layout_handle.window_id.clone());
                        if is_tmux {
                            let pane_title = format!("ah-task-{}", session_id);
                            best_effort_set_tmux_pane_title(&agent_pane, &pane_title);
                            best_effort_tag_tmux_task_pane(&agent_pane, &base_task_id, &session_id);
                        }
                        window_id = Some(layout_handle.window_id);
                        split_source = Some(agent_pane);
                        tracing::info!("Task launched successfully with ID: {}", session_id);

                        // Now emit WorkspacePrepared event after task is created
                        // This ensures subscribers have a chance to connect before the event is sent
                        if params.record() {
                            let event_senders = self.event_senders.lock().unwrap();
                            if let Some(tx) = event_senders.get(&session_id) {
                                let workspace_event = SessionEvent::WorkspacePrepared {
                                    working_dir: working_dir_for_task.clone(),
                                    working_copy: working_copy_str.clone(),
                                    provider: provider_str.clone(),
                                    ts: chrono::Utc::now(),
                                };
                                // Send the event - if no subscribers yet, it will be buffered
                                let _ = tx.send(workspace_event);
                                tracing::debug!(
                                    "Emitted WorkspacePrepared event for session {}: {:?}",
                                    session_id,
                                    working_dir_for_task
                                );
                            }
                        }

                        launched_task_ids.push(session_id);
                        launched_working_dirs.push(working_dir_for_task.clone());
                    }
                    Err(e) => {
                        // Clean up broadcast channel if it was created
                        if params.record() {
                            let mut event_senders = self.event_senders.lock().unwrap();
                            event_senders.remove(&session_id);
                        }
                        tracing::error!("Task launch failed for {}: {}", session_id, e);
                        errors.push(format!(
                            "Failed to create task layout for {}: {}",
                            session_id, e
                        ));
                    }
                }
                continue;
            }

            let Some(active_window) = window_id.as_ref() else {
                errors.push(format!(
                    "Missing multiplexer window for session {}",
                    session_id
                ));
                if params.record() {
                    let mut event_senders = self.event_senders.lock().unwrap();
                    event_senders.remove(&session_id);
                }
                continue;
            };

            let split_result = self.multiplexer.inner().split_pane(
                Some(active_window),
                split_source.as_ref(),
                split_direction,
                Some(50),
                &CommandOptions {
                    cwd: Some(&working_dir),
                    env: env_slice,
                },
                Some(&agent_cmd_inner),
            );

            match split_result {
                Ok(pane_id) => {
                    if is_tmux {
                        let pane_title = format!("ah-task-{}", session_id);
                        best_effort_set_tmux_pane_title(&pane_id, &pane_title);
                        best_effort_tag_tmux_task_pane(&pane_id, &base_task_id, &session_id);
                        best_effort_set_tmux_window_background(active_window);
                        best_effort_enable_tmux_window_mouse(active_window);
                    }

                    split_source = Some(pane_id);
                    tracing::info!("Task launched successfully with ID: {}", session_id);
                    launched_task_ids.push(session_id);
                }
                Err(e) => {
                    if params.record() {
                        let mut event_senders = self.event_senders.lock().unwrap();
                        event_senders.remove(&session_id);
                    }
                    tracing::error!("Task launch failed for {}: {}", session_id, e);
                    errors.push(format!(
                        "Failed to create task layout for {}: {}",
                        session_id, e
                    ));
                }
            }
        }

        // Return result based on what was launched
        let expected_total_sessions = total_sessions;
        let is_arena_like_launch = expected_total_sessions == 2
            && params.models().len() == 2
            && params.models().iter().all(|model| model.count == 1)
            && params.models()[0].agent.software != params.models()[1].agent.software;

        if launched_task_ids.is_empty() {
            TaskLaunchResult::Failure {
                error: format!("All task launches failed: {}", errors.join("; ")),
            }
        } else if is_arena_like_launch && launched_task_ids.len() != expected_total_sessions {
            let launched = launched_task_ids.join(", ");
            let error_details = if errors.is_empty() {
                String::new()
            } else {
                format!("; errors: {}", errors.join("; "))
            };
            TaskLaunchResult::Failure {
                error: format!(
                    "Arena launch incomplete: started {}/{} session(s) ({}){}",
                    launched_task_ids.len(),
                    expected_total_sessions,
                    launched,
                    error_details
                ),
            }
        } else {
            if !errors.is_empty() {
                tracing::warn!("Some tasks failed to launch: {}", errors.join("; "));
            }
            TaskLaunchResult::Success {
                session_ids: launched_task_ids,
                working_dirs: launched_working_dirs,
            }
        }
    }

    fn launch_commands(&self, params: &TaskLaunchParams) -> Vec<TaskLaunchCommand> {
        let base_task_id = params.task_id().to_string();
        let process_cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let current_dir = match params.starting_point() {
            crate::task_manager::StartingPoint::RepositoryBranch { repository, .. }
            | crate::task_manager::StartingPoint::RepositoryCommit { repository, .. } => {
                let repo_dir = std::path::PathBuf::from(repository);
                if repo_dir.is_dir() {
                    repo_dir
                } else {
                    process_cwd.clone()
                }
            }
            crate::task_manager::StartingPoint::FilesystemSnapshot { .. } => process_cwd.clone(),
        };

        let (_working_copy_mode, snapshot_id) = match params.starting_point() {
            crate::task_manager::StartingPoint::RepositoryBranch { .. } => {
                (*params.working_copy_mode(), None)
            }
            crate::task_manager::StartingPoint::RepositoryCommit { .. } => {
                (crate::WorkingCopyMode::InPlace, None)
            }
            crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } => {
                (crate::WorkingCopyMode::Snapshots, Some(snapshot_id.clone()))
            }
        };

        let task_manager_socket_path = if params.record() {
            Some(self.task_manager_socket_path.to_string_lossy().to_string())
        } else {
            None
        };

        let mut commands = Vec::new();
        let mut global_instance_index = 0;

        for (model_index, model) in params.models().iter().enumerate() {
            for _instance_index in 0..model.count {
                let session_id = if params.models().len() == 1 && model.count == 1 {
                    base_task_id.clone()
                } else if model.count == 1 {
                    format!("{}-{}", base_task_id, model_index)
                } else {
                    format!("{}-{}", base_task_id, global_instance_index)
                };

                global_instance_index += 1;

                let agent_cmd_args = match self.agent_executor.get_agent_command_with_options(
                    params,
                    model,
                    crate::agent_executor::AgentCommandContext {
                        session_id: &session_id,
                        cwd: Some(&current_dir),
                        snapshot_id: snapshot_id.clone(),
                        task_manager_socket_path: task_manager_socket_path.as_deref(),
                        session_socket_path: None,
                    },
                ) {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        tracing::warn!(
                            session_id = %session_id,
                            error = %err,
                            "Failed to build launch command"
                        );
                        continue;
                    }
                };

                let command = agent_cmd_args
                    .iter()
                    .map(|arg| crate::agent_executor::AgentExecutor::shell_escape(arg))
                    .collect::<Vec<_>>()
                    .join(" ");

                commands.push(TaskLaunchCommand {
                    session_id,
                    command,
                });
            }
        }

        commands
    }

    fn task_events_receiver(&self, task_id: &str) -> broadcast::Receiver<SessionEvent> {
        let event_senders = Arc::clone(&self.event_senders);
        let task_id = task_id.to_string();

        tracing::debug!("Getting event receiver for task: {}", task_id);

        // Get the broadcast receiver for this task
        let event_senders_guard = event_senders.lock().unwrap();
        if let Some(sender) = event_senders_guard.get(&task_id) {
            tracing::debug!("Broadcast sender found for task: {}", task_id);
            sender.subscribe()
        } else {
            tracing::debug!("No broadcast sender found for task {}", task_id);
            // Return a receiver that will never receive anything
            // This is a bit of a hack, but broadcast channels don't have a good way to create a "dead" receiver
            let (tx, rx) = broadcast::channel(1);
            drop(tx); // Close the sender immediately
            rx
        }
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        // Get draft tasks from the database
        match self.db_manager.list_drafts().await {
            Ok(draft_records) => {
                let draft_tasks: Vec<TaskInfo> = draft_records
                    .into_iter()
                    .map(|draft| {
                        // Parse models JSON
                        let models = serde_json::from_str::<Vec<ah_domain_types::AgentChoice>>(
                            &draft.models,
                        )
                        .unwrap_or_default();

                        TaskInfo {
                            id: draft.id,
                            title: draft.description,
                            status: "draft".to_string(),
                            repository: draft.repository,
                            branch: draft.branch.unwrap_or_default(),
                            created_at: draft.created_at,
                            models,
                            repository_id: draft.repository_id,
                        }
                    })
                    .collect();

                // For completed tasks, return empty for now (could be extended to get from database)
                (draft_tasks, Vec::<TaskExecution>::new())
            }
            Err(e) => {
                tracing::warn!("Failed to list drafts: {}", e);
                (Vec::new(), Vec::new())
            }
        }
    }

    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[AgentChoice],
    ) -> SaveDraftResult {
        // Convert models to JSON string
        let models_json = match serde_json::to_string(models) {
            Ok(json) => json,
            Err(e) => {
                return SaveDraftResult::Failure {
                    error: format!("Failed to serialize models: {}", e),
                };
            }
        };

        let now = chrono::Utc::now().to_rfc3339();
        let draft_record = DraftRecord {
            id: draft_id.to_string(),
            description: description.to_string(),
            repository: repository.to_string(),
            branch: Some(branch.to_string()),
            models: models_json,
            created_at: now.clone(),
            updated_at: now,
            // repository_id is set separately when a repository is selected from the catalog
            repository_id: None,
        };

        match self.db_manager.save_draft(&draft_record).await {
            Ok(()) => SaveDraftResult::Success,
            Err(e) => SaveDraftResult::Failure {
                error: format!("Failed to save draft: {}", e),
            },
        }
    }

    async fn stop_task(&self, task_id: &str) -> TaskStopResult {
        let sender = {
            let guard = self.recorder_senders.lock().unwrap();
            guard.get(task_id).cloned()
        };

        let Some(sender) = sender else {
            return TaskStopResult::Failure {
                error: format!(
                    "No recorder connection available for task {}; cannot send stop signal",
                    task_id
                ),
            };
        };

        // Send Ctrl+C to interrupt the current answer without terminating the session.
        if let Err(e) = sender.send(TaskManagerMessage::InjectInput(vec![0x03])) {
            return TaskStopResult::Failure {
                error: format!("Failed to send interrupt signal to task {}: {}", task_id, e),
            };
        }

        TaskStopResult::Success
    }

    async fn clear_task(&self, task_id: &str) -> TaskStopResult {
        let sender = {
            let guard = self.recorder_senders.lock().unwrap();
            guard.get(task_id).cloned()
        };

        let Some(sender) = sender else {
            return TaskStopResult::Failure {
                error: format!(
                    "No recorder connection available for task {}; cannot clear session",
                    task_id
                ),
            };
        };

        {
            let mut guard = self.stop_requested_sessions.lock().unwrap();
            guard.insert(task_id.to_string());
        }

        if let Some(sender) = self.event_senders.lock().unwrap().get(task_id) {
            let _ = sender.send(SessionEvent::Status {
                status: TaskState::Stopping,
                ts: Utc::now(),
            });
        }

        if let Err(e) = sender.send(TaskManagerMessage::Signal(15)) {
            let mut guard = self.stop_requested_sessions.lock().unwrap();
            guard.remove(task_id);
            return TaskStopResult::Failure {
                error: format!("Failed to send terminate signal to task {}: {}", task_id, e),
            };
        }

        // Escalate to SIGKILL when the session does not terminate quickly.
        let stop_tracker = Arc::clone(&self.stop_requested_sessions);
        let session_id = task_id.to_string();
        let sender_for_escalation = sender.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let still_requested =
                stop_tracker.lock().ok().is_some_and(|guard| guard.contains(&session_id));
            if !still_requested {
                return;
            }

            let _ = sender_for_escalation.send(TaskManagerMessage::Signal(9));
        });

        TaskStopResult::Success
    }

    fn description(&self) -> &str {
        "Local Task Manager - executes tasks directly on this machine"
    }
}

/// Convert a SessionEvent from the REST API contract to a core SessionEvent
fn convert_api_session_event(
    api_event: ah_rest_api_contract::types::SessionEvent,
) -> Option<SessionEvent> {
    use ah_rest_api_contract::types::SessionEvent as ApiSessionEvent;

    // Convert u64 timestamp to DateTime<Utc)
    let datetime_ts = chrono::DateTime::from_timestamp(api_event.timestamp() as i64, 0)
        .unwrap_or_else(chrono::Utc::now);

    match api_event {
        ApiSessionEvent::Status(event) => {
            let status = match event.status {
                ah_rest_api_contract::SessionStatus::Queued => TaskState::Queued,
                ah_rest_api_contract::SessionStatus::Provisioning => TaskState::Provisioning,
                ah_rest_api_contract::SessionStatus::Running => TaskState::Running,
                ah_rest_api_contract::SessionStatus::Pausing => TaskState::Pausing,
                ah_rest_api_contract::SessionStatus::Paused => TaskState::Paused,
                ah_rest_api_contract::SessionStatus::Resuming => TaskState::Resuming,
                ah_rest_api_contract::SessionStatus::Stopping => TaskState::Stopping,
                ah_rest_api_contract::SessionStatus::Stopped => TaskState::Stopped,
                ah_rest_api_contract::SessionStatus::Completed => TaskState::Completed,
                ah_rest_api_contract::SessionStatus::Failed => TaskState::Failed,
                ah_rest_api_contract::SessionStatus::Cancelled => TaskState::Cancelled,
            };
            Some(SessionEvent::Status {
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Log(event) => {
            let level = match event.level {
                ah_rest_api_contract::SessionLogLevel::Debug => LogLevel::Debug,
                ah_rest_api_contract::SessionLogLevel::Info => LogLevel::Info,
                ah_rest_api_contract::SessionLogLevel::Warn => LogLevel::Warn,
                ah_rest_api_contract::SessionLogLevel::Error => LogLevel::Error,
            };
            let message = String::from_utf8_lossy(&event.message).to_string();
            let tool_execution_id = event
                .tool_execution_id
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes).to_string());
            Some(SessionEvent::Log {
                level,
                message,
                tool_execution_id,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Error(event) => {
            let message = String::from_utf8_lossy(&event.message).to_string();
            Some(SessionEvent::Log {
                level: LogLevel::Error,
                message,
                tool_execution_id: None, // Agent errors don't have tool execution IDs
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Thought(event) => {
            let thought = String::from_utf8_lossy(&event.thought).to_string();
            let reasoning =
                event.reasoning.as_ref().map(|bytes| String::from_utf8_lossy(bytes).to_string());
            Some(SessionEvent::Thought {
                thought,
                reasoning,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::ToolUse(event) => {
            let tool_name = String::from_utf8_lossy(&event.tool_name).to_string();
            let tool_args_str = String::from_utf8_lossy(&event.tool_args).to_string();
            let tool_args = serde_json::from_str(&tool_args_str).unwrap_or(serde_json::Value::Null);
            let tool_execution_id = String::from_utf8_lossy(&event.tool_execution_id).to_string();
            let status = match event.status {
                ah_rest_api_contract::SessionToolStatus::Started => ToolStatus::Started,
                ah_rest_api_contract::SessionToolStatus::Completed => ToolStatus::Completed,
                ah_rest_api_contract::SessionToolStatus::Failed => ToolStatus::Failed,
            };
            Some(SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::ToolResult(event) => {
            let tool_name = String::from_utf8_lossy(&event.tool_name).to_string();
            let tool_output = String::from_utf8_lossy(&event.tool_output).to_string();
            let tool_execution_id = String::from_utf8_lossy(&event.tool_execution_id).to_string();
            let status = match event.status {
                ah_rest_api_contract::SessionToolStatus::Started => ToolStatus::Started,
                ah_rest_api_contract::SessionToolStatus::Completed => ToolStatus::Completed,
                ah_rest_api_contract::SessionToolStatus::Failed => ToolStatus::Failed,
            };
            Some(SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::FileEdit(event) => {
            let file_path = String::from_utf8_lossy(&event.file_path).to_string();
            let description = event
                .description
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes).to_string());
            Some(SessionEvent::FileEdit {
                file_path,
                lines_added: event.lines_added,
                lines_removed: event.lines_removed,
                description,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::FileRead(event) => {
            let file_path = String::from_utf8_lossy(&event.file_path).to_string();
            Some(SessionEvent::FileRead {
                file_path,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Diff(event) => {
            let message = format!("[diff] {}", String::from_utf8_lossy(&event.path));
            let tool_execution_id =
                event.tool_execution_id.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            Some(SessionEvent::Log {
                level: LogLevel::Info,
                message,
                tool_execution_id,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::UserInput(event) => {
            let content = String::from_utf8_lossy(&event.content).to_string();
            let author = event
                .user_name
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).to_string())
                .unwrap_or_else(|| "User".to_string());
            Some(SessionEvent::UserInput {
                author,
                content,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Plan(event) => {
            let entries = event
                .entries
                .iter()
                .map(|e| {
                    let content = String::from_utf8_lossy(&e.content).to_string();
                    // Parse status from bytes - "pending", "in_progress", "completed"
                    let status_str = String::from_utf8_lossy(&e.status).to_lowercase();
                    let status = match status_str.as_str() {
                        "in_progress" => PlanEntryStatus::InProgress,
                        "completed" => PlanEntryStatus::Completed,
                        _ => PlanEntryStatus::Pending,
                    };
                    // Parse priority from bytes - "high", "medium", "low" -> 1, 2, 3
                    let priority_str = String::from_utf8_lossy(&e.priority).to_lowercase();
                    let priority = match priority_str.as_str() {
                        "high" | "1" => Some(1),
                        "medium" | "2" => Some(2),
                        "low" | "3" => Some(3),
                        _ => None,
                    };
                    PlanEntry {
                        content,
                        priority,
                        status,
                    }
                })
                .collect();
            Some(SessionEvent::Plan {
                entries,
                is_update: event.is_update,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::TurnComplete(event) => Some(SessionEvent::TurnComplete {
            stop_reason: String::from_utf8_lossy(&event.stop_reason).to_string(),
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            ts: datetime_ts,
        }),
        ApiSessionEvent::Workspace(event) => {
            // Only convert Ready status to internal WorkspacePrepared event.
            // Provisioning and Error statuses are SSE-only events for client coordination
            // and don't need internal representation.
            match event.status {
                ah_rest_api_contract::types::WorkspaceStatus::Ready => {
                    let working_dir = event
                        .mount_path
                        .as_ref()
                        .map(|b| PathBuf::from(String::from_utf8_lossy(b).to_string()))
                        .unwrap_or_default();
                    let working_copy = event
                        .working_copy_mode
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).to_string())
                        .unwrap_or_default();
                    let provider = event
                        .provider
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).to_string())
                        .unwrap_or_default();
                    Some(SessionEvent::WorkspacePrepared {
                        working_dir,
                        working_copy,
                        provider,
                        ts: datetime_ts,
                    })
                }
                ah_rest_api_contract::types::WorkspaceStatus::Provisioning
                | ah_rest_api_contract::types::WorkspaceStatus::Error => {
                    // These events are primarily for SSE client coordination and
                    // don't need conversion to internal events
                    None
                }
            }
        }
    }
}

impl<M> Drop for GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    fn drop(&mut self) {
        // Stop the accept loop
        {
            let mut accept_loop_running = self.accept_loop_running.lock().unwrap();
            *accept_loop_running = false;
        }

        // Wait for the accept loop to finish (with a timeout)
        if let Some(handle) = self.accept_loop_handle.lock().unwrap().take() {
            // We can't block in drop, so we'll spawn a task to wait for completion
            tokio::spawn(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
            });
        }

        #[cfg(unix)]
        {
            // Clean up the socket file.
            let socket_path = task_manager_socket_path();
            let _ = std::fs::remove_file(&socket_path);
        }
    }
}

/// Type alias for the most common usage: GenericLocalTaskManager with a dynamic multiplexer
pub type LocalTaskManager = GenericLocalTaskManager<Box<dyn Multiplexer + Send + Sync>>;

#[cfg(test)]
mod tests {
    use super::{
        PtyLineExtractor, PtyStatusClassifier, expand_user_shell_template, log_is_user_prompt_line,
        resolve_user_shell,
    };
    use crate::agent_executor::AgentExecutor;
    use crate::task_manager::TaskManager;
    use crate::task_manager_wire::TaskManagerMessage;
    use ah_domain_types::TaskState;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_mux_core::{
        CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
    };
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::SystemTime;
    use tokio::io::AsyncWriteExt;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_core_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");

            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    struct EnvVarGuard {
        key: &'static str,
        original: Option<String>,
    }

    impl EnvVarGuard {
        fn new(key: &'static str, value: Option<&str>) -> Self {
            let original = std::env::var(key).ok();
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = &self.original {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[test]
    fn pty_line_extractor_splits_lines_and_strips_ansi() {
        let mut log = TestLog::new("pty_line_extractor_splits_lines_and_strips_ansi");
        let mut extractor = PtyLineExtractor::default();
        let input = b"\x1b[31mred\x1b[0m one\nplain two\n";
        let lines = extractor.push(input);
        let _ = writeln!(log.file, "input: {:?}", input);
        let _ = writeln!(log.file, "lines: {lines:?}");
        assert_eq!(lines, vec!["red one".to_string(), "plain two".to_string()]);
    }

    #[test]
    fn pty_line_extractor_handles_partial_lines_across_chunks() {
        let mut log = TestLog::new("pty_line_extractor_handles_partial_lines_across_chunks");
        let mut extractor = PtyLineExtractor::default();
        let first = b"hello ";
        let second = b"world\nnext\n";
        let first_lines = extractor.push(first);
        let lines = extractor.push(second);
        let _ = writeln!(log.file, "first: {:?}", first);
        let _ = writeln!(log.file, "first_lines: {first_lines:?}");
        let _ = writeln!(log.file, "second: {:?}", second);
        let _ = writeln!(log.file, "lines: {lines:?}");
        assert!(first_lines.is_empty());
        assert_eq!(lines, vec!["hello world".to_string(), "next".to_string()]);
    }

    #[test]
    fn pty_line_extractor_emits_partial_status_lines_without_newline() {
        let mut log = TestLog::new("pty_line_extractor_emits_partial_status_lines_without_newline");
        let mut extractor = PtyLineExtractor::default();

        let lines = extractor.push(b"? for shortcuts 100% context left");
        let partial = extractor.maybe_partial_status_line();
        let duplicate = extractor.maybe_partial_status_line();

        let _ = writeln!(log.file, "lines: {lines:?}");
        let _ = writeln!(log.file, "partial: {partial:?}");
        let _ = writeln!(log.file, "duplicate: {duplicate:?}");

        assert!(
            lines.is_empty(),
            "status-only partial line should not require newline"
        );
        assert_eq!(
            partial,
            Some("? for shortcuts 100% context left".to_string()),
            "expected first partial status line emission"
        );
        assert_eq!(
            duplicate, None,
            "expected duplicate partial status line to be suppressed"
        );
    }

    #[test]
    fn pty_line_extractor_resets_partial_status_dedup_after_newline_flush() {
        let mut log =
            TestLog::new("pty_line_extractor_resets_partial_status_dedup_after_newline_flush");
        let mut extractor = PtyLineExtractor::default();

        let _ = extractor.push(b"? for shortcuts 100% context left");
        let first_partial = extractor.maybe_partial_status_line();
        let flushed = extractor.push(b"\n");
        let _ = extractor.push(b"? for shortcuts 100% context left");
        let second_partial = extractor.maybe_partial_status_line();

        let _ = writeln!(log.file, "first_partial: {first_partial:?}");
        let _ = writeln!(log.file, "flushed: {flushed:?}");
        let _ = writeln!(log.file, "second_partial: {second_partial:?}");

        assert_eq!(
            first_partial,
            Some("? for shortcuts 100% context left".to_string())
        );
        assert_eq!(
            flushed,
            vec!["? for shortcuts 100% context left".to_string()],
            "newline flush should emit the completed line"
        );
        assert_eq!(
            second_partial,
            Some("? for shortcuts 100% context left".to_string()),
            "after newline flush, the same partial status line should be emit-able again"
        );
    }

    #[test]
    fn expand_user_shell_template_replaces_workspace() {
        let mut log = TestLog::new("expand_user_shell_template_replaces_workspace");
        let workspace = PathBuf::from("workspace with space");
        let expanded = expand_user_shell_template("lazygit {workspace}", &workspace);
        let expected_workspace = AgentExecutor::shell_escape(workspace.to_string_lossy().as_ref());
        let expected = format!("lazygit {}", expected_workspace);
        let _ = writeln!(log.file, "expanded: {expanded}");
        let _ = writeln!(log.file, "expected: {expected}");
        assert_eq!(expanded, expected);
    }

    #[test]
    fn resolve_user_shell_prefers_template() {
        let mut log = TestLog::new("resolve_user_shell_prefers_template");
        let _guard = EnvVarGuard::new("SHELL", Some("/bin/should-not-use"));
        let workspace = PathBuf::from("workspace");
        let resolved = resolve_user_shell(Some("lazygit {workspace}"), &workspace);
        let expected_workspace = AgentExecutor::shell_escape(workspace.to_string_lossy().as_ref());
        let expected = format!("lazygit {}", expected_workspace);
        let _ = writeln!(log.file, "resolved: {resolved}");
        let _ = writeln!(log.file, "expected: {expected}");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn resolve_user_shell_falls_back_to_env() {
        let mut log = TestLog::new("resolve_user_shell_falls_back_to_env");
        let _guard = EnvVarGuard::new("SHELL", Some("/bin/fish"));
        let workspace = PathBuf::from("workspace");
        let resolved = resolve_user_shell(None, &workspace);
        let _ = writeln!(log.file, "resolved: {resolved}");
        assert_eq!(resolved, "/bin/fish");
    }

    #[test]
    fn shell_escape_handles_special_characters() {
        let mut log = TestLog::new("shell_escape_handles_special_characters");

        let simple = AgentExecutor::shell_escape("simple-path");
        let _ = writeln!(log.file, "simple: {simple}");
        assert_eq!(simple, "simple-path");

        let empty = AgentExecutor::shell_escape("");
        let _ = writeln!(log.file, "empty: {empty}");
        assert_eq!(empty, "''");

        let complex_input = "line1\nline2 $HOME 'quote'";
        let complex = AgentExecutor::shell_escape(complex_input);
        let _ = writeln!(log.file, "complex: {complex}");
        assert!(complex.starts_with('\''));
        assert!(complex.ends_with('\''));
        assert!(
            complex.contains("'\\''"),
            "escaped string should include a quote-escape sequence"
        );
    }

    #[test]
    fn launch_commands_render_per_model_agent_and_model() {
        let mut log = TestLog::new("launch_commands_render_per_model_agent_and_model");

        #[derive(Clone)]
        struct DummyMultiplexer;

        impl Multiplexer for DummyMultiplexer {
            fn id(&self) -> &'static str {
                "dummy"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("dummy".to_string())
            }

            fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
                Err(MuxError::NotAvailable("dummy"))
            }

            fn split_pane(
                &self,
                _window: Option<&WindowId>,
                _target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                Err(MuxError::NotAvailable("dummy"))
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Err(MuxError::NotAvailable("dummy"))
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Err(MuxError::NotAvailable("dummy"))
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Err(MuxError::NotAvailable("dummy"))
            }

            fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                Ok(Vec::new())
            }

            fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                Ok(Vec::new())
            }
        }

        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            DummyMultiplexer,
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("arena test".to_string())
            .agents(vec![
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "sonnet".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
            ])
            .agent_type(AgentSoftware::Codex)
            .split_mode(ah_mux_core::SplitMode::None)
            .focus(false)
            .record(false)
            .task_id("arena-test".to_string())
            .build()
            .expect("build params");

        let commands = manager.launch_commands(&params);
        let _ = writeln!(log.file, "commands: {commands:#?}");

        assert_eq!(
            commands.len(),
            2,
            "expected 2 commands, got {}",
            commands.len()
        );

        assert!(
            commands[0].command.contains("--agent codex"),
            "command[0] should use codex agent: {}",
            commands[0].command
        );
        assert!(
            commands[0].command.contains("--model gpt-5"),
            "command[0] should use gpt-5 model: {}",
            commands[0].command
        );

        assert!(
            commands[1].command.contains("--agent claude"),
            "command[1] should use claude agent: {}",
            commands[1].command
        );
        assert!(
            commands[1].command.contains("--model sonnet"),
            "command[1] should use sonnet model: {}",
            commands[1].command
        );
    }

    #[tokio::test]
    async fn tmux_multi_session_launch_uses_dedicated_task_window() {
        let mut log = TestLog::new("tmux_multi_session_launch_uses_dedicated_task_window");
        #[cfg(unix)]
        let (fake_tmux_log, _path_guard, _fake_tmux_dir) = {
            use std::os::unix::fs::PermissionsExt;

            let mut fake_tmux_dir = std::env::temp_dir();
            let timestamp = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid time")
                .as_nanos();
            fake_tmux_dir.push(format!(
                "ah-core-fake-tmux-bg-{}-{}",
                std::process::id(),
                timestamp
            ));
            std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
            let fake_tmux_log = fake_tmux_dir.join("tmux.log");
            let fake_tmux_bin = fake_tmux_dir.join("tmux");
            let fake_tmux_script = format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"{}\"\n",
                fake_tmux_log.display()
            );
            std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
            let mut perms =
                std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");

            let existing_path = std::env::var("PATH").unwrap_or_default();
            let path_with_fake_tmux = format!("{}:{existing_path}", fake_tmux_dir.display());
            let path_guard = EnvVarGuard::new("PATH", Some(&path_with_fake_tmux));

            (fake_tmux_log, path_guard, fake_tmux_dir)
        };

        #[derive(Clone, Default, Debug)]
        struct Calls {
            open_window_titles: Vec<Option<String>>,
            split_dirs: Vec<SplitDirection>,
        }

        #[derive(Clone, Default)]
        struct RecordingMux {
            calls: std::sync::Arc<std::sync::Mutex<Calls>>,
        }

        impl RecordingMux {
            fn calls(&self) -> Calls {
                self.calls.lock().expect("calls lock").clone()
            }
        }

        impl Multiplexer for RecordingMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
                let title = opts.title.map(|t| t.to_string());
                self.calls.lock().expect("calls lock").open_window_titles.push(title);
                Ok("window-1".to_string())
            }

            fn split_pane(
                &self,
                _window: Option<&WindowId>,
                _target: Option<&PaneId>,
                dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                self.calls.lock().expect("calls lock").split_dirs.push(dir);
                Ok("pane-2".to_string())
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                Ok(Vec::new())
            }

            fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                Ok(Vec::new())
            }
        }

        let mux = RecordingMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("arena test".to_string())
            .agents(vec![
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "opus".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.1".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
            ])
            .agent_type(AgentSoftware::Claude)
            .split_mode(ah_mux_core::SplitMode::Vertical)
            .focus(false)
            .record(false)
            .task_id("arena-test".to_string())
            .build()
            .expect("build params");

        let result = manager.launch_task(params).await;
        let calls = mux.calls();
        let _ = writeln!(log.file, "calls: {calls:#?}");
        let _ = writeln!(log.file, "result: {result:?}");

        match result {
            crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                assert_eq!(session_ids.len(), 2);
            }
            crate::task_manager::TaskLaunchResult::Failure { error } => {
                panic!("expected success, got failure: {error}");
            }
        }

        assert_eq!(
            calls.open_window_titles.iter().filter_map(|t| t.as_deref()).collect::<Vec<_>>(),
            vec!["ah-task-arena-test"],
            "multi-session tmux launch should use a dedicated task window"
        );
        assert!(
            !calls
                .open_window_titles
                .iter()
                .flatten()
                .any(|t| t == super::TMUX_TASKS_WINDOW_TITLE),
            "multi-session tmux launch should not use the shared tasks window"
        );
        assert_eq!(
            calls.split_dirs,
            vec![SplitDirection::Vertical],
            "second session should split using the requested direction"
        );

        #[cfg(unix)]
        {
            let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
            let _ = writeln!(log.file, "tmux log:\n{tmux_log}");
            assert!(
                tmux_log.contains("set-window-option -t window-1 window-style bg=colour238"),
                "expected dedicated task window style to be set (tmux log: {})",
                fake_tmux_log.display()
            );
            assert!(
                tmux_log.contains("set-window-option -t window-1 window-active-style bg=colour238"),
                "expected dedicated active window style to be set (tmux log: {})",
                fake_tmux_log.display()
            );
        }
    }

    #[tokio::test]
    async fn tmux_shared_window_splits_by_window_target_to_avoid_stale_panes() {
        let mut log =
            TestLog::new("tmux_shared_window_splits_by_window_target_to_avoid_stale_panes");

        #[derive(Clone, Default, Debug)]
        struct SharedState {
            panes: Vec<String>,
            split_calls: usize,
            open_window_calls: usize,
            split_targets: Vec<String>,
        }

        #[derive(Clone, Default)]
        struct SharedWindowMux {
            state: std::sync::Arc<std::sync::Mutex<SharedState>>,
        }

        impl SharedWindowMux {
            fn snapshot(&self) -> SharedState {
                self.state.lock().expect("state lock").clone()
            }
        }

        impl Multiplexer for SharedWindowMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
                let mut state = self.state.lock().expect("state lock");
                state.open_window_calls += 1;

                // Allow only the initial shared window creation. Any fallback per-task windows
                // should fail so this test catches stale split-source regressions.
                if opts.title == Some(super::TMUX_TASKS_WINDOW_TITLE)
                    && state.open_window_calls == 1
                {
                    state.panes = vec!["sess:1.0".to_string()];
                    Ok("sess:1".to_string())
                } else {
                    Err(MuxError::CommandFailed(
                        "unexpected open-window call".to_string(),
                    ))
                }
            }

            fn split_pane(
                &self,
                window: Option<&WindowId>,
                target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                let mut state = self.state.lock().expect("state lock");
                let target_value = target.cloned().or_else(|| window.cloned()).unwrap_or_default();
                state.split_targets.push(target_value.clone());

                let target_is_valid = target_value == "sess:1"
                    || state.panes.iter().any(|pane| pane == &target_value);
                if !target_is_valid {
                    return Err(MuxError::CommandFailed(format!(
                        "invalid split target: {}",
                        target_value
                    )));
                }

                state.split_calls += 1;
                let new_pane = format!("sess:1.{}", state.split_calls);

                if state.split_calls == 1 {
                    // Simulate the newly created pane closing before the next launch.
                    state.panes = vec!["sess:1.0".to_string()];
                } else {
                    state.panes.push(new_pane.clone());
                }

                Ok(new_pane)
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                let state = self.state.lock().expect("state lock");
                if title_substr == Some(super::TMUX_TASKS_WINDOW_TITLE)
                    && state.open_window_calls > 0
                {
                    Ok(vec!["sess:1".to_string()])
                } else {
                    Ok(Vec::new())
                }
            }

            fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                let state = self.state.lock().expect("state lock");
                Ok(state.panes.clone())
            }
        }

        let mux = SharedWindowMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        for task_id in ["shared-1", "shared-2", "shared-3"] {
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(starting_point.clone())
                .working_copy_mode(crate::WorkingCopyMode::InPlace)
                .description("shared launch test".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.2-codex".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                }])
                .agent_type(AgentSoftware::Codex)
                .split_mode(ah_mux_core::SplitMode::None)
                .focus(false)
                .record(false)
                .task_id(task_id.to_string())
                .build()
                .expect("build params");

            let result = manager.launch_task(params).await;
            let _ = writeln!(log.file, "task {} result: {result:?}", task_id);
            match result {
                crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                    assert_eq!(
                        session_ids.len(),
                        1,
                        "expected one launched session for {}",
                        task_id
                    );
                }
                crate::task_manager::TaskLaunchResult::Failure { error } => {
                    panic!(
                        "expected success for {} but got failure: {}",
                        task_id, error
                    );
                }
            }
        }

        let snapshot = mux.snapshot();
        let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
        assert!(
            snapshot.split_targets.iter().all(|target| target == "sess:1"),
            "expected shared-window splits to target the window id directly"
        );
    }

    #[tokio::test]
    async fn tmux_shared_window_rotates_when_existing_window_is_at_capacity() {
        let mut log =
            TestLog::new("tmux_shared_window_rotates_when_existing_window_is_at_capacity");

        #[derive(Clone, Debug, Default)]
        struct State {
            open_window_titles: Vec<String>,
            split_window_targets: Vec<String>,
            panes_by_window: std::collections::HashMap<String, Vec<String>>,
        }

        #[derive(Clone)]
        struct CapacityAwareSharedMux {
            state: std::sync::Arc<std::sync::Mutex<State>>,
        }

        impl Default for CapacityAwareSharedMux {
            fn default() -> Self {
                let mut panes_by_window = std::collections::HashMap::new();
                panes_by_window.insert(
                    "sess:old".to_string(),
                    (0..super::TMUX_SHARED_TASKS_MAX_PANES)
                        .map(|idx| format!("sess:old.{idx}"))
                        .collect(),
                );
                Self {
                    state: std::sync::Arc::new(std::sync::Mutex::new(State {
                        open_window_titles: Vec::new(),
                        split_window_targets: Vec::new(),
                        panes_by_window,
                    })),
                }
            }
        }

        impl CapacityAwareSharedMux {
            fn snapshot(&self) -> State {
                self.state.lock().expect("state lock").clone()
            }
        }

        impl Multiplexer for CapacityAwareSharedMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
                if opts.title != Some(super::TMUX_TASKS_WINDOW_TITLE) {
                    return Err(MuxError::CommandFailed(
                        "unexpected non-shared window open".to_string(),
                    ));
                }

                let mut state = self.state.lock().expect("state lock");
                state.open_window_titles.push(opts.title.unwrap_or_default().to_string());
                state
                    .panes_by_window
                    .entry("sess:new".to_string())
                    .or_insert_with(|| vec!["sess:new.0".to_string()]);
                Ok("sess:new".to_string())
            }

            fn split_pane(
                &self,
                window: Option<&WindowId>,
                _target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                let mut state = self.state.lock().expect("state lock");
                let window_id = window.cloned().unwrap_or_default();
                state.split_window_targets.push(window_id.clone());
                let panes = state.panes_by_window.entry(window_id.clone()).or_default();
                let new_pane = format!("{}.{}", window_id, panes.len());
                panes.push(new_pane.clone());
                Ok(new_pane)
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                if title_substr != Some(super::TMUX_TASKS_WINDOW_TITLE) {
                    return Ok(Vec::new());
                }

                let state = self.state.lock().expect("state lock");
                let mut windows = vec!["sess:old".to_string()];
                if state.panes_by_window.contains_key("sess:new") {
                    windows.push("sess:new".to_string());
                }
                Ok(windows)
            }

            fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                let state = self.state.lock().expect("state lock");
                Ok(state.panes_by_window.get(window).cloned().unwrap_or_default())
            }
        }

        let mux = CapacityAwareSharedMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        for task_id in ["rotate-1", "rotate-2"] {
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(starting_point.clone())
                .working_copy_mode(crate::WorkingCopyMode::InPlace)
                .description("shared rotation test".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.2-codex".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                }])
                .agent_type(AgentSoftware::Codex)
                .split_mode(ah_mux_core::SplitMode::None)
                .focus(false)
                .record(false)
                .task_id(task_id.to_string())
                .build()
                .expect("build params");

            let result = manager.launch_task(params).await;
            let _ = writeln!(log.file, "task {} result: {result:?}", task_id);
            match result {
                crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                    assert_eq!(
                        session_ids.len(),
                        1,
                        "expected one launched session for {}",
                        task_id
                    );
                }
                crate::task_manager::TaskLaunchResult::Failure { error } => {
                    panic!(
                        "expected success for {} but got failure: {}",
                        task_id, error
                    );
                }
            }
        }

        let snapshot = mux.snapshot();
        let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
        assert_eq!(
            snapshot.open_window_titles,
            vec![super::TMUX_TASKS_WINDOW_TITLE.to_string()],
            "launch should create one fresh shared window when the old one is full"
        );
        assert_eq!(
            snapshot.split_window_targets,
            vec!["sess:new".to_string()],
            "follow-up launch should split only the fresh shared window"
        );
        assert!(
            snapshot.split_window_targets.iter().all(|window| window != "sess:old"),
            "full shared window should never be split again"
        );
    }

    #[tokio::test]
    async fn tmux_single_launch_succeeds_after_arena_launch() {
        let mut log = TestLog::new("tmux_single_launch_succeeds_after_arena_launch");

        #[derive(Clone, Debug, Default)]
        struct State {
            next_window: usize,
            open_window_titles: Vec<String>,
            split_targets: Vec<String>,
            panes_by_window: std::collections::HashMap<String, Vec<String>>,
            window_titles: std::collections::HashMap<String, String>,
        }

        #[derive(Clone, Default)]
        struct SequenceMux {
            state: std::sync::Arc<std::sync::Mutex<State>>,
        }

        impl SequenceMux {
            fn snapshot(&self) -> State {
                self.state.lock().expect("state lock").clone()
            }
        }

        impl Multiplexer for SequenceMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
                let mut state = self.state.lock().expect("state lock");
                state.next_window += 1;
                let window_id = format!("sess:{}", state.next_window);
                let title = opts.title.unwrap_or("").to_string();
                state.open_window_titles.push(title.clone());
                state.window_titles.insert(window_id.clone(), title);
                state
                    .panes_by_window
                    .insert(window_id.clone(), vec![format!("{}.0", window_id)]);
                Ok(window_id)
            }

            fn split_pane(
                &self,
                window: Option<&WindowId>,
                target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                let mut state = self.state.lock().expect("state lock");

                let target_spec = target
                    .cloned()
                    .or_else(|| window.cloned())
                    .ok_or_else(|| MuxError::CommandFailed("missing split target".to_string()))?;
                state.split_targets.push(target_spec.clone());

                let window_id = target_spec
                    .split_once('.')
                    .map(|(left, _)| left.to_string())
                    .unwrap_or(target_spec.clone());

                let panes = state.panes_by_window.get_mut(&window_id).ok_or_else(|| {
                    MuxError::CommandFailed(format!("unknown window: {}", window_id))
                })?;

                if target_spec.contains('.') && !panes.iter().any(|pane| pane == &target_spec) {
                    return Err(MuxError::CommandFailed(format!(
                        "unknown target pane: {}",
                        target_spec
                    )));
                }

                let new_pane = format!("{}.{}", window_id, panes.len());
                panes.push(new_pane.clone());
                Ok(new_pane)
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                let state = self.state.lock().expect("state lock");
                let mut windows = state
                    .window_titles
                    .iter()
                    .filter_map(|(window_id, title)| match title_substr {
                        Some(substr) if !title.contains(substr) => None,
                        _ => Some(window_id.clone()),
                    })
                    .collect::<Vec<_>>();
                windows.sort();
                Ok(windows)
            }

            fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                let window_id = window
                    .split_once('.')
                    .map(|(left, _)| left.to_string())
                    .unwrap_or_else(|| window.clone());
                let state = self.state.lock().expect("state lock");
                Ok(state.panes_by_window.get(&window_id).cloned().unwrap_or_default())
            }
        }

        let mux = SequenceMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        // Step 1: arena launch succeeds (dedicated task window, two sessions).
        let arena_params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point.clone())
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("arena sequence".to_string())
            .agents(vec![
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.2-codex".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "opus".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
            ])
            .agent_type(AgentSoftware::Codex)
            .split_mode(ah_mux_core::SplitMode::Vertical)
            .focus(false)
            .record(false)
            .task_id("arena-sequence".to_string())
            .build()
            .expect("build arena params");

        let arena_result = manager.launch_task(arena_params).await;
        let _ = writeln!(log.file, "arena_result: {arena_result:?}");
        match arena_result {
            crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                assert_eq!(
                    session_ids.len(),
                    2,
                    "arena launch should start two sessions"
                );
            }
            crate::task_manager::TaskLaunchResult::Failure { error } => {
                panic!("expected arena launch success, got failure: {}", error);
            }
        }

        // Step 2: a normal single-agent launch also succeeds afterward (shared ah-tasks window).
        let single_params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("single after arena".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .split_mode(ah_mux_core::SplitMode::None)
            .focus(false)
            .record(false)
            .task_id("single-after-arena".to_string())
            .build()
            .expect("build single params");

        let single_result = manager.launch_task(single_params).await;
        let _ = writeln!(log.file, "single_result: {single_result:?}");
        match single_result {
            crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                assert_eq!(
                    session_ids.len(),
                    1,
                    "single launch after arena should start one session"
                );
            }
            crate::task_manager::TaskLaunchResult::Failure { error } => {
                panic!(
                    "expected single launch success after arena, got failure: {}",
                    error
                );
            }
        }

        let snapshot = mux.snapshot();
        let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
        assert!(
            snapshot
                .open_window_titles
                .iter()
                .any(|title| title == super::TMUX_TASKS_WINDOW_TITLE),
            "single launch after arena should create or reuse the shared ah-tasks window"
        );
    }

    #[tokio::test]
    async fn tmux_repeated_single_launches_succeed_without_arena() {
        let mut log = TestLog::new("tmux_repeated_single_launches_succeed_without_arena");
        #[cfg(unix)]
        let (fake_tmux_log, _path_guard, _fake_tmux_dir) = {
            use std::os::unix::fs::PermissionsExt;

            let mut fake_tmux_dir = std::env::temp_dir();
            let timestamp = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid time")
                .as_nanos();
            fake_tmux_dir.push(format!(
                "ah-core-fake-tmux-repeat-{}-{}",
                std::process::id(),
                timestamp
            ));
            std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
            let fake_tmux_log = fake_tmux_dir.join("tmux.log");
            let fake_tmux_bin = fake_tmux_dir.join("tmux");
            let fake_tmux_script = format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"{}\"\n",
                fake_tmux_log.display()
            );
            std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
            let mut perms =
                std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");

            let existing_path = std::env::var("PATH").unwrap_or_default();
            let path_with_fake_tmux = format!("{}:{existing_path}", fake_tmux_dir.display());
            let path_guard = EnvVarGuard::new("PATH", Some(&path_with_fake_tmux));

            (fake_tmux_log, path_guard, fake_tmux_dir)
        };

        #[derive(Clone, Debug, Default)]
        struct State {
            next_window: usize,
            open_window_titles: Vec<String>,
            split_targets: Vec<String>,
            panes_by_window: std::collections::HashMap<String, Vec<String>>,
            window_titles: std::collections::HashMap<String, String>,
        }

        #[derive(Clone, Default)]
        struct RepeatMux {
            state: std::sync::Arc<std::sync::Mutex<State>>,
        }

        impl RepeatMux {
            fn snapshot(&self) -> State {
                self.state.lock().expect("state lock").clone()
            }
        }

        impl Multiplexer for RepeatMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
                let mut state = self.state.lock().expect("state lock");
                state.next_window += 1;
                let window_id = format!("sess:{}", state.next_window);
                let title = opts.title.unwrap_or("").to_string();
                state.open_window_titles.push(title.clone());
                state.window_titles.insert(window_id.clone(), title);
                state
                    .panes_by_window
                    .insert(window_id.clone(), vec![format!("{}.0", window_id)]);
                Ok(window_id)
            }

            fn split_pane(
                &self,
                window: Option<&WindowId>,
                target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                let mut state = self.state.lock().expect("state lock");
                let target_spec = target
                    .cloned()
                    .or_else(|| window.cloned())
                    .ok_or_else(|| MuxError::CommandFailed("missing split target".to_string()))?;
                state.split_targets.push(target_spec.clone());

                let window_id = target_spec
                    .split_once('.')
                    .map(|(left, _)| left.to_string())
                    .unwrap_or(target_spec.clone());
                let panes = state.panes_by_window.get_mut(&window_id).ok_or_else(|| {
                    MuxError::CommandFailed(format!("unknown window: {}", window_id))
                })?;

                let new_pane = format!("{}.{}", window_id, panes.len());
                panes.push(new_pane.clone());
                Ok(new_pane)
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                let state = self.state.lock().expect("state lock");
                let mut windows = state
                    .window_titles
                    .iter()
                    .filter_map(|(window_id, title)| match title_substr {
                        Some(substr) if !title.contains(substr) => None,
                        _ => Some(window_id.clone()),
                    })
                    .collect::<Vec<_>>();
                windows.sort();
                Ok(windows)
            }

            fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                let window_id = window
                    .split_once('.')
                    .map(|(left, _)| left.to_string())
                    .unwrap_or_else(|| window.clone());
                let state = self.state.lock().expect("state lock");
                Ok(state.panes_by_window.get(&window_id).cloned().unwrap_or_default())
            }
        }

        let mux = RepeatMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        for index in 0..6 {
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(starting_point.clone())
                .working_copy_mode(crate::WorkingCopyMode::InPlace)
                .description(format!("single launch {}", index))
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.2-codex".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                }])
                .agent_type(AgentSoftware::Codex)
                .split_mode(ah_mux_core::SplitMode::None)
                .focus(false)
                .record(false)
                .task_id(format!("single-seq-{}", index))
                .build()
                .expect("build single params");

            let result = manager.launch_task(params).await;
            let _ = writeln!(log.file, "launch[{index}] -> {result:?}");
            match result {
                crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                    assert_eq!(
                        session_ids.len(),
                        1,
                        "single launch should produce one session"
                    );
                }
                crate::task_manager::TaskLaunchResult::Failure { error } => {
                    panic!("repeated single launch {index} failed unexpectedly: {error}");
                }
            }
        }

        let snapshot = mux.snapshot();
        let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
        assert!(
            snapshot
                .open_window_titles
                .iter()
                .any(|title| title == super::TMUX_TASKS_WINDOW_TITLE),
            "repeated single launches should create/reuse the shared ah-tasks window"
        );
        assert!(
            snapshot.split_targets.iter().all(|target| !target.contains('.')),
            "single launches should split by window target (not pane target) to avoid stale-pane every-second failures"
        );

        #[cfg(unix)]
        {
            let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
            let _ = writeln!(log.file, "tmux log:\n{tmux_log}");
            assert!(
                tmux_log.contains("set-window-option -t sess:1 window-style bg=colour238"),
                "expected shared task window style to be set (tmux log: {})",
                fake_tmux_log.display()
            );
            assert!(
                tmux_log.contains("set-window-option -t sess:1 window-active-style bg=colour238"),
                "expected shared task active style to be set (tmux log: {})",
                fake_tmux_log.display()
            );
        }
    }

    #[tokio::test]
    async fn arena_like_launch_fails_when_second_session_does_not_start() {
        let mut log = TestLog::new("arena_like_launch_fails_when_second_session_does_not_start");

        #[derive(Clone, Default)]
        struct FailingSplitMux;

        impl Multiplexer for FailingSplitMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
                Ok("window-1".to_string())
            }

            fn split_pane(
                &self,
                _window: Option<&WindowId>,
                _target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                _opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                Err(MuxError::CommandFailed("split failed".to_string()))
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                Ok(Vec::new())
            }

            fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                Ok(Vec::new())
            }
        }

        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            FailingSplitMux,
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("arena test".to_string())
            .agents(vec![
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "opus".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.1".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
            ])
            .agent_type(AgentSoftware::Claude)
            .split_mode(ah_mux_core::SplitMode::Vertical)
            .focus(false)
            .record(false)
            .task_id("arena-test".to_string())
            .build()
            .expect("build params");

        let result = manager.launch_task(params).await;
        let _ = writeln!(log.file, "result: {result:?}");

        match result {
            crate::task_manager::TaskLaunchResult::Success { session_ids } => {
                panic!("expected failure, got success: {session_ids:?}");
            }
            crate::task_manager::TaskLaunchResult::Failure { error } => {
                let _ = writeln!(log.file, "error: {error}");
                assert!(
                    error.contains("Arena launch incomplete"),
                    "unexpected failure message: {error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn tmux_launch_injects_selected_env_vars_into_panes() {
        let mut log = TestLog::new("tmux_launch_injects_selected_env_vars_into_panes");

        let _openai_key = EnvVarGuard::new("OPENAI_API_KEY", Some("sk-test"));
        let _ssh_sock = EnvVarGuard::new("SSH_AUTH_SOCK", Some("/tmp/ssh-agent.sock"));
        let _ah_var = EnvVarGuard::new("AH_TEST_ENV", Some("ah-test-value"));
        let _home = EnvVarGuard::new("HOME", Some("/tmp/ah-test-home"));
        let _xdg_config = EnvVarGuard::new("XDG_CONFIG_HOME", Some("/tmp/ah-test-config"));
        let _claude_var = EnvVarGuard::new("CLAUDE_TEST_ENV", Some("claude-test-value"));
        let _dbus = EnvVarGuard::new(
            "DBUS_SESSION_BUS_ADDRESS",
            Some("unix:path=/tmp/ah-test-dbus"),
        );
        let _display = EnvVarGuard::new("DISPLAY", Some(":77"));

        type CapturedEnvCell = std::sync::Arc<std::sync::Mutex<Option<Vec<(String, String)>>>>;

        #[derive(Clone, Default)]
        struct CapturedEnv {
            window_env: CapturedEnvCell,
            split_env: CapturedEnvCell,
        }

        #[derive(Clone, Default)]
        struct EnvCaptureMux {
            captured: CapturedEnv,
        }

        impl EnvCaptureMux {
            fn captured(&self) -> CapturedEnv {
                self.captured.clone()
            }
        }

        impl Multiplexer for EnvCaptureMux {
            fn id(&self) -> &'static str {
                "tmux"
            }

            fn is_available(&self) -> bool {
                true
            }

            fn version(&self) -> Option<String> {
                Some("tmux-test".to_string())
            }

            fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
                let snapshot = opts.env.map(|env| {
                    env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
                });
                *self.captured.window_env.lock().expect("window_env lock") = snapshot;
                Ok("window-1".to_string())
            }

            fn split_pane(
                &self,
                _window: Option<&WindowId>,
                _target: Option<&PaneId>,
                _dir: SplitDirection,
                _percent: Option<u8>,
                opts: &CommandOptions,
                _initial_cmd: Option<&str>,
            ) -> Result<PaneId, MuxError> {
                let snapshot = opts.env.map(|env| {
                    env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
                });
                *self.captured.split_env.lock().expect("split_env lock") = snapshot;
                Ok("pane-2".to_string())
            }

            fn run_command(
                &self,
                _pane: &PaneId,
                _cmd: &str,
                _opts: &CommandOptions,
            ) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
                Ok(())
            }

            fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
                Ok(())
            }

            fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
                Ok(Vec::new())
            }

            fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
                Ok(Vec::new())
            }
        }

        let mux = EnvCaptureMux::default();
        let captured = mux.captured();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux,
            None,
        )
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("env inject test".to_string())
            .agents(vec![
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "opus".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5.1".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                },
            ])
            .agent_type(AgentSoftware::Claude)
            .split_mode(ah_mux_core::SplitMode::Vertical)
            .focus(false)
            .record(false)
            .task_id("env-inject-test".to_string())
            .build()
            .expect("build params");

        let result = manager.launch_task(params).await;
        let window_env = captured.window_env.lock().expect("window_env lock").clone();
        let split_env = captured.split_env.lock().expect("split_env lock").clone();
        let _ = writeln!(log.file, "result: {result:?}");
        let _ = writeln!(log.file, "window_env: {window_env:?}");
        let _ = writeln!(log.file, "split_env: {split_env:?}");

        let contains = |env: &[(String, String)], key: &str| env.iter().any(|(k, _)| k == key);

        let window_env = window_env.expect("window env should be set");
        let split_env = split_env.expect("split env should be set");
        assert!(
            contains(&window_env, "OPENAI_API_KEY"),
            "window env missing OPENAI_API_KEY"
        );
        assert!(
            contains(&split_env, "OPENAI_API_KEY"),
            "split env missing OPENAI_API_KEY"
        );
        assert!(
            contains(&window_env, "SSH_AUTH_SOCK"),
            "window env missing SSH_AUTH_SOCK"
        );
        assert!(
            contains(&split_env, "SSH_AUTH_SOCK"),
            "split env missing SSH_AUTH_SOCK"
        );
        assert!(
            contains(&window_env, "AH_TEST_ENV"),
            "window env missing AH_TEST_ENV"
        );
        assert!(
            contains(&split_env, "AH_TEST_ENV"),
            "split env missing AH_TEST_ENV"
        );
        assert!(contains(&window_env, "HOME"), "window env missing HOME");
        assert!(contains(&split_env, "HOME"), "split env missing HOME");
        assert!(
            contains(&window_env, "XDG_CONFIG_HOME"),
            "window env missing XDG_CONFIG_HOME"
        );
        assert!(
            contains(&split_env, "XDG_CONFIG_HOME"),
            "split env missing XDG_CONFIG_HOME"
        );
        assert!(
            contains(&window_env, "CLAUDE_TEST_ENV"),
            "window env missing CLAUDE_TEST_ENV"
        );
        assert!(
            contains(&split_env, "CLAUDE_TEST_ENV"),
            "split env missing CLAUDE_TEST_ENV"
        );
        assert!(
            contains(&window_env, "DBUS_SESSION_BUS_ADDRESS"),
            "window env missing DBUS_SESSION_BUS_ADDRESS"
        );
        assert!(
            contains(&split_env, "DBUS_SESSION_BUS_ADDRESS"),
            "split env missing DBUS_SESSION_BUS_ADDRESS"
        );
        assert!(
            contains(&window_env, "DISPLAY"),
            "window env missing DISPLAY"
        );
        assert!(contains(&split_env, "DISPLAY"), "split env missing DISPLAY");
    }

    #[test]
    fn prefer_user_bin_dirs_in_path_promotes_local_bin() {
        let mut log = TestLog::new("prefer_user_bin_dirs_in_path_promotes_local_bin");

        let mut home = std::env::temp_dir();
        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        home.push(format!(
            "ah-core-test-home-{}-{}",
            std::process::id(),
            timestamp.as_nanos()
        ));
        std::fs::create_dir_all(home.join(".local").join("bin")).expect("create local bin");

        let _home_guard = EnvVarGuard::new("HOME", home.to_str());

        let preferred = home.join(".local").join("bin");
        let original = format!(
            "/nix/store/some/bin:/usr/bin:{}",
            preferred.to_string_lossy()
        );

        let rewritten = super::prefer_user_bin_dirs_in_path(&original);
        let _ = writeln!(log.file, "original: {original}");
        let _ = writeln!(log.file, "rewritten: {rewritten}");

        let preferred_str = preferred.to_string_lossy().to_string();
        assert!(
            rewritten.starts_with(&format!("{preferred_str}:")),
            "expected preferred dir to be first in PATH"
        );
        assert_eq!(
            rewritten.matches(&preferred_str).count(),
            1,
            "expected preferred dir to appear once"
        );
    }

    #[derive(Clone, Default)]
    struct NoopMux;

    impl Multiplexer for NoopMux {
        fn id(&self) -> &'static str {
            "noop"
        }

        fn is_available(&self) -> bool {
            true
        }

        fn version(&self) -> Option<String> {
            Some("noop".to_string())
        }

        fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
            Ok("noop-window".to_string())
        }

        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            Ok("noop-pane".to_string())
        }

        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }

        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }

        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }

        fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }

        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn recorder_exit_status_marks_session_completed() {
        let mut log = TestLog::new("recorder_exit_status_marks_session_completed");

        let (server, mut client) = tokio::net::UnixStream::pair().expect("unix pair");

        let session_id = "test-session-1".to_string();
        let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let stop_requested = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));

        let handler = tokio::spawn(
            super::GenericLocalTaskManager::<NoopMux>::handle_recorder_connection(
                server,
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::clone(&recorder_senders),
                std::sync::Arc::clone(&stop_requested),
            ),
        );

        client
            .write_all(&(session_id.len() as u32).to_le_bytes())
            .await
            .expect("write len");
        client.write_all(session_id.as_bytes()).await.expect("write id");
        client
            .write_all(&TaskManagerMessage::ExitStatus(0).to_length_prefixed_bytes())
            .await
            .expect("write exit status");
        drop(client);

        let mut final_state = None;
        for _ in 0..4 {
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("timeout waiting for event")
                .expect("recv event");
            let _ = writeln!(log.file, "event: {event:?}");
            if let crate::task_manager::SessionEvent::Status { status, .. } = event {
                final_state = Some(status);
                break;
            }
        }

        assert_eq!(final_state, Some(ah_domain_types::TaskState::Completed));

        handler.await.expect("handler join");
    }

    #[tokio::test]
    async fn stop_requested_exit_maps_to_cancelled() {
        let mut log = TestLog::new("stop_requested_exit_maps_to_cancelled");

        let (server, mut client) = tokio::net::UnixStream::pair().expect("unix pair");

        let session_id = "test-session-2".to_string();
        let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let stop_requested =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::from([
                session_id.clone(),
            ])));

        let handler = tokio::spawn(
            super::GenericLocalTaskManager::<NoopMux>::handle_recorder_connection(
                server,
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::clone(&recorder_senders),
                std::sync::Arc::clone(&stop_requested),
            ),
        );

        client
            .write_all(&(session_id.len() as u32).to_le_bytes())
            .await
            .expect("write len");
        client.write_all(session_id.as_bytes()).await.expect("write id");
        client
            .write_all(&TaskManagerMessage::ExitStatus(137).to_length_prefixed_bytes())
            .await
            .expect("write exit status");
        drop(client);

        let mut final_state = None;
        for _ in 0..4 {
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("timeout waiting for event")
                .expect("recv event");
            let _ = writeln!(log.file, "event: {event:?}");
            if let crate::task_manager::SessionEvent::Status { status, .. } = event {
                final_state = Some(status);
                break;
            }
        }

        assert_eq!(final_state, Some(ah_domain_types::TaskState::Cancelled));

        handler.await.expect("handler join");

        let still_tracked =
            stop_requested.lock().map(|guard| guard.contains(&session_id)).unwrap_or(true);
        assert!(!still_tracked, "stop_requested_sessions should be cleared");
    }

    #[tokio::test]
    async fn stop_task_sends_interrupt_only() {
        let mut log = TestLog::new("stop_task_sends_interrupt_only");

        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            NoopMux::default(),
            None,
        )
        .expect("create local task manager");

        let session_id = "interrupt-only-session".to_string();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        manager
            .recorder_senders
            .lock()
            .expect("recorder_senders lock")
            .insert(session_id.clone(), sender);

        let result = manager.stop_task(&session_id).await;
        assert!(
            matches!(result, crate::task_manager::TaskStopResult::Success),
            "expected successful interrupt request"
        );

        let first = tokio::time::timeout(std::time::Duration::from_secs(1), receiver.recv())
            .await
            .expect("interrupt message timeout")
            .expect("interrupt message missing");
        let _ = writeln!(log.file, "first control message: {first:?}");
        assert_eq!(
            first,
            TaskManagerMessage::InjectInput(vec![0x03]),
            "stop should send Ctrl+C interrupt only"
        );

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(600), receiver.recv())
                .await
                .is_err(),
            "stop should not escalate to kill signals"
        );
    }

    #[tokio::test]
    async fn clear_task_sends_terminate_then_kill() {
        let mut log = TestLog::new("clear_task_sends_terminate_then_kill");

        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            NoopMux::default(),
            None,
        )
        .expect("create local task manager");

        let session_id = "clear-session".to_string();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        manager
            .recorder_senders
            .lock()
            .expect("recorder_senders lock")
            .insert(session_id.clone(), sender);

        let result = manager.clear_task(&session_id).await;
        assert!(
            matches!(result, crate::task_manager::TaskStopResult::Success),
            "expected successful clear request"
        );

        let first = tokio::time::timeout(std::time::Duration::from_secs(1), receiver.recv())
            .await
            .expect("terminate message timeout")
            .expect("terminate message missing");
        let _ = writeln!(log.file, "first control message: {first:?}");
        assert_eq!(
            first,
            TaskManagerMessage::Signal(15),
            "clear should start with SIGTERM"
        );

        let second = tokio::time::timeout(std::time::Duration::from_secs(3), receiver.recv())
            .await
            .expect("kill escalation timeout")
            .expect("kill escalation missing");
        let _ = writeln!(log.file, "second control message: {second:?}");
        assert_eq!(
            second,
            TaskManagerMessage::Signal(9),
            "clear should escalate to SIGKILL"
        );
    }

    #[test]
    #[cfg(unix)]
    fn tmux_mouse_enable_uses_session_for_mouse_and_window_for_history() {
        use std::os::unix::fs::PermissionsExt;

        let mut log =
            TestLog::new("tmux_mouse_enable_uses_session_for_mouse_and_window_for_history");
        let mut fake_tmux_dir = std::env::temp_dir();
        let timestamp = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid time")
            .as_nanos();
        fake_tmux_dir.push(format!(
            "ah-core-fake-tmux-{}-{}",
            std::process::id(),
            timestamp
        ));
        std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
        let fake_tmux_log = fake_tmux_dir.join("tmux.log");
        let fake_tmux_bin = fake_tmux_dir.join("tmux");
        let fake_tmux_script = format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"{}\"\n",
            fake_tmux_log.display()
        );
        std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
        let mut perms =
            std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");

        let existing_path = std::env::var("PATH").unwrap_or_default();
        let path_with_fake_tmux = format!("{}:{existing_path}", fake_tmux_dir.display());
        let _path_guard = EnvVarGuard::new("PATH", Some(&path_with_fake_tmux));

        super::best_effort_enable_tmux_window_mouse("sess:4");

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let _ = writeln!(log.file, "tmux log:\n{tmux_log}");
        assert!(
            tmux_log.contains("set-option -t sess mouse on"),
            "expected session-target mouse enable command, got:\n{}",
            tmux_log
        );
        assert!(
            tmux_log.contains("set-window-option -t sess:4 history-limit 200000"),
            "expected window-target history-limit command, got:\n{}",
            tmux_log
        );
        assert!(
            !tmux_log.contains("set-option -t sess:4 mouse on"),
            "window target should not be used for mouse option, got:\n{}",
            tmux_log
        );
        assert!(
            !tmux_log.contains("set-option -t sess history-limit"),
            "session target should not be used for history-limit option, got:\n{}",
            tmux_log
        );
    }

    #[tokio::test]
    async fn recorder_disconnect_marks_session_failed() {
        let mut log = TestLog::new("recorder_disconnect_marks_session_failed");

        let (server, mut client) = tokio::net::UnixStream::pair().expect("unix pair");

        let session_id = "test-session-3".to_string();
        let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let stop_requested = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));

        let handler = tokio::spawn(
            super::GenericLocalTaskManager::<NoopMux>::handle_recorder_connection(
                server,
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::clone(&recorder_senders),
                std::sync::Arc::clone(&stop_requested),
            ),
        );

        client
            .write_all(&(session_id.len() as u32).to_le_bytes())
            .await
            .expect("write len");
        client.write_all(session_id.as_bytes()).await.expect("write id");
        drop(client);

        let mut final_state = None;
        for _ in 0..4 {
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("timeout waiting for event")
                .expect("recv event");
            let _ = writeln!(log.file, "event: {event:?}");
            if let crate::task_manager::SessionEvent::Status { status, .. } = event {
                final_state = Some(status);
                break;
            }
        }

        assert_eq!(final_state, Some(ah_domain_types::TaskState::Failed));

        handler.await.expect("handler join");
    }

    // ── PtyStatusClassifier tests ───────────────────────────────────────────
    //
    // These tests verify that PTY log lines are correctly classified as
    // idle/active state transitions. They were originally tested at the TUI
    // layer via event_processing_tests.rs but belong here now that the
    // classification logic lives in the local task manager.

    #[test]
    fn pty_classifier_login_prompt_marks_paused() {
        let mut log = TestLog::new("pty_classifier_login_prompt_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let result =
            classifier.classify_line("API Error: 401 OAuth token has expired. Please run /login");
        let _ = writeln!(log.file, "result: {result:?}");
        assert_eq!(
            result,
            Some(TaskState::Paused),
            "OAuth login prompt should transition to Paused"
        );
    }

    #[test]
    fn pty_classifier_codex_login_prompt_marks_paused() {
        let mut log = TestLog::new("pty_classifier_codex_login_prompt_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let result =
            classifier.classify_line("Authentication required. Run codex login to continue.");
        let _ = writeln!(log.file, "result: {result:?}");
        assert_eq!(
            result,
            Some(TaskState::Paused),
            "Codex login prompt should transition to Paused"
        );
    }

    #[test]
    fn pty_classifier_waiting_for_reprompt_marks_paused() {
        let mut log = TestLog::new("pty_classifier_waiting_for_reprompt_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let result = classifier.classify_line("Task paused: waiting for reprompt from user.");
        let _ = writeln!(log.file, "result: {result:?}");
        assert_eq!(
            result,
            Some(TaskState::Paused),
            "waiting for reprompt should transition to Paused"
        );
    }

    #[test]
    fn pty_classifier_answer_then_shortcuts_marks_paused() {
        let mut log = TestLog::new("pty_classifier_answer_then_shortcuts_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Line 1: assistant answer (bullet-prefixed)
        let r1 = classifier.classify_line("• Hi. How can I help?");
        let _ = writeln!(log.file, "answer line: {r1:?}");
        assert_eq!(r1, None, "answer line alone should not trigger transition");

        // Line 2: idle prompt with shortcuts hint
        let r2 = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "shortcuts line: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "shortcuts hint after answer should transition to Paused"
        );
    }

    #[test]
    fn pty_classifier_merged_working_and_shortcuts_after_answer_marks_paused() {
        let mut log =
            TestLog::new("pty_classifier_merged_working_and_shortcuts_after_answer_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Line 1: assistant answer
        let r1 = classifier.classify_line("• The user asked for another pass.");
        let _ = writeln!(log.file, "answer: {r1:?}");

        // Line 2: merged working + shortcuts (stale spinner merged with prompt hint)
        let r2 = classifier.classify_line(
            "•Working(0s • esc to interrupt)›Write tests for @filename? for shortcuts 96% context left",
        );
        let _ = writeln!(log.file, "merged: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "merged working+shortcuts after answer should mark completion"
        );
    }

    #[test]
    fn pty_classifier_shortcuts_without_answer_context_stays_running() {
        let mut log = TestLog::new("pty_classifier_shortcuts_without_answer_context_stays_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Send shortcuts hint without any preceding answer line
        let result = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "result: {result:?}");
        assert_eq!(
            result, None,
            "shortcuts hint without preceding answer context should not trigger transition"
        );
    }

    #[test]
    fn pty_classifier_shortcuts_after_user_prompt_marks_paused() {
        let mut log = TestLog::new("pty_classifier_shortcuts_after_user_prompt_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Line 1: user prompt (reprompt without shortcuts hint)
        let r1 = classifier.classify_line("› hello again");
        let _ = writeln!(log.file, "prompt: {r1:?}");

        // Line 2: shortcuts hint following user prompt
        let r2 = classifier.classify_line("? for shortcuts 100% context left");
        let _ = writeln!(log.file, "shortcuts: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "shortcuts hint after user prompt should mark completion"
        );
    }

    #[test]
    fn pty_classifier_merged_working_and_shortcuts_after_user_prompt_marks_paused() {
        let mut log = TestLog::new(
            "pty_classifier_merged_working_and_shortcuts_after_user_prompt_marks_paused",
        );
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Line 1: user prompt
        let r1 = classifier.classify_line("› Write tests for @filename");
        let _ = writeln!(log.file, "prompt: {r1:?}");

        // Line 2: merged working + shortcuts
        let r2 = classifier.classify_line(
            "•Working(0s • esc to interrupt)›Write tests for @filename? for shortcuts 96% context left",
        );
        let _ = writeln!(log.file, "merged: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "merged working+shortcuts after user prompt should mark completion"
        );
    }

    #[test]
    fn pty_classifier_bare_running_marker_after_idle_stays_paused() {
        let mut log = TestLog::new("pty_classifier_bare_running_marker_after_idle_stays_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle first
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Bare spinner line (stale redraw) — should NOT resume
        let r_bare = classifier.classify_line("Working(5s) · esc to interrupt");
        let _ = writeln!(log.file, "bare: {r_bare:?}");
        assert_eq!(
            r_bare, None,
            "bare running marker after idle should not resume to Running"
        );
    }

    #[test]
    fn pty_classifier_activity_prefixed_spinner_after_idle_resumes() {
        let mut log = TestLog::new("pty_classifier_activity_prefixed_spinner_after_idle_resumes");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );

        // Activity-prefixed spinner (genuine agent work) — should resume
        let r_activity = classifier.classify_line("• Summarizing tests (0s • esc to interrupt)");
        let _ = writeln!(log.file, "activity: {r_activity:?}");
        assert_eq!(
            r_activity,
            Some(TaskState::Running),
            "activity-prefixed spinner after idle should resume to Running"
        );
    }

    #[test]
    fn pty_classifier_warning_prefixed_spinner_after_idle_resumes() {
        let mut log = TestLog::new("pty_classifier_warning_prefixed_spinner_after_idle_resumes");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );

        // Warning-prefixed activity line — should resume
        let r_warning =
            classifier.classify_line("✻ Running task with warnings (0s • esc to interrupt)");
        let _ = writeln!(log.file, "warning: {r_warning:?}");
        assert_eq!(
            r_warning,
            Some(TaskState::Running),
            "warning-prefixed spinner after idle should resume to Running"
        );
    }

    #[test]
    fn pty_classifier_fresh_reprompt_then_running_marker_resumes() {
        let mut log = TestLog::new("pty_classifier_fresh_reprompt_then_running_marker_resumes");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );

        // Fresh user reprompt (different text)
        let r_reprompt = classifier.classify_line("› explain task state transitions");
        let _ = writeln!(log.file, "reprompt: {r_reprompt:?}");

        // Running marker after reprompt — should resume
        let r_running = classifier.classify_line("Working(5s) · esc to interrupt");
        let _ = writeln!(log.file, "running: {r_running:?}");
        assert_eq!(
            r_running,
            Some(TaskState::Running),
            "running marker after fresh reprompt should resume"
        );
    }

    #[test]
    fn pty_classifier_merged_running_with_new_prompt_signature_resumes() {
        let mut log =
            TestLog::new("pty_classifier_merged_running_with_new_prompt_signature_resumes");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line("› summarize repository? for shortcuts 100% context left");

        // Merged active line with DIFFERENT prompt signature — should resume
        let r_new = classifier.classify_line(
            "•Working(0s • esc to interrupt)›different reprompt text? for shortcuts 98% context left",
        );
        let _ = writeln!(log.file, "new_sig: {r_new:?}");
        assert_eq!(
            r_new,
            Some(TaskState::Running),
            "merged running with new prompt signature should resume"
        );
    }

    #[test]
    fn pty_classifier_merged_running_same_signature_after_idle_prompt_resumes() {
        let mut log =
            TestLog::new("pty_classifier_merged_running_same_signature_after_idle_prompt_resumes");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle =
            classifier.classify_line("› summarize repository? for shortcuts 100% context left");
        assert_eq!(r_idle, Some(TaskState::Paused));
        let _ = writeln!(log.file, "idle: {r_idle:?}");

        // Merged active with same signature but after idle prompt line — should resume
        // (because previous was the idle prompt, this is a fresh turn)
        let r_same = classifier.classify_line(
            "•Working(0s • esc to interrupt)›summarize repository? for shortcuts 98% context left",
        );
        let _ = writeln!(log.file, "same_sig: {r_same:?}");
        assert_eq!(
            r_same,
            Some(TaskState::Running),
            "merged running with same signature after idle prompt should resume"
        );
    }

    #[test]
    fn pty_classifier_merged_running_same_signature_after_answer_stays_idle() {
        let mut log =
            TestLog::new("pty_classifier_merged_running_same_signature_after_answer_stays_idle");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Answer line followed immediately by merged running+shortcuts (same prompt)
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_merged = classifier.classify_line(
            "•Working(0s • esc to interrupt)›summarize repository? for shortcuts 98% context left",
        );
        let _ = writeln!(log.file, "merged_after_answer: {r_merged:?}");
        assert_eq!(
            r_merged,
            Some(TaskState::Paused),
            "merged running+shortcuts after answer should mark completion, not resume"
        );
    }

    #[test]
    fn pty_classifier_combined_answer_and_shortcuts_marks_paused() {
        let mut log = TestLog::new("pty_classifier_combined_answer_and_shortcuts_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Single line containing both answer (bullet) and shortcuts hint
        let result = classifier.classify_line(
            "• Hi. How can I help?›Use /skills to list available skills? for shortcuts100% context left",
        );
        let _ = writeln!(log.file, "combined: {result:?}");
        assert_eq!(
            result,
            Some(TaskState::Paused),
            "combined answer+shortcuts in one line should transition to Paused"
        );
    }

    #[test]
    fn pty_classifier_paused_to_paused_is_idempotent() {
        let mut log = TestLog::new("pty_classifier_paused_to_paused_is_idempotent");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // First transition to Paused
        let r1 =
            classifier.classify_line("API Error: 401 OAuth token has expired. Please run /login");
        let _ = writeln!(log.file, "first: {r1:?}");
        assert_eq!(r1, Some(TaskState::Paused));

        // Second login prompt while already Paused — should return None (no redundant transition)
        let r2 = classifier.classify_line("Authentication required. Run codex login to continue.");
        let _ = writeln!(log.file, "second: {r2:?}");
        assert_eq!(r2, None, "duplicate Paused transition should be suppressed");
    }

    // ── Claude Code PtyStatusClassifier tests ─────────────────────────────
    //
    // Claude Code uses different terminal markers than Codex:
    // - `●` (U+25CF) for answer bullets (vs Codex's `•` U+2022)
    // - `❯` (U+276F) for user prompt (vs Codex's `›` U+203A)
    // - Horizontal separator `───...` between turns (Codex doesn't have this)

    #[test]
    fn claude_code_answer_then_prompt_marks_idle() {
        let mut log = TestLog::new("claude_code_answer_then_prompt_marks_idle");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Claude Code answer line
        let r1 = classifier.classify_line("● Hey! How can I help you today?");
        let _ = writeln!(log.file, "answer: {r1:?}");
        assert_eq!(r1, None, "answer line alone should not trigger idle");

        // Claude Code prompt
        let r2 = classifier.classify_line("❯ ");
        let _ = writeln!(log.file, "prompt: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "Claude Code prompt after answer should trigger idle"
        );
    }

    #[test]
    fn claude_code_answer_separator_prompt_marks_idle() {
        let mut log = TestLog::new("claude_code_answer_separator_prompt_marks_idle");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Claude Code answer line
        let r1 = classifier.classify_line("● Hey! How can I help you today?");
        let _ = writeln!(log.file, "answer: {r1:?}");
        assert_eq!(r1, None);

        // Horizontal separator between turns
        let r2 = classifier
            .classify_line("─────────────────────────────────────────────────────");
        let _ = writeln!(log.file, "separator: {r2:?}");
        assert_eq!(r2, None, "separator alone should not trigger idle");

        // Claude Code prompt after separator
        let r3 = classifier.classify_line("❯ what should I do next");
        let _ = writeln!(log.file, "prompt: {r3:?}");
        assert_eq!(
            r3,
            Some(TaskState::Paused),
            "Claude Code prompt after separator should trigger idle"
        );
    }

    #[test]
    fn claude_code_prompt_character_detected_as_user_prompt() {
        let mut log = TestLog::new("claude_code_prompt_character_detected_as_user_prompt");

        // Both prompt markers should be recognized
        assert!(
            log_is_user_prompt_line("› codex prompt"),
            "Codex prompt marker should be recognized"
        );
        assert!(
            log_is_user_prompt_line("❯ claude code prompt"),
            "Claude Code prompt marker should be recognized"
        );
        let _ = writeln!(log.file, "both prompt markers recognized");
    }

    #[test]
    fn claude_code_running_to_idle_on_answer() {
        let mut log = TestLog::new("claude_code_running_to_idle_on_answer");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Claude Code working indicator
        let r1 = classifier.classify_line("• Reading file src/main.rs (0s • esc to interrupt)");
        let _ = writeln!(log.file, "working: {r1:?}");
        // Should stay Running (or not emit transition if already Running)

        // Answer from Claude Code
        let r2 = classifier.classify_line("● I've read the file. Here's what I found:");
        let _ = writeln!(log.file, "answer: {r2:?}");

        // Prompt appears
        let r3 = classifier.classify_line("❯ ");
        let _ = writeln!(log.file, "prompt: {r3:?}");
        assert_eq!(
            r3,
            Some(TaskState::Paused),
            "prompt after answer should transition to idle"
        );
    }

    #[test]
    fn claude_code_idle_to_running_on_reprompt_activity() {
        let mut log = TestLog::new("claude_code_idle_to_running_on_reprompt_activity");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // First transition to idle
        let _ = classifier.classify_line("● Hey! How can I help you today?");
        let r_idle = classifier.classify_line("❯ ");
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Activity resumes after reprompt
        let r_active =
            classifier.classify_line("• Summarizing tests (0s • esc to interrupt)");
        let _ = writeln!(log.file, "active: {r_active:?}");
        assert_eq!(
            r_active,
            Some(TaskState::Running),
            "activity line after idle should resume Running"
        );
    }
}
