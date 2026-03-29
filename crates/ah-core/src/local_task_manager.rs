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
    PlanEntry, PlanEntryStatus, SaveDraftResult, SessionEvent, TaskLaunchCommand, TaskLaunchParams,
    TaskLaunchResult, TaskManager, TaskStopResult,
};
use crate::task_manager_ipc::{BoxedIpcStream, IpcListener as TaskManagerListener};
use crate::task_manager_wire::{TaskManagerMessage, socket_dir};
use ah_domain_types::{
    AgentChoice, LogLevel, TaskExecution, TaskInfo, TaskState, ToolStatus, WorkspacePrepareOutput,
};
use ah_local_db::TenantContext;
use ah_local_db::models::{DraftRecord, SessionStore};
use ah_mux_core::{
    CommandOptions, Multiplexer, SplitDirection, SplitMode, WindowId, WindowOptions,
};
use ah_tui_multiplexer::{AwMultiplexer, LayoutConfig, PaneRole};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;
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

fn summarize_workspace_prepare_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    if text.is_empty() {
        return String::new();
    }

    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| value.get("error").and_then(Value::as_str))
                .or_else(|| {
                    value
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or(text)
}

fn format_workspace_prepare_failure_details(
    status_summary: &str,
    stdout: &[u8],
    stderr: &[u8],
) -> String {
    let stdout_summary = summarize_workspace_prepare_output(stdout);
    let stderr_summary = summarize_workspace_prepare_output(stderr);
    let primary_summary = if !stderr_summary.is_empty() {
        stderr_summary.clone()
    } else {
        stdout_summary.clone()
    };

    let mut details = vec![format!("status={status_summary}")];
    if !stderr_summary.is_empty() && stderr_summary != primary_summary {
        details.push(format!("stderr={stderr_summary}"));
    }
    if !stdout_summary.is_empty() && stdout_summary != primary_summary {
        details.push(format!("stdout={stdout_summary}"));
    }
    if stderr_summary.is_empty() && stdout_summary.is_empty() {
        details.push("no stdout/stderr captured".to_string());
    }

    if primary_summary.is_empty() {
        format!("Workspace preparation failed ({})", details.join(", "))
    } else if details.is_empty() {
        format!("Workspace preparation failed: {primary_summary}")
    } else {
        format!(
            "Workspace preparation failed: {} ({})",
            primary_summary,
            details.join(", ")
        )
    }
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

    /// Returns the current partial buffer if it looks like a status line.
    ///
    /// The second element of the tuple is `true` when the partial content is
    /// identical to the previous call's result ("repeat partial").  Repeat
    /// partials indicate a stable, unchanged screen — a strong signal that
    /// the agent is genuinely idle rather than mid-work with a stale prompt
    /// artifact.  During active work the screen redraws every ~30 ms with
    /// different content (spinner counter, new text), so repeats never occur.
    fn maybe_partial_status_line(&mut self) -> Option<(String, bool)> {
        if self.current.is_empty() {
            return None;
        }

        let mut line = String::from_utf8_lossy(&self.current).into_owned();
        const MAX_BYTES: usize = 4096;
        if line.len() > MAX_BYTES {
            // Keep the tail of large partial buffers: prompt/status markers
            // usually appear at the end of the screen snapshot.
            let mut start = line.len().saturating_sub(MAX_BYTES);
            while start < line.len() && !line.is_char_boundary(start) {
                start += 1;
            }
            line = line[start..].to_string();
        }
        let line = line.trim_end().to_string();
        if line.is_empty() {
            return None;
        }

        let lower = line.to_ascii_lowercase();
        // Detect Codex / Claude Code TUI status lines.  In narrow tmux panes
        // the phrases can be truncated (e.g. "context left" → "context le"),
        // so we also match shorter fragments and the prompt characters (›/❯).
        let looks_like_live_status = lower.contains("for shortcuts")
            || lower.contains("context left")
            || lower.contains("% context") // truncated "100% context le…"
            || lower.contains("esc to interrupt")
            || lower.contains("working(")
            || line.contains('\u{203A}') // › Codex idle prompt marker
            || line.contains('\u{276F}'); // ❯ Claude Code idle prompt marker
        if !looks_like_live_status {
            return None;
        }

        let is_repeat = self.last_partial_status_line.as_deref() == Some(line.as_str());
        self.last_partial_status_line = Some(line.clone());
        Some((line, is_repeat))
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
    /// Prompt signature from the last confirmed idle state. Used to distinguish
    /// stale idle prompts (same prompt as last idle → agent is still working on
    /// the same task) from fresh idle prompts (different prompt → agent finished
    /// and suggested a new action). When `None`, any prompt is treated as fresh.
    last_idle_prompt_signature: Option<String>,
    /// Timestamp of the first consecutive repeat partial showing a prompt marker
    /// without activity markers. Used to require stability for at least
    /// [`REPEAT_STABLE_THRESHOLD`] before treating a repeat as genuine idle.
    ///
    /// During active work, the screen may briefly show the stale idle prompt for
    /// 10-100 ms between output bursts. At genuine idle, the screen stays stable
    /// for seconds. The time-based threshold filters out transient work gaps.
    ///
    /// Reset to `None` when the partial content changes or a full line arrives.
    repeat_stable_since: Option<std::time::Instant>,
    /// Timestamp for stale-prompt partial stability.
    ///
    /// Some Codex renders keep the same prompt signature while the leading
    /// answer/status text changes per frame, so exact-repeat detection does not
    /// fire. If we observe the same stale prompt signature repeatedly *without*
    /// activity markers for long enough, treat it as genuine idle.
    stale_prompt_stable_since: Option<std::time::Instant>,
}

/// Minimum duration a partial must remain stable (identical content in
/// consecutive PtyData chunks) before the repeat-based idle detection fires.
///
/// Empirically, work gaps in narrow tmux panes show the idle prompt for
/// < 100 ms. Genuine idle shows it for seconds. A 1.5 s threshold provides
/// a large safety margin.
const REPEAT_STABLE_THRESHOLD: std::time::Duration = std::time::Duration::from_millis(1500);

impl PtyStatusClassifier {
    fn new(initial_state: TaskState) -> Self {
        Self {
            current_state: initial_state,
            previous_line: None,
            last_idle_prompt_signature: None,
            repeat_stable_since: None,
            stale_prompt_stable_since: None,
        }
    }

    /// Returns a truncated preview of the previous line for diagnostic logging.
    fn previous_line_preview(&self) -> String {
        match &self.previous_line {
            Some(line) => {
                let mut end = line.len().min(120);
                while end > 0 && !line.is_char_boundary(end) {
                    end -= 1;
                }
                format!("[{}ch] {}", line.len(), &line[..end])
            }
            None => "(none)".to_string(),
        }
    }

    /// Classify a full PTY log line (terminated by `\r` or `\n`) and return a
    /// state transition if one is detected.
    ///
    /// Returns `Some(TaskState)` when the line triggers a transition, `None` otherwise.
    /// The caller is responsible for emitting the corresponding `SessionEvent::Status`.
    fn classify_line(&mut self, line: &str) -> Option<TaskState> {
        self.classify_line_impl(line, false, false)
    }

    /// Classify a partial PTY line (buffer content not yet terminated by `\r`/`\n`).
    ///
    /// Partial lines are useful for detecting Running transitions (the spinner starts
    /// before a newline), but unreliable for Paused transitions during active work.
    /// Cursor-addressed TUI agents (Codex, Claude Code) keep both the spinner/activity
    /// output and the stale idle prompt visible during screen redraws, producing merged
    /// partial lines that trigger rapid Running↔Paused oscillation.
    ///
    /// This method suppresses Paused transitions from partial lines when the line also
    /// contains activity markers, indicating the line is a merged screen rendering
    /// artifact rather than a genuine turn completion.
    fn classify_partial_line(&mut self, line: &str) -> Option<TaskState> {
        self.classify_line_impl(line, true, false)
    }

    /// Like [`classify_partial_line`], but for a **repeat partial** — a partial
    /// whose content is identical to the immediately preceding partial.
    ///
    /// During active work, the screen redraws every ~30 ms with different content
    /// (spinner counter increments, new text appears), so consecutive partials are
    /// never identical.  At genuine idle the screen stabilizes and consecutive
    /// PtyData chunks produce the same buffer content.
    ///
    /// A repeat partial bypasses Rule 3 (stale prompt suppression) because screen
    /// stability is strong evidence that the agent is idle, even when the prompt
    /// signature happens to match the last idle (e.g. narrow panes where Codex
    /// shows the same suggested prompt at startup and at idle).
    ///
    /// Note: the fast-path idle detection additionally requires the screen to
    /// have been stable for [`REPEAT_STABLE_THRESHOLD`] to filter out brief
    /// work gaps where the prompt is visible for < 100 ms between output bursts.
    fn classify_repeat_partial_line(&mut self, line: &str) -> Option<TaskState> {
        self.classify_line_impl(line, true, true)
    }

    /// Simulate a long-stable repeat by setting the stability timer to the past.
    ///
    /// Only available in tests — production code relies on real elapsed time.
    #[cfg(test)]
    fn simulate_stable_repeat_for_test(&mut self) {
        self.repeat_stable_since = Some(
            std::time::Instant::now()
                - REPEAT_STABLE_THRESHOLD
                - std::time::Duration::from_millis(100),
        );
    }

    /// Simulate stale-prompt stability in tests.
    #[cfg(test)]
    fn simulate_stale_prompt_stable_for_test(&mut self) {
        self.stale_prompt_stable_since = Some(
            std::time::Instant::now()
                - REPEAT_STABLE_THRESHOLD
                - std::time::Duration::from_millis(100),
        );
    }

    /// Returns `true` if the prompt signature in `line` matches the last
    /// confirmed idle prompt, indicating the prompt is a stale screen artifact
    /// rather than a fresh suggestion from the agent.
    ///
    /// When the agent finishes a turn, Codex replaces the original user prompt
    /// with a new suggestion (e.g. "›Summarize recent commits?"). During active
    /// work, the original prompt lingers in the merged partial buffer because
    /// it was visible in the previous idle screen. By comparing signatures, we
    /// can tell stale prompts (same as last idle) from fresh prompts (different
    /// from last idle).
    fn partial_has_stale_prompt(&self, line: &str) -> bool {
        let Some(ref last_sig) = self.last_idle_prompt_signature else {
            // No previous idle state to compare against — treat as fresh.
            return false;
        };
        let Some(current_sig) = extract_user_prompt_signature(line) else {
            // No prompt signature extractable from this line — can't compare.
            return false;
        };
        current_sig == *last_sig
    }

    fn classify_line_impl(
        &mut self,
        line: &str,
        is_partial: bool,
        is_repeat_partial: bool,
    ) -> Option<TaskState> {
        // Fast path for repeat partials: when the same partial content appears
        // in consecutive PtyData chunks, the screen is stable — the agent is
        // not actively working (during active work the spinner/counter changes
        // every ~30 ms, producing different content each time).
        //
        // If the stable screen shows a prompt marker (› or ❯) without activity
        // markers ("esc to interrupt" / "Working("), this is a reliable idle
        // signal. This bypasses all pattern-matching complexity that was designed
        // for single-occurrence partials where stale screen artifacts cause
        // false positives.
        //
        // To avoid false positives from brief work gaps (10-100 ms between
        // output bursts where the screen briefly shows the stale prompt),
        // the repeat must persist for at least `REPEAT_STABLE_THRESHOLD`.
        //
        // This is critical for narrow tmux panes where the Codex TUI produces
        // ONLY cursor-addressed partials (no full lines). The usual idle
        // detection patterns (e.g. `log_indicates_codex_turn_complete` requiring
        // `•`-prefixed answer lines) fail because cursor positioning strips the
        // leading bullet and merges answer text with the prompt.
        if is_repeat_partial {
            let has_prompt_marker = line.contains('\u{203A}') || line.contains('\u{276F}');
            let has_activity = log_indicates_agent_turn_active(line);
            let has_stale_activity_artifact = partial_running_is_stale_artifact(line);
            if has_prompt_marker && (!has_activity || has_stale_activity_artifact) {
                // Start or continue tracking stability.
                let stable_since =
                    *self.repeat_stable_since.get_or_insert_with(std::time::Instant::now);
                if self.current_state != TaskState::Paused
                    && stable_since.elapsed() >= REPEAT_STABLE_THRESHOLD
                {
                    self.current_state = TaskState::Paused;
                    self.repeat_stable_since = None;
                    if let Some(sig) = extract_user_prompt_signature(line) {
                        self.last_idle_prompt_signature = Some(sig);
                    }
                    self.previous_line = Some(line.to_string());
                    return Some(TaskState::Paused);
                }
                // Already Paused, or not enough stability yet — suppress.
                //
                // CRITICAL: do NOT fall through to the regular classification
                // path. In narrow panes, the merged partial often starts with a
                // `•` bullet (the agent's answer text) which `log_is_agent_
                // activity_status_line()` misinterprets as a Running marker.
                // The fast path's `has_activity` check (using the stricter
                // `log_indicates_agent_turn_active()`) already confirmed that
                // no genuine work indicators ("Working(" / "esc to interrupt")
                // are present, so falling through would cause a false Running
                // transition — and then the *next* repeat would re-fire Paused
                // via the stability threshold, creating a Paused↔Running loop.
                self.previous_line = Some(line.to_string());
                return None;
            } else {
                // Content has activity markers or no prompt → reset stability.
                self.repeat_stable_since = None;
            }
        } else {
            // Content changed → reset repeat stability tracking.
            self.repeat_stable_since = None;
        }

        let partial_has_stale_activity_artifact =
            is_partial && partial_running_is_stale_artifact(line);
        let turn_active = log_indicates_agent_turn_active(line);

        // Stale-prompt stability is tracked independently from exact-repeat
        // stability. Reset it when not in a stale-prompt partial context.
        //
        // We keep stability tracking alive for mixed partials where Running
        // markers are present but classified as stale screen artifacts.
        let in_stale_prompt_partial_context = is_partial
            && extract_codex_prompt_signature(line).is_some()
            && (self.partial_has_stale_prompt(line) || partial_has_stale_activity_artifact)
            && (!turn_active || partial_has_stale_activity_artifact);
        if !in_stale_prompt_partial_context {
            self.stale_prompt_stable_since = None;
        }

        // Prompt-only Codex partials can legitimately return to the SAME idle
        // suggestion after a reprompt cycle (for example, the footer returns to
        // "Find and fix a bug in @filename"). These partials often do not carry
        // enough answer context for `log_indicates_codex_turn_complete()` to
        // fire, so the old code never emitted Paused even after the screen had
        // been stable for the full threshold. If the stale prompt signature has
        // remained visible without real activity long enough, treat it as idle.
        if in_stale_prompt_partial_context && self.current_state != TaskState::Paused {
            let stable_since =
                *self.stale_prompt_stable_since.get_or_insert_with(std::time::Instant::now);
            if stable_since.elapsed() >= REPEAT_STABLE_THRESHOLD {
                self.current_state = TaskState::Paused;
                self.stale_prompt_stable_since = None;
                self.repeat_stable_since = None;
                if let Some(sig) = extract_user_prompt_signature(line) {
                    self.last_idle_prompt_signature = Some(sig);
                }
                self.previous_line = Some(line.to_string());
                return Some(TaskState::Paused);
            }
        }

        let result = if log_indicates_waiting_for_user_input(line)
            || log_indicates_codex_turn_complete(self.previous_line.as_deref(), line)
            || log_indicates_claude_code_turn_complete(self.previous_line.as_deref(), line)
        {
            if self.current_state != TaskState::Paused {
                Some(TaskState::Paused)
            } else {
                None
            }
        } else if turn_active
            // Agent activity status lines (•, ●, etc.) indicate the agent started
            // working on a turn. These are separate from spinner/Working() markers
            // because `assistant_answer_line()` in `log_indicates_codex_turn_complete`
            // uses `!log_indicates_agent_turn_active()` to distinguish answer lines
            // from in-flight activity — adding bullets there would break idle detection.
            || log_is_agent_activity_status_line(line)
        {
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

        // For partial lines, suppress transitions caused by merged screen content.
        //
        // Cursor-addressed TUI agents (Codex, Claude Code) redraw the screen using
        // CSI cursor-positioning sequences (ESC[row;colH) which the ANSI stripper
        // removes. This concatenates multiple screen rows into one long partial
        // buffer: answer content + stale spinner + stale idle prompt. These merged
        // artifacts trigger both false Paused and false Running transitions.
        //
        // Paused suppression uses three checks in priority order:
        //   (1) If the line starts with a prompt character (›, ❯), it is a pure
        //       idle prompt line — always emit Paused regardless of other content.
        //   (2) If the line contains genuine activity markers ("esc to interrupt"
        //       or "Working("), the idle hint is from a stale screen region.
        //   (3) If the prompt signature MATCHES the last confirmed idle prompt,
        //       the agent is still working on the same task and the prompt is
        //       a stale artifact. When the signature DIFFERS (or no previous
        //       idle exists), the agent has finished and suggested a new action.
        //       EXCEPTION: "repeat partials" (identical content in consecutive
        //       PtyData chunks) bypass this rule because a stable screen is
        //       strong evidence of genuine idle — during active work the screen
        //       changes with every chunk (~30 ms).
        //
        // Running suppression: when the trigger is `turn_active` (contains "esc to
        // interrupt" or "Working("), check whether the text BEFORE the activity
        // marker starts with a prompt character (›, ❯) or bullet (•, ●, etc.).
        // If not, the activity marker is a stale artifact from a previous screen
        // row that got concatenated with answer content — suppress the transition.
        let result = if is_partial && result == Some(TaskState::Paused) {
            if log_is_user_prompt_line(line) {
                // (1) Pure prompt line — always a genuine idle signal.
                result
            } else if log_indicates_agent_turn_active(line) && !partial_has_stale_activity_artifact
            {
                // (2) Real activity markers alongside idle hint → stale idle.
                None
            } else if (self.partial_has_stale_prompt(line) || partial_has_stale_activity_artifact)
                && !is_repeat_partial
            {
                // (3) Same prompt as last idle → agent working on same task.
                //     EXCEPTION: repeat partials (identical content seen twice in
                //     a row) indicate a stable screen — the agent is genuinely
                //     idle.  During active work the screen changes every ~30 ms
                //     so consecutive partials are never identical.
                //
                // Newer Codex renders can vary the answer/status prefix while
                // keeping the same prompt signature, so exact-repeat detection
                // may never trigger. If stale-prompt partials persist (including
                // stale merged Running markers) for a full stability window,
                // treat as idle.
                let stable_since =
                    *self.stale_prompt_stable_since.get_or_insert_with(std::time::Instant::now);
                if stable_since.elapsed() >= REPEAT_STABLE_THRESHOLD {
                    result
                } else {
                    None
                }
            } else {
                result
            }
        } else if is_partial && result == Some(TaskState::Running) && turn_active {
            if partial_running_is_stale_artifact(line) {
                None
            } else {
                result
            }
        } else {
            result
        };

        // Update internal state tracking.
        if let Some(new_state) = result {
            self.current_state = new_state;
        }

        // Track the most recent prompt signature for stale-prompt detection.
        //
        // We update from three sources:
        //   1. Confirmed Paused transitions — if the suppression logic decided
        //      this line represents a genuine idle state, its prompt is reliable
        //      regardless of whether the line is a full or partial line.
        //   2. Full lines WITHOUT activity markers — these are idle/answer lines
        //      where the embedded prompt is genuine (not stale from a spinner row).
        //      Full lines WITH activity markers (e.g. "Working(...)›prompt?") carry
        //      stale prompts from the active screen and must be excluded.
        //   3. Pure prompt partials (start with › or ❯) — these are clean prompt
        //      lines that clearly show the current prompt, even in partial buffers.
        //
        // We intentionally skip mixed-content partials that did NOT emit Paused
        // and active-work full lines because their prompts are stale artifacts.
        let should_update_sig = result == Some(TaskState::Paused)
            || (!is_partial && !turn_active)
            || log_is_user_prompt_line(line);
        if should_update_sig {
            if let Some(sig) = extract_user_prompt_signature(line) {
                self.last_idle_prompt_signature = Some(sig);
            }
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
    // Claude Code's persistent status bar contains "bypass permissions" and
    // "shift+tab to cycle" as UI chrome, not as a genuine waiting-for-input
    // signal. Filter it out to avoid false Paused transitions.
    if log_is_claude_code_status_bar(message) {
        return false;
    }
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
        "bypass permissions",
        "shift+tab to cycle",
    ];
    hints.iter().any(|hint| normalized.contains(hint))
}

/// Returns `true` if the log line contains markers indicating the agent is
/// actively working (e.g. "Working(...)" spinner or "esc to interrupt").
///
/// Excludes Claude Code's permission/status bar which contains "esc to interrupt"
/// as UI chrome, not as a genuine agent activity indicator.
fn log_indicates_agent_turn_active(message: &str) -> bool {
    if log_is_claude_code_status_bar(message) {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("esc to interrupt") || lower.contains("working(")
}

/// Returns `true` if the line is Claude Code's permission/status bar.
///
/// Claude Code renders a persistent status bar at the bottom of the terminal:
///   `⏵⏵ bypass permissions on (shift+tab to cycle) · esc to interrupt · ctrl+t to hide tasks`
///
/// This bar starts with `⏵` (U+23F5, BLACK MEDIUM RIGHT-POINTING TRIANGLE) and
/// contains "esc to interrupt" as UI chrome. Without this filter the ANSI-stripped
/// output would trigger false Running transitions from the "esc to interrupt" text.
fn log_is_claude_code_status_bar(message: &str) -> bool {
    let trimmed = message.trim_start();
    // The bar always starts with ⏵⏵ (two play triangles)
    trimmed.starts_with('\u{23F5}')
}

/// Returns `true` if the message contains a Codex-style prompt hint
/// (e.g. "? for shortcuts ... context left").
fn log_contains_codex_prompt_hint(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let has_for_shortcuts = lower.contains("for shortcuts");
    let has_question_mark_shortcuts = lower.contains("? for shortcuts");
    let has_context =
        lower.contains("context left") || lower.contains("% context") || lower.contains("% contex");
    let has_codex_prompt_marker = message.contains('›');

    // Original behavior: "? for shortcuts" alone is sufficient (it uniquely
    // identifies the Codex prompt footer). "for shortcuts" without "?" needs
    // a context indicator to disambiguate. The › marker also needs context.
    (has_for_shortcuts && (has_context || has_question_mark_shortcuts))
        || (has_codex_prompt_marker && has_context)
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

/// Returns `true` if the line starts with the Codex prompt marker (`›`).
fn log_is_codex_prompt_line(message: &str) -> bool {
    message.trim_start().starts_with('›')
}

/// Returns `true` if the line is a user reprompt line (user prompt without
/// the Codex shortcuts hint that accompanies the idle prompt).
fn log_is_user_reprompt_line(message: &str) -> bool {
    log_is_user_prompt_line(message) && !log_contains_codex_prompt_hint(message)
}

/// Returns `true` if the line is an agent activity status line starting with
/// a bullet character (e.g. `•`, `·`, `*`, `●`).
///
/// Excludes Claude Code's turn-completion summary lines (e.g. "✻ Brewed for 1m 53s")
/// which start with a bullet character but signal turn completion, not activity.
fn log_is_agent_activity_status_line(message: &str) -> bool {
    let trimmed = message.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };

    if !matches!(
        first,
        '•' | '·' | '*' | '✻' | '✢' | '✽' | '✶' | '✳' | '✴' | '✸' | '●'
    ) {
        return false;
    }

    // Claude Code prints "✻ Brewed for Xm Ys" (or "Moonwalking…" summary variants)
    // as turn-completion summaries. These must NOT be treated as activity markers.
    if log_is_claude_code_completion_summary(message) {
        return false;
    }

    true
}

/// Returns `true` if the line is a Claude Code turn-completion summary.
///
/// Claude Code prints a timing summary when a turn finishes:
///   `✻ Brewed for 1m 53s`
///   `✶ Moonwalking… (1m 53s · ↓8.0k tokens)`
///
/// These lines start with one of Claude Code's rotating bullet characters but
/// signal turn completion, not ongoing activity. Without this filter they
/// trigger false Running transitions via `log_is_agent_activity_status_line`.
///
/// Detection: a bullet-prefixed line containing "brewed for" or ending with a
/// duration + token count pattern like "(Xm Ys · ↓N tokens)".
fn log_is_claude_code_completion_summary(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    // "✻ Brewed for 1m 53s" — the most common completion summary
    if lower.contains("brewed for") {
        return true;
    }
    // Bullet + timing summary: "✶ Moonwalking… (1m 53s · ↓8.0k tokens)"
    // The parenthesized timing pattern with "tokens" at the end is distinctive.
    if lower.contains("tokens)") || lower.contains("tokens ·") {
        return true;
    }
    false
}

/// Returns `true` when a bullet-prefixed line looks like in-flight progress
/// output (e.g. "Reading file ..."), not a final assistant answer sentence.
fn log_is_progress_activity_bullet_line(message: &str) -> bool {
    let trimmed = message.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };
    if !matches!(
        first,
        '•' | '·' | '*' | '✻' | '✢' | '✽' | '✶' | '✳' | '✴' | '✸' | '●'
    ) {
        return false;
    }

    let body = trimmed[first.len_utf8()..].trim_start();
    if body.is_empty() {
        return false;
    }

    let lower = body.to_ascii_lowercase();
    const PROGRESS_PREFIXES: &[&str] = &[
        "reading ",
        "searching ",
        "analyzing ",
        "analysing ",
        "updating ",
        "editing ",
        "applying ",
        "running ",
        "executing ",
        "planning ",
        "inspecting ",
        "checking ",
        "scanning ",
        "fetching ",
        "building ",
        "compiling ",
        "testing ",
        "investigating ",
        "summarizing ",
        "summarising ",
        "reviewing ",
        "refactoring ",
        "writing ",
        "opening ",
    ];

    PROGRESS_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

/// Returns `true` if the line looks like an assistant answer line.
///
/// We treat bullet-prefixed lines as answers unless they also carry explicit
/// running markers ("esc to interrupt"/"Working(") or Codex tip banners.
fn log_is_assistant_answer_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with('•')
        && !log_indicates_agent_turn_active(line)
        && !line.to_ascii_lowercase().contains("tip:")
}

/// Returns `true` for horizontal separator lines (all dashes/box dashes).
fn log_is_horizontal_separator_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.len() > 3 && trimmed.chars().all(|c| c == '─' || c == '—' || c == '-')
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
/// bullet-prefixed with `●`, `✻`, `✶`, etc.) followed by either:
/// - A horizontal separator line (`───...`) and then the `❯` prompt, or
/// - The `❯` prompt directly after the answer.
///
/// Since the PTY extractor may merge or split these across lines, we detect:
/// 1. Current line is the `❯` prompt AND previous was an answer, separator,
///    completion summary, or status bar (all non-prompt, non-activity contexts
///    that precede the idle prompt during screen redraws)
/// 2. Current line contains both a bullet answer and `❯` prompt (merged line)
fn log_indicates_claude_code_turn_complete(previous_message: Option<&str>, message: &str) -> bool {
    // Claude Code's prompt character
    let is_claude_prompt = log_contains_claude_code_prompt_hint(message);

    if is_claude_prompt {
        if let Some(prev) = previous_message {
            let prev_trimmed = prev.trim_start();
            // Any of Claude Code's rotating bullet characters as answer prefix.
            let prev_is_answer = prev_trimmed
                .chars()
                .next()
                .is_some_and(|c| matches!(c, '●' | '✻' | '✢' | '✽' | '✶' | '✳' | '✴' | '✸'));
            // Horizontal separator lines are all `─` characters (U+2500)
            let prev_is_separator = prev_trimmed.len() > 3
                && prev_trimmed.chars().all(|c| c == '─' || c == '—' || c == '-');
            // Claude Code status bar (non-activity line that precedes `❯` in screen order)
            let prev_is_status_bar = log_is_claude_code_status_bar(prev);
            // Claude Code completion summary (e.g. "✻ Brewed for 1m 53s")
            let prev_is_completion = log_is_claude_code_completion_summary(prev);
            if prev_is_answer || prev_is_separator || prev_is_status_bar || prev_is_completion {
                return true;
            }
        }

        // Standalone `❯` prompt without recognized context: still treat as idle.
        // Claude Code's screen redraws can produce the `❯` line after arbitrary
        // content lines (tool output, tips, etc.). The bare `❯` prompt is an
        // unambiguous idle signal — it only appears when the agent is waiting.
        //
        // Guard: only trigger when no previous line, or previous is NOT a user
        // prompt (to avoid double-firing on repeated `❯` lines).
        if !previous_message.is_some_and(log_contains_claude_code_prompt_hint) {
            return true;
        }
    }

    // Single merged line containing both answer bullet and prompt
    let trimmed = message.trim_start();
    if log_is_claude_code_answer_bullet(trimmed) && message.contains('❯') {
        return true;
    }

    false
}

/// Returns `true` if the trimmed line starts with one of Claude Code's answer
/// bullet characters (`●`, `✻`, `✢`, `✽`, `✶`, `✳`, `✴`, `✸`).
fn log_is_claude_code_answer_bullet(trimmed: &str) -> bool {
    trimmed
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '●' | '✻' | '✢' | '✽' | '✶' | '✳' | '✴' | '✸'))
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

/// Extract the Codex-specific prompt signature from any line that contains the
/// Codex prompt marker (`›`), including newer prompt-only renders that move the
/// footer/context details onto a separate line.
fn extract_codex_prompt_signature(message: &str) -> Option<String> {
    if !message.contains('›') {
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

    // Bullet-prefixed progress lines can indicate a fresh turn even before
    // spinner markers render. Restrict this to progress-like lines to avoid
    // false resumes from stale assistant answer bullets after idle detection.
    if log_is_agent_activity_status_line(message)
        && !log_contains_codex_prompt_hint(message)
        && !log_is_bare_running_marker(message)
        && log_is_progress_activity_bullet_line(message)
        && previous_message.is_some_and(|line| {
            log_is_user_reprompt_line(line)
                || log_indicates_agent_turn_active(line)
                || log_contains_codex_prompt_hint(line)
        })
    {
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
    let is_prompt_line = log_is_codex_prompt_line(message);

    // Newer Codex builds can emit a prompt-only line ("› ...") and move
    // "100% context left · ? for shortcuts" to a separate line. Treat this
    // as turn-complete when it follows an assistant answer or separator.
    if is_prompt_line {
        if previous_message.is_some_and(|line| {
            log_is_assistant_answer_line(line) || log_is_horizontal_separator_line(line)
        }) {
            return true;
        }

        // Wrapped Codex answers can continue on non-bullet lines, so the
        // previous full line may be plain continuation text. A prompt-only
        // line that follows non-active, non-prompt output is still a reliable
        // completion signal.
        if previous_message.is_some_and(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty()
                && !log_is_user_prompt_line(line)
                && !log_indicates_agent_turn_active(line)
                && !log_contains_codex_prompt_hint(line)
        }) {
            return true;
        }
    }

    let has_prompt_hint = log_contains_codex_prompt_hint(&normalized);
    let line_is_active = log_indicates_agent_turn_active(message);

    if line_is_active {
        // Active lines without codex prompt hints are always in-flight activity.
        if !has_prompt_hint {
            return false;
        }

        // Some snapshots merge stale running markers with the prompt hint immediately after
        // an assistant answer. Keep this as a completion signal.
        if previous_message.is_some_and(log_is_assistant_answer_line) {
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
        //
        // HOWEVER: if the previous line was ALSO an active line (has spinner/Working markers),
        // matching signatures indicate a stale active-work redraw (the screen is repeatedly
        // rendering the same merged spinner + idle prompt), NOT a genuine idle prompt redraw.
        // Only treat matching signatures as completion when the previous was non-active.
        let current_prompt_signature = extract_codex_prompt_signature(message);
        let previous_prompt_signature = previous_message.and_then(extract_user_prompt_signature);
        let signatures_match = current_prompt_signature
            .zip(previous_prompt_signature)
            .map(|(current, previous)| current == previous)
            .unwrap_or(false);
        if signatures_match {
            let previous_also_active =
                previous_message.is_some_and(log_indicates_agent_turn_active);
            return !previous_also_active;
        }
        return false;
    }

    // Wrapped answer continuations can absorb the idle prompt/footer into a
    // non-bullet line (prompt marker appears mid-line). As long as no active
    // marker is present, this still indicates turn completion.
    // Exclude standalone prompt lines (starting with ›) — those need preceding
    // answer context to confirm turn completion.
    if has_prompt_hint && message.contains('›') && !log_is_user_prompt_line(message) {
        return true;
    }

    // Single noisy PTY line may contain both the answer and the idle prompt hint.
    if has_prompt_hint && log_is_assistant_answer_line(message) {
        return true;
    }

    // More commonly in Codex, answer and prompt are split across adjacent lines:
    //   • Hi. How can I help?
    //   › Use /skills ... ? for shortcuts ... context left
    if !has_prompt_hint {
        return false;
    }

    previous_message
        .is_some_and(|line| log_is_assistant_answer_line(line) || log_is_user_prompt_line(line))
}

/// Detects whether a partial-line Running trigger from `log_indicates_agent_turn_active`
/// is a stale screen artifact rather than genuine agent activity.
///
/// In cursor-addressed TUI agents (Codex), the partial buffer concatenates
/// multiple screen rows because CSI cursor-positioning sequences are stripped.
/// This can produce lines like:
///
/// ```text
///   - answer text...•Clarifying...(0s • esc to interrupt)›prompt? for shortcuts...
/// ```
///
/// where the "esc to interrupt" / "Working(" tokens are stale artifacts from a
/// previous screen row. Genuine activity has these markers at or near the start,
/// preceded only by prompt characters (`›`, `❯`) or bullet markers (`•`, `●`).
fn partial_running_is_stale_artifact(line: &str) -> bool {
    // Stale artifacts only occur in merged screen buffers that include the
    // Codex idle prompt. Current Codex renders may show only the bare `› ...`
    // prompt line, with footer/context details on a separate row, so key off
    // the presence of a Codex prompt signature rather than the old shortcuts
    // footer text alone.
    if extract_codex_prompt_signature(line).is_none() {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    // Use the earliest matching position so that "Working(0s • esc to interrupt)"
    // correctly finds "working(" at position 0 instead of "esc to interrupt" at 14.
    let activity_pos =
        lower.find("esc to interrupt").into_iter().chain(lower.find("working(")).min();
    let Some(pos) = activity_pos else {
        return false;
    };
    if pos == 0 {
        return false;
    }
    // Check whether the text before the activity marker starts with a known
    // prompt or agent-activity character. If it does, the marker is genuine.
    let before = line[..pos].trim_start();
    if before.is_empty() {
        return false;
    }
    let starts_clean = log_is_user_prompt_line(before) || log_is_agent_activity_status_line(before);
    !starts_clean
}

/// Return a char-boundary-safe slice of `value` up to `max_len` bytes.
fn safe_preview(value: &str, max_len: usize) -> &str {
    if value.len() <= max_len {
        return value;
    }
    let mut end = max_len;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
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
    let Some(home) = crate::user_home::resolve_real_user_home() else {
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

fn unique_task_manager_socket_path() -> std::path::PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};

    let pid = std::process::id();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    socket_dir().join(format!("task-manager-{}-{}.sock", pid, nonce))
}

const TMUX_TASKS_WINDOW_TITLE: &str = "ah-tasks";
const TMUX_TASKS_WINDOW_BG_STYLE: &str = "bg=colour238";
const TMUX_TASKS_HISTORY_LIMIT: &str = "200000";
const TMUX_TERM_BCE_FRIENDLY: &str = "screen-256color-bce";
const TMUX_SHARED_TASKS_MAX_PANES: usize = 12;
const TMUX_WINDOW_TITLE_MAX_CHARS: usize = 80;

/// Create a `Command` targeting the correct Agent Harbor tmux socket.
///
/// Delegates to [`ah_mux::tmux::tmux_command()`] which always includes
/// `-L <socket>` to prevent cross-dashboard interference.
fn tmux_command() -> std::process::Command {
    ah_mux::tmux::tmux_command()
}

#[derive(Debug, Clone)]
struct SharedTasksWindowState {
    window_id: WindowId,
}

fn best_effort_set_tmux_pane_title(pane_id: &str, title: &str) {
    let _ = tmux_command().args(["select-pane", "-t", pane_id, "-T", title]).status();
}

fn best_effort_set_tmux_pane_user_option(pane_id: &str, option: &str, value: &str) {
    let _ = tmux_command().args(["set-option", "-p", "-t", pane_id, option, value]).status();
}

fn best_effort_tag_tmux_task_pane(pane_id: &str, task_id: &str, session_id: &str) {
    // Use per-pane user options so the dashboard can reliably "step into" task panes even when
    // window names are auto-renamed or the agent updates terminal titles.
    // Ref: https://man.openbsd.org/tmux.1 (FORMATS and user options via "#{@option}")
    best_effort_set_tmux_pane_user_option(pane_id, "@ah_task_id", task_id);
    best_effort_set_tmux_pane_user_option(pane_id, "@ah_session_id", session_id);
}

/// Set `remain-on-exit on` on a tmux pane so it survives agent process exit.
///
/// This is a belt-and-suspenders complement to the shell wrapper that also sets
/// `remain-on-exit` from *inside* the pane. Setting it from the task manager
/// (which always uses the correct tmux socket via [`tmux_command()`]) ensures
/// the option is applied even when the inner shell has a different `PATH` or
/// the inner `tmux` invocation fails silently.
fn best_effort_set_tmux_pane_remain_on_exit(pane_id: &str) {
    let _ = tmux_command()
        .args(["set-option", "-p", "-t", pane_id, "remain-on-exit", "on"])
        .status();
}

fn best_effort_disable_tmux_window_auto_rename(window_id: &str) {
    let _ = tmux_command()
        .args([
            "set-window-option",
            "-t",
            window_id,
            "automatic-rename",
            "off",
        ])
        .status();
    let _ = tmux_command()
        .args(["set-window-option", "-t", window_id, "allow-rename", "off"])
        .status();
}

/// Sanitize a name for use as a tmux window title.
///
/// Replaces characters that tmux disallows or that interfere with tmux
/// target parsing (`.` and `:`) with underscores, and truncates to 80
/// characters to keep `Ctrl+B w` listings readable.
fn sanitize_tmux_window_name(name: &str) -> String {
    name.chars()
        .map(|c| if c == '.' || c == ':' { '_' } else { c })
        .take(TMUX_WINDOW_TITLE_MAX_CHARS)
        .collect()
}

fn tmux_task_window_title(params: &TaskLaunchParams, session_id: &str) -> String {
    let suffix = &session_id[session_id.len().saturating_sub(4)..];
    let repo_name = Path::new(params.repository())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .trim();
    let branch = params.branch().trim();
    let summary = params.title().map(str::trim).filter(|title| !title.is_empty());

    let mut parts = vec![format!("ah-task-{suffix}")];
    if !repo_name.is_empty() {
        parts.push(repo_name.to_string());
    }
    if !branch.is_empty() {
        parts.push(branch.to_string());
    }
    parts.push("F1".to_string());
    if let Some(summary) = summary {
        parts.push(summary.to_string());
    }

    parts.join(" | ")
}

/// Rename a tmux window to a human-readable task title.
fn best_effort_rename_tmux_window(window_id: &str, name: &str) {
    let safe_name = sanitize_tmux_window_name(name);
    let _ = tmux_command().args(["rename-window", "-t", window_id, &safe_name]).status();
}

fn best_effort_set_tmux_window_background(window_id: &str) {
    // Some agent CLIs (notably Codex) render background colours only behind drawn characters.
    // When the window background is left as the terminal default, "empty" lines can show up as
    // black, producing distracting stripes between rendered content. We set a dark-grey
    // background to match Codex's default UI background (ANSI 256 colour 238).
    let _ = tmux_command()
        .args([
            "set-window-option",
            "-t",
            window_id,
            "window-style",
            TMUX_TASKS_WINDOW_BG_STYLE,
        ])
        .status();
    let _ = tmux_command()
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
    let _ = tmux_command()
        .args(["set-option", "-t", session_target, "mouse", "on"])
        .status();

    // Ensure sufficient scrollback in task windows so copy-mode has useful history
    // even for verbose agent output.
    let _ = tmux_command()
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
    task_manager_socket_path: std::path::PathBuf,
    /// Single shared socket listener for all recording tasks
    shared_listener: Arc<TokioMutex<Option<TaskManagerListener>>>,
    /// Broadcast channels for distributing events to task subscribers
    event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
    /// Watch channels for latest-value task status (never lags, unlike broadcast).
    /// Subscribers always see the most recent status even after broadcast Lagged errors.
    status_watchers: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>>,
    /// Channels for sending control/input messages back to recorders
    recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    /// Tracks sessions for which a stop was requested so we can map exit into Cancelled.
    stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
    /// Flag to track if the accept loop is running
    accept_loop_running: Arc<Mutex<bool>>,
    /// Handle to the accept loop task
    accept_loop_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    /// Optional snapshot provider for COW workspace isolation (arena mode).
    /// When present, each arena agent gets its own copy-on-write filesystem branch
    /// so they can't interfere with each other's file changes.
    snapshot_provider: Option<Arc<dyn ah_fs_snapshots_traits::FsSnapshotProvider>>,
    /// Active COW workspaces keyed by session ID, for cleanup on keep/cancel.
    arena_workspaces: Arc<Mutex<HashMap<String, ah_fs_snapshots_traits::PreparedWorkspace>>>,
}

impl<M> GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    fn is_terminal_task_state(state: TaskState) -> bool {
        matches!(
            state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        )
    }

    fn is_terminal_session_status(status: &str) -> bool {
        matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "completed" | "failed" | "cancelled" | "merged" | "stopped"
        )
    }

    async fn clear_task_without_recorder(&self, task_id: &str) -> Option<TaskStopResult> {
        if let Some(watcher) = self.task_status_watcher(task_id) {
            let status = *watcher.borrow();
            if Self::is_terminal_task_state(status) {
                tracing::info!(
                    session_id = %task_id,
                    status = ?status,
                    "clear_task treating missing recorder as already-terminal session"
                );
                return Some(TaskStopResult::Success);
            }
        }

        let tenant = TenantContext::default();
        let session_store = SessionStore::new(self.db_manager.database().pool(), &tenant);
        match session_store.get(task_id).await {
            Ok(Some(session)) if Self::is_terminal_session_status(&session.status) => {
                tracing::info!(
                    session_id = %task_id,
                    status = %session.status,
                    "clear_task treating missing recorder as already-terminal persisted session"
                );
                Some(TaskStopResult::Success)
            }
            Ok(Some(_)) | Ok(None) => None,
            Err(error) => Some(TaskStopResult::Failure {
                error: format!(
                    "Failed to load session {} while clearing: {}",
                    task_id, error
                ),
            }),
        }
    }

    /// Update the MCP config path for the agent executor
    pub fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.agent_executor.set_mcp_config_path(mcp_config_path);
    }

    /// Create or switch to a git branch in the given workspace directory.
    ///
    /// This is a helper for arena mode workspace isolation to ensure each session
    /// gets its own git branch even when branching from a snapshot.
    ///
    /// # Arguments
    /// * `workspace_path` - Path to the workspace directory (must contain a git repo)
    /// * `branch_name` - Name for the git branch (typically a session ID)
    /// * `base_branch` - Optional base branch name to branch from
    ///
    /// # Returns
    /// * `Ok(())` if the branch was created/checked out successfully
    /// * `Err` if git operations failed
    fn create_git_branch_in_workspace(
        workspace_path: &Path,
        branch_name: &str,
        base_branch: &str,
    ) -> anyhow::Result<()> {
        use std::process::Command;

        // Check if we're in a git repository
        let git_check = Command::new("git")
            .args(["rev-parse", "--git-dir"])
            .current_dir(workspace_path)
            .output()
            .map_err(|e| anyhow::anyhow!("Failed to check git repository: {}", e))?;

        if !git_check.status.success() {
            anyhow::bail!(
                "Directory {} is not a git repository",
                workspace_path.display()
            );
        }

        let status_check = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(workspace_path)
            .output()
            .map_err(|e| anyhow::anyhow!("Failed to check git status: {}", e))?;

        let status_output = String::from_utf8_lossy(&status_check.stdout);
        let uncommitted_changes: Vec<&str> =
            status_output.lines().filter(|line| !line.starts_with("??")).collect();

        if !uncommitted_changes.is_empty() {
            tracing::warn!(
                workspace = %workspace_path.display(),
                branch = %branch_name,
                change_count = uncommitted_changes.len(),
                "Arena workspace contains tracked modifications; attempting branch creation anyway"
            );
        }

        // Check if the branch already exists
        let branch_exists = Command::new("git")
            .args([
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}", branch_name),
            ])
            .current_dir(workspace_path)
            .output()
            .map_err(|e| anyhow::anyhow!("Failed to check if branch exists: {}", e))?;

        if branch_exists.status.success() {
            // Branch exists, check it out
            let checkout = Command::new("git")
                .args(["checkout", branch_name])
                .current_dir(workspace_path)
                .output()
                .map_err(|e| anyhow::anyhow!("Failed to checkout existing branch: {}", e))?;

            if !checkout.status.success() {
                let stderr = String::from_utf8_lossy(&checkout.stderr);
                anyhow::bail!("Failed to checkout branch '{}': {}", branch_name, stderr);
            }

            tracing::info!(
                branch = %branch_name,
                workspace = %workspace_path.display(),
                "Checked out existing git branch in arena workspace"
            );
        } else {
            // Branch doesn't exist, create and checkout from base branch
            let mut create_args = vec!["checkout", "-b", branch_name];
            if !base_branch.is_empty() {
                create_args.push(base_branch);
            }

            let create = Command::new("git")
                .args(&create_args)
                .current_dir(workspace_path)
                .output()
                .map_err(|e| anyhow::anyhow!("Failed to create new branch: {}", e))?;

            if !create.status.success() {
                let stderr = String::from_utf8_lossy(&create.stderr);
                anyhow::bail!(
                    "Failed to create branch '{}' from '{}': {}",
                    branch_name,
                    if base_branch.is_empty() {
                        "HEAD"
                    } else {
                        base_branch
                    },
                    stderr
                );
            }

            tracing::info!(
                branch = %branch_name,
                base_branch = if base_branch.is_empty() { "HEAD" } else { base_branch },
                workspace = %workspace_path.display(),
                "Created and checked out new git branch in arena workspace"
            );
        }

        Ok(())
    }

    /// Create a new generic local task manager with the specified multiplexer.
    ///
    /// If `snapshot_provider` is `Some`, arena-mode launches will use COW workspace
    /// isolation so each agent gets its own copy-on-write filesystem branch.
    /// If `None`, arena mode still works but both agents share the same directory
    /// (the current behavior).
    pub async fn new(
        config: crate::AgentExecutionConfig,
        multiplexer: M,
        tui_user_shell: Option<String>,
    ) -> anyhow::Result<Self> {
        Self::new_with_snapshot_provider(config, multiplexer, tui_user_shell, None).await
    }

    /// Create a new local task manager with an optional snapshot provider for COW isolation.
    pub async fn new_with_snapshot_provider(
        config: crate::AgentExecutionConfig,
        multiplexer: M,
        tui_user_shell: Option<String>,
        snapshot_provider: Option<Arc<dyn ah_fs_snapshots_traits::FsSnapshotProvider>>,
    ) -> anyhow::Result<Self> {
        let agent_executor = std::sync::Arc::new(crate::AgentExecutor::new(config));
        let db_manager = DatabaseManager::new().await?;
        let multiplexer = AwMultiplexer::new(multiplexer);
        let task_manager_socket_path = unique_task_manager_socket_path();
        let shared_listener = Arc::new(TokioMutex::new(None));
        let event_senders = Arc::new(Mutex::new(HashMap::new()));
        let status_watchers = Arc::new(Mutex::new(HashMap::new()));
        let recorder_senders = Arc::new(Mutex::new(HashMap::new()));
        let stop_requested_sessions = Arc::new(Mutex::new(HashSet::new()));
        let accept_loop_running = Arc::new(Mutex::new(false));
        let accept_loop_handle = Arc::new(Mutex::new(None));
        let shared_tasks_window = Arc::new(Mutex::new(None));
        let arena_workspaces = Arc::new(Mutex::new(HashMap::new()));
        Ok(Self {
            agent_executor,
            db_manager,
            multiplexer,
            tui_user_shell,
            shared_tasks_window,
            task_manager_socket_path,
            shared_listener,
            event_senders,
            status_watchers,
            recorder_senders,
            stop_requested_sessions,
            accept_loop_running,
            accept_loop_handle,
            snapshot_provider,
            arena_workspaces,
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

        let socket_path = self.task_manager_socket_path.clone();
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
        let status_watchers = Arc::clone(&self.status_watchers);
        let recorder_senders = Arc::clone(&self.recorder_senders);
        let stop_requested_sessions = Arc::clone(&self.stop_requested_sessions);
        let accept_loop_running = Arc::clone(&self.accept_loop_running);

        // Start the accept loop
        let handle = tokio::spawn(async move {
            Self::run_accept_loop(
                shared_listener,
                event_senders,
                status_watchers,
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
        status_watchers: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>>,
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
                    let status_watchers = Arc::clone(&status_watchers);
                    let recorder_senders = Arc::clone(&recorder_senders);
                    let stop_requested_sessions = Arc::clone(&stop_requested_sessions);

                    // Handle this connection concurrently by spawning a new task
                    tokio::spawn(Self::handle_recorder_connection(
                        stream,
                        event_senders,
                        status_watchers,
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
        status_watchers: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>>,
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
                tracing::warn!(session_id = %session_id, error = %e, "Recorder socket read error, ending session handler");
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
                            // Update the watch channel so lagged receivers can recover
                            if let Ok(watchers) = status_watchers.lock() {
                                if let Some(watch_tx) = watchers.get(&session_id) {
                                    let _ = watch_tx.send(*status);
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
                    // DIAGNOSTIC: log every PtyData chunk received
                    tracing::debug!(
                        session_id = %session_id,
                        data_len = data.len(),
                        "PtyData chunk received"
                    );
                    // Convert raw PTY bytes into best-effort plaintext log lines so the dashboard
                    // can display "last N lines" live activity, even when no structured
                    // SessionEvent::Log events are emitted by the agent.
                    for line in pty_lines.push(&data) {
                        // DIAGNOSTIC: log every full line extracted
                        tracing::debug!(
                            session_id = %session_id,
                            line_len = line.len(),
                            line_preview = %safe_preview(&line, 120),
                            "PTY full line extracted"
                        );
                        let _ = sender.send(SessionEvent::Log {
                            level: LogLevel::Info,
                            message: line.clone(),
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        // Classify the PTY line for idle/active status transitions and
                        // emit a Status event upstream so the TUI does not need to
                        // re-parse log lines with its own heuristics.
                        let prev_for_diag = pty_classifier.previous_line_preview();
                        if let Some(new_state) = pty_classifier.classify_line(&line) {
                            tracing::info!(
                                session_id = %session_id,
                                new_state = ?new_state,
                                line_len = line.len(),
                                line_preview = %safe_preview(&line, 120),
                                prev_line = %prev_for_diag,
                                "PTY status transition (full line)"
                            );
                            if let Ok(watchers) = status_watchers.lock() {
                                if let Some(watch_tx) = watchers.get(&session_id) {
                                    let _ = watch_tx.send(new_state);
                                }
                            }
                            let _ = sender.send(SessionEvent::Status {
                                status: new_state,
                                ts: Utc::now(),
                            });
                        }
                    }

                    // Some interactive UIs (including Codex) keep the prompt/status line without
                    // trailing newline while idle. Emit relevant partial status lines so the
                    // dashboard can transition Running <-> Idle without waiting for process exit.
                    if let Some((line, is_repeat)) = pty_lines.maybe_partial_status_line() {
                        // DIAGNOSTIC: log every partial line extracted
                        tracing::debug!(
                            session_id = %session_id,
                            line_len = line.len(),
                            is_repeat,
                            line_preview = %safe_preview(&line, 120),
                            "PTY partial line extracted"
                        );
                        // Only emit Log events for non-repeat partials to avoid
                        // flooding the dashboard with duplicate lines.
                        if !is_repeat {
                            let _ = sender.send(SessionEvent::Log {
                                level: LogLevel::Info,
                                message: line.clone(),
                                tool_execution_id: None,
                                ts: Utc::now(),
                            });
                        }
                        let prev_for_diag = pty_classifier.previous_line_preview();
                        // Use the repeat-aware classifier when the partial content
                        // is identical to the previous one (stable screen = idle).
                        let new_state = if is_repeat {
                            pty_classifier.classify_repeat_partial_line(&line)
                        } else {
                            pty_classifier.classify_partial_line(&line)
                        };
                        if let Some(new_state) = new_state {
                            tracing::info!(
                                session_id = %session_id,
                                new_state = ?new_state,
                                is_repeat,
                                line_len = line.len(),
                                line_preview = %safe_preview(&line, 120),
                                prev_line = %prev_for_diag,
                                "PTY status transition (partial line)"
                            );
                            if let Ok(watchers) = status_watchers.lock() {
                                if let Some(watch_tx) = watchers.get(&session_id) {
                                    let _ = watch_tx.send(new_state);
                                }
                            }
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
                        // Log to tracing so death events appear in the structured log
                        // file, not just the TUI mpsc channel.
                        match status {
                            TaskState::Completed => tracing::info!(
                                session_id = %session_id,
                                exit_code = code,
                                "Agent PtyExit: {}",
                                message
                            ),
                            TaskState::Cancelled => tracing::info!(
                                session_id = %session_id,
                                exit_code = code,
                                "Agent PtyExit: {}",
                                message
                            ),
                            _ => tracing::error!(
                                session_id = %session_id,
                                exit_code = code,
                                "Agent PtyExit: {}",
                                message
                            ),
                        }
                        let _ = sender.send(SessionEvent::Log {
                            level,
                            message,
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        if let Ok(watchers) = status_watchers.lock() {
                            if let Some(watch_tx) = watchers.get(&session_id) {
                                let _ = watch_tx.send(status);
                            }
                        }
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
                        // Log to tracing so death events appear in the structured log
                        // file, not just the TUI mpsc channel.
                        match status {
                            TaskState::Completed => tracing::info!(
                                session_id = %session_id,
                                exit_code = code,
                                "Agent ExitStatus: {}",
                                message
                            ),
                            TaskState::Cancelled => tracing::info!(
                                session_id = %session_id,
                                exit_code = code,
                                "Agent ExitStatus: {}",
                                message
                            ),
                            _ => tracing::error!(
                                session_id = %session_id,
                                exit_code = code,
                                "Agent ExitStatus: {}",
                                message
                            ),
                        }
                        let _ = sender.send(SessionEvent::Log {
                            level,
                            message,
                            tool_execution_id: None,
                            ts: Utc::now(),
                        });
                        if let Ok(watchers) = status_watchers.lock() {
                            if let Some(watch_tx) = watchers.get(&session_id) {
                                let _ = watch_tx.send(status);
                            }
                        }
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
            // Log to tracing so death events appear in the structured log file.
            // This is the safety-net fallback — the recorder socket closed before
            // sending a PtyExit or ExitStatus message.
            match status {
                TaskState::Cancelled => tracing::warn!(
                    session_id = %session_id,
                    "Agent socket fallback: {}",
                    message
                ),
                _ => tracing::error!(
                    session_id = %session_id,
                    "Agent socket fallback: {}",
                    message
                ),
            }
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
        // Alias for HEAD-originated code paths (arena snapshot, session cwd, etc.)
        let current_dir = starting_dir.clone();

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
            // Skip if value is "disable" or empty, as these mean no explicit provider selection
            if let Some(fs_snapshots) = params.fs_snapshots() {
                let trimmed = fs_snapshots.trim();
                if !trimmed.is_empty() && trimmed != "disable" {
                    tracing::debug!("Adding --fs-snapshots flag with value: {}", trimmed);
                    cmd_args.push("--fs-snapshots".to_string());
                    cmd_args.push(trimmed.to_string());
                } else {
                    tracing::debug!(
                        "Skipping --fs-snapshots flag (value is '{}', which means auto-detect)",
                        fs_snapshots
                    );
                }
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
                return TaskLaunchResult::Failure {
                    error: format_workspace_prepare_failure_details(
                        &output.status.to_string(),
                        &output.stdout,
                        &output.stderr,
                    ),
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

        // Detect arena-like launch: exactly 2 sessions from 2 different agent providers.
        let total_sessions: usize = params.models().iter().map(|m| m.count).sum();
        let is_arena_like = total_sessions == 2
            && params.models().len() == 2
            && params.models().iter().all(|m| m.count == 1)
            && params.models()[0].agent.software != params.models()[1].agent.software;

        // Resolve the arena workspace isolation mode from launch parameters.
        // Default to CowOverlay when not explicitly set (preserves previous behaviour).
        // InPlace means "no isolation" — skip the snapshot/workspace creation entirely.
        let arena_ws_mode = params
            .arena_workspace_mode()
            .unwrap_or(ah_fs_snapshots_traits::WorkingCopyMode::CowOverlay);

        // For arena launches with a snapshot provider, create a base snapshot from the
        // working directory so we can branch per-session below.
        let arena_base_snapshot = if is_arena_like
            && arena_ws_mode != ah_fs_snapshots_traits::WorkingCopyMode::InPlace
        {
            if let Some(provider) = &self.snapshot_provider {
                match provider.prepare_writable_workspace(&current_dir, arena_ws_mode) {
                    Ok(base_ws) => match provider.snapshot_now(&base_ws, Some("arena-base")) {
                        Ok(snap) => {
                            tracing::info!(
                                snapshot_id = %snap.id,
                                "Created base snapshot for arena COW isolation"
                            );
                            Some((snap, provider.clone()))
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "Failed to create arena base snapshot; falling back to shared directory"
                            );
                            None
                        }
                    },
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "Failed to prepare arena base workspace; falling back to shared directory"
                        );
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // Launch a task for each model instance (respecting count).
        // session_plans: Vec<(session_id, command, per_session_cwd)>
        let mut launched_task_ids = Vec::new();
        let mut launched_working_dirs = Vec::new();
        let mut errors = Vec::new();
        let mut global_instance_index = 0;
        let mut session_plans: Vec<(String, String, std::path::PathBuf)> = Vec::new();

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
                    let name = self.task_manager_socket_path.to_string_lossy().to_string();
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
                        // Buffer size of 1000 events — large enough to avoid Lagged errors
                        // when multiple concurrent agents produce high-volume PTY output.
                        // Each event is relatively small (Status, Log, FileEdit, etc.) so
                        // 1000 entries per session is well within memory budget.
                        let (tx, _rx) = broadcast::channel(1000);
                        event_senders.insert(session_id.clone(), tx);
                    }

                    // Create watch channel for latest-value status (never lags).
                    // Receivers always see the most recent TaskState even if they
                    // missed broadcast events due to Lagged errors.
                    {
                        let mut watchers = self.status_watchers.lock().unwrap();
                        let (watch_tx, _) = tokio::sync::watch::channel(TaskState::Running);
                        watchers.insert(session_id.clone(), watch_tx);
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
                            let mut watchers = self.status_watchers.lock().unwrap();
                            watchers.remove(&session_id);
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

                // For arena launches with workspace isolation, branch from the base
                // snapshot to give this session its own writable workspace.
                let session_cwd = if let Some((ref snap, ref provider)) = arena_base_snapshot {
                    match provider.branch_from_snapshot(snap, arena_ws_mode) {
                        Ok(workspace) => {
                            let exec_path = workspace.exec_path.clone();
                            tracing::info!(
                                session_id = %session_id,
                                exec_path = %exec_path.display(),
                                "Created COW branch for arena session"
                            );

                            // Create git branch for this session using the session_id
                            // This ensures each arena session has its own isolated git branch
                            if let Err(e) = Self::create_git_branch_in_workspace(
                                &exec_path,
                                &session_id,
                                params.branch(),
                            ) {
                                tracing::error!(
                                    error = %e,
                                    session_id = %session_id,
                                    exec_path = %exec_path.display(),
                                    "Failed to create git branch in arena session workspace"
                                );
                                // Continue anyway - workspace is still usable without branch isolation
                            }

                            let mut workspaces = self.arena_workspaces.lock().unwrap();
                            workspaces.insert(session_id.clone(), workspace);
                            exec_path
                        }
                        Err(e) => {
                            tracing::warn!(
                                session_id = %session_id,
                                error = %e,
                                "Failed to create COW branch; using shared directory"
                            );
                            current_dir.clone()
                        }
                    }
                } else {
                    current_dir.clone()
                };

                session_plans.push((session_id, agent_cmd_inner, session_cwd));
            }
        }

        if let Some(shell_template) = self.tui_user_shell.as_deref() {
            let resolved = resolve_user_shell(Some(shell_template), &current_dir);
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

        // Resolve the real user HOME from the OS passwd database, not from $HOME.
        // When Agent Harbor is launched inside a sandboxed environment (e.g., Claude Code
        // sets HOME to its agent sandbox), $HOME points to the sandbox directory rather
        // than the real OS user home. Forwarding the real home ensures agent CLIs can
        // find their stored credentials and that build_home_dir() in start.rs creates
        // agent homes under the correct ~/.agent-harbor/.
        if let Some(real_home) = crate::user_home::resolve_real_user_home() {
            push_env("HOME", real_home.to_string_lossy().to_string());
        } else if let Ok(env_home) = std::env::var("HOME") {
            // Fall back to $HOME if passwd lookup fails entirely.
            push_env("HOME", env_home);
        }

        for key in [
            // User/session identity and config roots (required for agent CLIs that store login
            // state under HOME/XDG directories, e.g. Claude Code).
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
        // total_sessions was computed earlier for arena detection.
        // Disable shared-window mode: each agent gets its own dedicated tmux window (tab)
        // so agents always appear fullscreen instead of in split-screen layouts.
        // The shared-window code path is kept dormant for potential future use.
        let use_shared_tasks_window = false;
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

        for (session_id, agent_cmd_inner, session_cwd) in session_plans {
            // Use per-session cwd when COW isolation is active, otherwise current_dir.
            let effective_cwd = &session_cwd;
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
                                        cwd: Some(effective_cwd),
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
                                    cwd: Some(effective_cwd),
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
                                        cwd: Some(effective_cwd),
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
                        best_effort_set_tmux_pane_remain_on_exit(&first_agent_pane);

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
                    working_dir: effective_cwd,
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
                            working_dir: effective_cwd,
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
                            // Rename the window to the human-readable task title so that
                            // `Ctrl+B w` (tmux window list) shows meaningful descriptions
                            // instead of generic "ah-task-..." identifiers.
                            let window_title = tmux_task_window_title(&params, &session_id);
                            best_effort_rename_tmux_window(&layout_handle.window_id, &window_title);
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
                            best_effort_set_tmux_pane_remain_on_exit(&agent_pane);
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
                            let mut watchers = self.status_watchers.lock().unwrap();
                            watchers.remove(&session_id);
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
                    let mut watchers = self.status_watchers.lock().unwrap();
                    watchers.remove(&session_id);
                }
                continue;
            };

            let split_result = self.multiplexer.inner().split_pane(
                Some(active_window),
                split_source.as_ref(),
                split_direction,
                Some(50),
                &CommandOptions {
                    cwd: Some(effective_cwd),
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
                        best_effort_set_tmux_pane_remain_on_exit(&pane_id);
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
        let is_arena_like_launch = is_arena_like;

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
                (crate::WorkingCopyMode::Auto, Some(snapshot_id.clone()))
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

    fn task_status_watcher(
        &self,
        task_id: &str,
    ) -> Option<tokio::sync::watch::Receiver<TaskState>> {
        let watchers = self.status_watchers.lock().unwrap();
        watchers.get(task_id).map(|tx| tx.subscribe())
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
            if let Some(result) = self.clear_task_without_recorder(task_id).await {
                return result;
            }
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

    async fn cleanup_arena_workspace(&self, session_id: &str) -> Result<(), String> {
        let workspace = {
            let mut workspaces = self.arena_workspaces.lock().unwrap();
            workspaces.remove(session_id)
        };
        if let Some(workspace) = workspace {
            if let Some(provider) = &self.snapshot_provider {
                provider.cleanup(&workspace.cleanup_token).map_err(|e| {
                    format!(
                        "Failed to cleanup arena workspace for {}: {}",
                        session_id, e
                    )
                })?;
                tracing::info!(
                    session_id = %session_id,
                    cleanup_token = %workspace.cleanup_token,
                    "Cleaned up arena COW workspace"
                );
            }
        }
        Ok(())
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

        // Clean up the socket file
        let socket_path = self.task_manager_socket_path.clone();
        let _ = std::fs::remove_file(&socket_path);
    }
}

/// Type alias for the most common usage: GenericLocalTaskManager with a dynamic multiplexer
pub type LocalTaskManager = GenericLocalTaskManager<Box<dyn Multiplexer + Send + Sync>>;

#[cfg(test)]
mod tests {
    use super::{
        GenericLocalTaskManager, PtyLineExtractor, PtyStatusClassifier, expand_user_shell_template,
        format_workspace_prepare_failure_details, log_is_claude_code_completion_summary,
        log_is_claude_code_status_bar, log_is_user_prompt_line, partial_running_is_stale_artifact,
        resolve_user_shell,
    };
    use crate::SessionEvent;
    use crate::agent_executor::AgentExecutor;
    use crate::task_manager::TaskManager;
    use crate::task_manager_wire::TaskManagerMessage;
    use ah_domain_types::TaskState;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_mux_core::{
        CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
    };
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::Command;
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

    fn run_git(repo: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git command")
    }

    fn create_temp_git_repo() -> tempfile::TempDir {
        let temp_dir = tempfile::TempDir::new().expect("create temp directory");
        let repo = temp_dir.path();

        let init = run_git(repo, &["init"]);
        assert!(init.status.success(), "git init failed");

        let email = run_git(repo, &["config", "user.email", "test@example.com"]);
        assert!(email.status.success(), "git config user.email failed");

        let name = run_git(repo, &["config", "user.name", "Test User"]);
        assert!(name.status.success(), "git config user.name failed");

        let gpg = run_git(repo, &["config", "commit.gpgsign", "false"]);
        assert!(gpg.status.success(), "git config commit.gpgsign failed");

        std::fs::write(repo.join("README.md"), "# Test Repository\n").expect("write README");

        let add = run_git(repo, &["add", "README.md"]);
        assert!(add.status.success(), "git add failed");

        let commit = run_git(repo, &["commit", "-m", "Initial commit"]);
        assert!(commit.status.success(), "git commit failed");

        temp_dir
    }

    fn current_branch(repo: &Path) -> String {
        let output = run_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert!(output.status.success(), "git rev-parse failed");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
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
    fn workspace_prepare_failure_uses_json_stdout_message_when_stderr_is_empty() {
        let mut log =
            TestLog::new("workspace_prepare_failure_uses_json_stdout_message_when_stderr_is_empty");
        let message = format_workspace_prepare_failure_details(
            "exit status: 1",
            br#"{"code":1,"error":true,"message":"Provider error: Failed to create ZFS snapshot: out of space"}"#,
            b"",
        );
        let _ = writeln!(log.file, "message: {message}");

        assert!(
            message.starts_with(
                "Workspace preparation failed: Provider error: Failed to create ZFS snapshot: out of space"
            ),
            "JSON stdout message should lead the user-facing error so provider details survive task-card truncation: {message}"
        );
        assert!(
            message.contains("status=exit status: 1"),
            "status summary should still be retained alongside the provider-specific message: {message}"
        );
    }

    #[test]
    fn workspace_prepare_failure_includes_stderr_and_stdout_fallbacks() {
        let mut log =
            TestLog::new("workspace_prepare_failure_includes_stderr_and_stdout_fallbacks");
        let message = format_workspace_prepare_failure_details(
            "exit status: 42",
            b"plain stdout detail",
            b"plain stderr detail",
        );
        let _ = writeln!(log.file, "message: {message}");

        assert!(
            message.starts_with("Workspace preparation failed: plain stderr detail"),
            "stderr should lead the summarized error details when present: {message}"
        );
        assert!(
            message.contains("status=exit status: 42"),
            "status summary should still be preserved: {message}"
        );
        assert!(
            message.contains("stdout=plain stdout detail"),
            "stdout should also be surfaced when present: {message}"
        );
    }

    #[test]
    fn workspace_prepare_failure_uses_nested_error_message_when_present() {
        let mut log =
            TestLog::new("workspace_prepare_failure_uses_nested_error_message_when_present");
        let message = format_workspace_prepare_failure_details(
            "exit status: 1",
            br#"{"error":{"kind":"workspace_preparation","message":"Failed to create Btrfs snapshot: out of space"}}"#,
            b"",
        );
        let _ = writeln!(log.file, "message: {message}");

        assert!(
            message.starts_with(
                "Workspace preparation failed: Failed to create Btrfs snapshot: out of space"
            ),
            "nested JSON error.message should be extracted so provider-specific snapshot failures remain visible in the dashboard: {message}"
        );
        assert!(
            message.contains("status=exit status: 1"),
            "nested-message summaries should still preserve the process status: {message}"
        );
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
        let repeat = extractor.maybe_partial_status_line();

        let _ = writeln!(log.file, "lines: {lines:?}");
        let _ = writeln!(log.file, "partial: {partial:?}");
        let _ = writeln!(log.file, "repeat: {repeat:?}");

        assert!(
            lines.is_empty(),
            "status-only partial line should not require newline"
        );
        assert_eq!(
            partial,
            Some(("? for shortcuts 100% context left".to_string(), false)),
            "expected first partial status line emission (not a repeat)"
        );
        assert_eq!(
            repeat,
            Some(("? for shortcuts 100% context left".to_string(), true)),
            "expected second call to return the same line flagged as repeat"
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
            Some(("? for shortcuts 100% context left".to_string(), false)),
        );
        assert_eq!(
            flushed,
            vec!["? for shortcuts 100% context left".to_string()],
            "newline flush should emit the completed line"
        );
        assert_eq!(
            second_partial,
            Some(("? for shortcuts 100% context left".to_string(), false)),
            "after newline flush, the same partial status line is no longer a repeat"
        );
    }

    #[test]
    fn pty_line_extractor_keeps_tail_when_partial_buffer_exceeds_limit() {
        let mut log =
            TestLog::new("pty_line_extractor_keeps_tail_when_partial_buffer_exceeds_limit");
        let mut extractor = PtyLineExtractor::default();

        let mut oversized = "x".repeat(5000);
        oversized.push_str("› Implement {feature}100% contex");

        let lines = extractor.push(oversized.as_bytes());
        let partial = extractor.maybe_partial_status_line();

        let _ = writeln!(
            log.file,
            "partial_len: {:?}",
            partial.as_ref().map(|(l, _)| l.len())
        );
        let _ = writeln!(log.file, "partial: {partial:?}");

        assert!(
            lines.is_empty(),
            "oversized partial should not emit full lines"
        );
        let (line, _is_repeat) =
            partial.expect("expected partial status line from oversized input");
        assert!(
            line.contains("› Implement {feature}"),
            "tail-preserving truncation should keep prompt marker region"
        );
        assert!(
            line.contains("100% contex"),
            "tail-preserving truncation should keep truncated context hint"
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

    #[tokio::test]
    async fn launch_commands_render_per_model_agent_and_model() {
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
        .await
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
        .await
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
            crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
    /// With shared window mode disabled, each single-agent launch should get its own
    /// dedicated tmux window. This test verifies that three sequential launches produce
    /// three separate windows with no split_pane calls (each window has a single pane).
    async fn tmux_per_task_windows_avoid_stale_split_targets() {
        let mut log = TestLog::new("tmux_per_task_windows_avoid_stale_split_targets");

        #[derive(Clone, Default, Debug)]
        struct SharedState {
            open_window_calls: usize,
            open_window_titles: Vec<String>,
            split_calls: usize,
        }

        #[derive(Clone, Default)]
        struct PerTaskMux {
            state: std::sync::Arc<std::sync::Mutex<SharedState>>,
        }

        impl PerTaskMux {
            fn snapshot(&self) -> SharedState {
                self.state.lock().expect("state lock").clone()
            }
        }

        impl Multiplexer for PerTaskMux {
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
                let title = opts.title.unwrap_or("").to_string();
                state.open_window_titles.push(title);
                Ok(format!("sess:{}", state.open_window_calls))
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
                let mut state = self.state.lock().expect("state lock");
                state.split_calls += 1;
                Ok(format!("pane-{}", state.split_calls))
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
                Ok(vec!["pane-0".to_string()])
            }
        }

        let mux = PerTaskMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .await
        .expect("create local task manager");

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = crate::task_manager::StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        for task_id in ["task-1", "task-2", "task-3"] {
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(starting_point.clone())
                .working_copy_mode(crate::WorkingCopyMode::InPlace)
                .description("per-task window test".to_string())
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
                crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
            snapshot.open_window_calls, 3,
            "each single-agent launch should open its own dedicated window"
        );
        assert_eq!(
            snapshot.split_calls, 0,
            "per-task windows should not require split_pane calls"
        );
        assert!(
            snapshot.open_window_titles.iter().all(|title| title.starts_with("ah-task-")),
            "per-task windows should use the ah-task-<id> naming prefix"
        );
    }

    #[tokio::test]
    /// With shared window mode disabled, multiple sequential single-agent launches
    /// should each get a dedicated window. No shared window rotation should occur.
    async fn tmux_per_task_windows_no_shared_rotation_needed() {
        let mut log = TestLog::new("tmux_per_task_windows_no_shared_rotation_needed");

        #[derive(Clone, Debug, Default)]
        struct State {
            open_window_calls: usize,
            open_window_titles: Vec<String>,
            split_calls: usize,
        }

        #[derive(Clone, Default)]
        struct PerTaskMux {
            state: std::sync::Arc<std::sync::Mutex<State>>,
        }

        impl PerTaskMux {
            fn snapshot(&self) -> State {
                self.state.lock().expect("state lock").clone()
            }
        }

        impl Multiplexer for PerTaskMux {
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
                let title = opts.title.unwrap_or("").to_string();
                state.open_window_titles.push(title);
                Ok(format!("sess:{}", state.open_window_calls))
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
                let mut state = self.state.lock().expect("state lock");
                state.split_calls += 1;
                Ok(format!("pane-{}", state.split_calls))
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
                Ok(vec!["pane-0".to_string()])
            }
        }

        let mux = PerTaskMux::default();
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            mux.clone(),
            None,
        )
        .await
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
                .description("per-task window test".to_string())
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
                crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
            snapshot.open_window_calls, 2,
            "each single-agent launch should open its own dedicated window"
        );
        assert_eq!(
            snapshot.split_calls, 0,
            "per-task windows should not require split_pane calls"
        );
        assert!(
            snapshot.open_window_titles.iter().all(|title| title.starts_with("ah-task-")),
            "per-task windows should use the ah-task-<id> naming prefix"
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
        .await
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
            crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
            crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
        // With shared window mode disabled, the single launch should create its own
        // dedicated per-task window (ah-task-<id>) instead of a shared ah-tasks window.
        assert!(
            snapshot.open_window_titles.iter().any(|title| title.starts_with("ah-task-")),
            "single launch after arena should create a dedicated per-task window"
        );
        // Arena + single = at least 2 windows (arena gets 1 dedicated, single gets 1 dedicated)
        assert!(
            snapshot.open_window_titles.len() >= 2,
            "expected at least 2 windows (arena + single), got {}",
            snapshot.open_window_titles.len()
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
        .await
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
                crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
        // With shared window mode disabled, each launch should open its own dedicated window.
        assert_eq!(
            snapshot.open_window_titles.len(),
            6,
            "repeated single launches should each open a dedicated per-task window"
        );
        assert!(
            snapshot.open_window_titles.iter().all(|title| title.starts_with("ah-task-")),
            "all per-task windows should use the ah-task-<id> naming prefix"
        );
        // No split_pane calls should occur (each task has its own single-pane window).
        assert!(
            snapshot.split_targets.is_empty(),
            "per-task windows should not require split_pane calls"
        );

        #[cfg(unix)]
        {
            let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
            let _ = writeln!(log.file, "tmux log:\n{tmux_log}");
            // Per-task windows should each have background style set.
            assert!(
                tmux_log.contains("window-style bg=colour238"),
                "expected per-task window style to be set (tmux log: {})",
                fake_tmux_log.display()
            );
            assert!(
                tmux_log.contains("window-active-style bg=colour238"),
                "expected per-task active style to be set (tmux log: {})",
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
        .await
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
            crate::task_manager::TaskLaunchResult::Success { session_ids, .. } => {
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
        .await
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

    /// Verifies that prefer_user_bin_dirs_in_path() promotes the user's
    /// ~/.local/bin to the front of PATH.
    ///
    /// Uses `_AH_TEST_HOME` to redirect `resolve_real_user_home()` into a
    /// writable temp directory. This avoids depending on the real passwd
    /// home being writable — on NixOS CI runners, the passwd home may live
    /// on a read-only filesystem (error code 30, EROFS).
    #[test]
    fn prefer_user_bin_dirs_in_path_promotes_local_bin() {
        let mut log = TestLog::new("prefer_user_bin_dirs_in_path_promotes_local_bin");

        // Use a temp dir as the test home so we control the filesystem
        // layout regardless of the CI runner's passwd home permissions.
        let tmp = tempfile::TempDir::new().expect("create temp dir");
        let home = tmp.path().to_path_buf();

        // Redirect resolve_real_user_home() to our writable temp dir.
        let original_test_home = std::env::var("_AH_TEST_HOME").ok();
        std::env::set_var("_AH_TEST_HOME", &home);

        // Create ~/.local/bin inside the temp home.
        let local_bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).expect("create ~/.local/bin in temp home");

        let original = format!(
            "/nix/store/some/bin:/usr/bin:{}",
            local_bin.to_string_lossy()
        );

        let rewritten = super::prefer_user_bin_dirs_in_path(&original);

        // Restore _AH_TEST_HOME before assertions (cleanup on panic is
        // best-effort but the temp dir will be dropped regardless).
        match original_test_home {
            Some(val) => std::env::set_var("_AH_TEST_HOME", val),
            None => std::env::remove_var("_AH_TEST_HOME"),
        }

        let _ = writeln!(log.file, "original: {original}");
        let _ = writeln!(log.file, "rewritten: {rewritten}");

        let preferred_str = local_bin.to_string_lossy().to_string();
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

    #[test]
    fn create_git_branch_in_workspace_allows_dirty_prepared_workspace() {
        let mut log =
            TestLog::new("create_git_branch_in_workspace_allows_dirty_prepared_workspace");
        let repo = create_temp_git_repo();
        let repo_path = repo.path();

        std::fs::write(repo_path.join("README.md"), "# Dirty change\n").expect("modify README");

        GenericLocalTaskManager::<NoopMux>::create_git_branch_in_workspace(
            repo_path,
            "arena-dirty-ok",
            "",
        )
        .expect("arena workspace should still branch with dirty tracked changes");

        let status = run_git(repo_path, &["status", "--porcelain"]);
        let status_text = String::from_utf8_lossy(&status.stdout).trim().to_string();
        let branch = current_branch(repo_path);
        let _ = writeln!(log.file, "branch: {branch}");
        let _ = writeln!(log.file, "status: {status_text}");

        assert_eq!(branch, "arena-dirty-ok");
        assert!(
            status_text.contains("README.md"),
            "dirty tracked change should remain after arena branch creation"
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
                Box::new(server),
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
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
                Box::new(server),
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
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

    /// Regression test: when a recorder sends ExitStatus with a non-zero code,
    /// the task manager must emit TaskState::Failed AND log via tracing so the
    /// death event appears in the structured log file (not just the TUI channel).
    /// See: 3 agents died silently on 2026-02-10 with zero tracing evidence.
    #[tokio::test]
    async fn nonzero_exit_status_marks_session_failed() {
        let mut log = TestLog::new("nonzero_exit_status_marks_session_failed");

        let (server, mut client) = tokio::net::UnixStream::pair().expect("unix pair");

        let session_id = "test-nonzero-exit".to_string();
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
                Box::new(server),
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                std::sync::Arc::clone(&recorder_senders),
                std::sync::Arc::clone(&stop_requested),
            ),
        );

        // Send session ID followed by a non-zero ExitStatus (simulating a crash).
        client
            .write_all(&(session_id.len() as u32).to_le_bytes())
            .await
            .expect("write len");
        client.write_all(session_id.as_bytes()).await.expect("write id");
        client
            .write_all(&TaskManagerMessage::ExitStatus(101).to_length_prefixed_bytes())
            .await
            .expect("write exit status");
        drop(client);

        let mut final_state = None;
        let mut log_message = None;
        for _ in 0..4 {
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("timeout waiting for event")
                .expect("recv event");
            let _ = writeln!(log.file, "event: {event:?}");
            match event {
                crate::task_manager::SessionEvent::Status { status, .. } => {
                    final_state = Some(status);
                    break;
                }
                crate::task_manager::SessionEvent::Log { message, .. } => {
                    log_message = Some(message);
                }
                _ => {}
            }
        }

        assert_eq!(
            final_state,
            Some(ah_domain_types::TaskState::Failed),
            "non-zero exit must produce Failed state"
        );
        assert!(
            log_message.as_deref().unwrap_or("").contains("101"),
            "log message should contain exit code: got {:?}",
            log_message
        );

        handler.await.expect("handler join");
    }

    /// Regression test: when a recorder disconnects WITHOUT sending ExitStatus
    /// or PtyExit, the task manager's safety-net fallback must emit
    /// TaskState::Failed AND log via tracing.
    /// See: 3 agents died silently on 2026-02-10 — the socket closed but no
    /// death event was written to the structured log.
    #[tokio::test]
    async fn recorder_disconnect_without_exit_marks_failed() {
        let mut log = TestLog::new("recorder_disconnect_without_exit_marks_failed");

        let (server, mut client) = tokio::net::UnixStream::pair().expect("unix pair");

        let session_id = "test-disconnect-no-exit".to_string();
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
                Box::new(server),
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                std::sync::Arc::clone(&recorder_senders),
                std::sync::Arc::clone(&stop_requested),
            ),
        );

        // Send session ID only, then immediately close the socket.
        // This simulates a recorder process being killed before it can send
        // PtyExit or ExitStatus.
        client
            .write_all(&(session_id.len() as u32).to_le_bytes())
            .await
            .expect("write len");
        client.write_all(session_id.as_bytes()).await.expect("write id");
        drop(client);

        let mut final_state = None;
        let mut log_message = None;
        for _ in 0..4 {
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("timeout waiting for event")
                .expect("recv event");
            let _ = writeln!(log.file, "event: {event:?}");
            match event {
                crate::task_manager::SessionEvent::Status { status, .. } => {
                    final_state = Some(status);
                    break;
                }
                crate::task_manager::SessionEvent::Log { message, .. } => {
                    log_message = Some(message);
                }
                _ => {}
            }
        }

        assert_eq!(
            final_state,
            Some(ah_domain_types::TaskState::Failed),
            "disconnect without exit must produce Failed state"
        );
        assert!(
            log_message
                .as_deref()
                .unwrap_or("")
                .contains("Recorder disconnected unexpectedly"),
            "log message should indicate unexpected disconnect: got {:?}",
            log_message
        );

        handler.await.expect("handler join");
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
            NoopMux,
            None,
        )
        .await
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
            NoopMux,
            None,
        )
        .await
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

    #[tokio::test]
    async fn clear_task_succeeds_for_terminal_watcher_without_recorder() {
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            NoopMux,
            None,
        )
        .await
        .expect("create local task manager");

        let session_id = "clear-terminal-watcher-session".to_string();
        let (watch_tx, _watch_rx) = tokio::sync::watch::channel(TaskState::Completed);
        manager
            .status_watchers
            .lock()
            .expect("status_watchers lock")
            .insert(session_id.clone(), watch_tx);

        let result = manager.clear_task(&session_id).await;
        assert!(
            matches!(result, crate::task_manager::TaskStopResult::Success),
            "expected missing recorder to be treated as success for terminal watcher state"
        );
    }

    #[tokio::test]
    async fn clear_task_succeeds_for_terminal_persisted_session_without_recorder() {
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            NoopMux,
            None,
        )
        .await
        .expect("create local task manager");

        let session_id = "clear-terminal-db-session".to_string();
        manager
            .db_manager
            .create_session(&ah_local_db::SessionRecord {
                id: session_id.clone(),
                task_id: None,
                repo_id: None,
                workspace_id: None,
                agent_id: None,
                runtime_id: None,
                multiplexer_kind: Some("tmux".to_string()),
                mux_session: None,
                mux_window: None,
                pane_left: None,
                pane_right: None,
                pid_agent: None,
                status: "completed".to_string(),
                log_path: None,
                workspace_path: None,
                started_at: chrono::Utc::now().to_rfc3339(),
                ended_at: Some(chrono::Utc::now().to_rfc3339()),
                agent_config: None,
                runtime_config: None,
            })
            .await
            .expect("persist session record");

        let result = manager.clear_task(&session_id).await;
        assert!(
            matches!(result, crate::task_manager::TaskStopResult::Success),
            "expected missing recorder to be treated as success for terminal persisted session"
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
                Box::new(server),
                std::sync::Arc::clone(&event_senders),
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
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
    fn pty_classifier_duplicate_active_lines_with_matching_signatures_stay_running() {
        let mut log = TestLog::new(
            "pty_classifier_duplicate_active_lines_with_matching_signatures_stay_running",
        );
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle first via answer + prompt
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle =
            classifier.classify_line("› Summarize recent commits? for shortcuts 100% context left");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Agent starts working: full line with activity
        let r_run = classifier
            .classify_line("• Searching codebase for recent commits (0s • esc to interrupt)");
        let _ = writeln!(log.file, "activity: {r_run:?}");
        assert_eq!(r_run, Some(TaskState::Running));

        // Two identical full lines containing both spinner and prompt hint (stale
        // active-work redraws). The second should NOT flip to Paused just because
        // the prompt signature matches — both lines are active renders.
        let merged_active = "⚠ Heads up• Working(3s • esc to interrupt)\
             › Summarize recent commits? for shortcuts 99% context left";
        let r1 = classifier.classify_line(merged_active);
        let _ = writeln!(log.file, "merged_active_1: {r1:?}");

        let r2 = classifier.classify_line(merged_active);
        let _ = writeln!(log.file, "merged_active_2: {r2:?}");
        assert_eq!(
            r2, None,
            "duplicate active lines with matching prompt signatures should NOT flip to Paused"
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

    #[test]
    fn pty_classifier_claude_status_bar_does_not_trigger_paused() {
        let mut log = TestLog::new("pty_classifier_claude_status_bar_does_not_trigger_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // The persistent status bar (starting with ⏵⏵) is UI chrome — it should
        // NOT trigger a Paused transition even though it contains "bypass permissions"
        // and "shift+tab to cycle".
        let line = "  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        let result = classifier.classify_line(line);
        let _ = writeln!(log.file, "status_bar: {result:?}");
        assert_eq!(
            result, None,
            "Claude Code status bar is UI chrome, should not trigger Paused"
        );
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
        let r2 = classifier.classify_line("─────────────────────────────────────────────────────");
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
        let r_active = classifier.classify_line("• Summarizing tests (0s • esc to interrupt)");
        let _ = writeln!(log.file, "active: {r_active:?}");
        assert_eq!(
            r_active,
            Some(TaskState::Running),
            "activity line after idle should resume Running"
        );
    }

    #[test]
    fn pty_classifier_bullet_activity_without_spinner_resumes_after_idle() {
        let mut log =
            TestLog::new("pty_classifier_bullet_activity_without_spinner_resumes_after_idle");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle via Codex answer + prompt hint
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Pure bullet activity line WITHOUT "esc to interrupt" or "Working(" markers.
        // This is the common pattern after a Codex reprompt when the agent starts
        // working but the PTY captures activity lines before the spinner overlay.
        let r_activity = classifier.classify_line("• Reading file src/main.rs");
        let _ = writeln!(log.file, "bullet_activity: {r_activity:?}");
        assert_eq!(
            r_activity,
            Some(TaskState::Running),
            "content-bearing bullet line after idle should resume to Running"
        );
    }

    #[test]
    fn pty_classifier_answer_bullet_after_idle_stays_paused() {
        let mut log = TestLog::new("pty_classifier_answer_bullet_after_idle_stays_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Wrapped-answer stale redraw after idle should NOT resume Running.
        let r_answer = classifier.classify_line(
            "• Rust is a systems programming language focused on safety and performance.",
        );
        let _ = writeln!(log.file, "answer_bullet_after_idle: {r_answer:?}");
        assert_eq!(
            r_answer, None,
            "assistant-answer bullet after idle should stay Paused"
        );
        assert_eq!(classifier.current_state, TaskState::Paused);
    }

    #[test]
    fn pty_classifier_bare_bullet_after_idle_stays_paused() {
        let mut log = TestLog::new("pty_classifier_bare_bullet_after_idle_stays_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Transition to idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Bare bullet character (stale redraw artifact) should NOT resume.
        let r_bare = classifier.classify_line("• ");
        let _ = writeln!(log.file, "bare_bullet: {r_bare:?}");
        assert_eq!(
            r_bare, None,
            "bare bullet without content after idle should stay Paused"
        );
    }

    #[test]
    fn pty_classifier_full_codex_cycle_one_running_one_paused() {
        let mut log = TestLog::new("pty_classifier_full_codex_cycle_one_running_one_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // ── First turn: agent produces answer then goes idle ──
        // Agent answer (no transition — already Running)
        let r1 = classifier.classify_line("• Hi. How can I help?");
        let _ = writeln!(log.file, "t1_answer: {r1:?}");
        assert_eq!(r1, None, "answer while Running should not re-emit Running");

        // Idle prompt
        let r2 = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "t1_idle: {r2:?}");
        assert_eq!(r2, Some(TaskState::Paused));

        // ── Second turn: user reprompts, agent works then goes idle again ──
        // Bullet activity line (reprompt activity without spinner)
        let r3 = classifier.classify_line("• Searching codebase for patterns");
        let _ = writeln!(log.file, "t2_activity: {r3:?}");
        assert_eq!(
            r3,
            Some(TaskState::Running),
            "bullet activity after idle → exactly one Running"
        );

        // More activity (already Running, no transition)
        let r4 = classifier.classify_line("• Found 5 matching files");
        let _ = writeln!(log.file, "t2_more_activity: {r4:?}");
        assert_eq!(r4, None, "already Running → no redundant transition");

        // Agent answer line (already Running, no transition)
        let r5 = classifier.classify_line("• Here are the results:");
        let _ = writeln!(log.file, "t2_answer: {r5:?}");
        assert_eq!(r5, None);

        // Idle prompt again
        let r6 = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 95% context left",
        );
        let _ = writeln!(log.file, "t2_idle: {r6:?}");
        assert_eq!(
            r6,
            Some(TaskState::Paused),
            "idle prompt after answer → exactly one Paused"
        );

        // Verify: exactly one Running and one Paused per turn cycle.
        let _ = writeln!(log.file, "PASS: one Running + one Paused per turn");
    }

    #[test]
    fn pty_classifier_same_codex_idle_prompt_after_reprompt_partial_marks_paused() {
        let mut log = TestLog::new(
            "pty_classifier_same_codex_idle_prompt_after_reprompt_partial_marks_paused",
        );
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // First turn completes and stores the default idle suggestion as the
        // last confirmed idle prompt signature.
        let _ = classifier.classify_line("• Hello world");
        let first_idle = classifier
            .classify_line("› Find and fix a bug in @filename? for shortcuts 100% context left");
        let _ = writeln!(log.file, "first_idle: {first_idle:?}");
        assert_eq!(first_idle, Some(TaskState::Paused));

        // Fresh reprompt starts a new turn.
        let reprompt = classifier.classify_line("› Now say goodbye");
        let _ = writeln!(log.file, "reprompt: {reprompt:?}");
        assert_eq!(reprompt, None);
        let running = classifier.classify_line("• Reading goodbye phrasing");
        let _ = writeln!(log.file, "running: {running:?}");
        assert_eq!(running, Some(TaskState::Running));

        // Codex returns to the SAME footer prompt after answering the reprompt,
        // but only as a prompt-only partial line. This is the live DS-093 case:
        // there is no answer context on this line, so idle detection must come
        // from stale-prompt stability rather than the two-line answer+prompt
        // heuristic.
        classifier.simulate_stale_prompt_stable_for_test();
        let second_idle = classifier.classify_partial_line(
            "› Find and fix a bug in @filename? for shortcuts 98% context left",
        );
        let _ = writeln!(log.file, "second_idle_partial: {second_idle:?}");
        assert_eq!(
            second_idle,
            Some(TaskState::Paused),
            "stable prompt-only partial with same idle signature should mark Paused"
        );
    }

    #[test]
    fn pty_classifier_bare_codex_prompt_after_reprompt_partial_marks_paused() {
        let mut log =
            TestLog::new("pty_classifier_bare_codex_prompt_after_reprompt_partial_marks_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let _ = classifier.classify_line("• Hello, world.");
        let first_idle = classifier.classify_line("› Implement {feature}");
        let _ = writeln!(log.file, "first_idle: {first_idle:?}");
        assert_eq!(
            first_idle,
            Some(TaskState::Paused),
            "bare Codex prompt after answer should mark Paused"
        );

        let reprompt = classifier.classify_line("› Now say goodbye");
        let _ = writeln!(log.file, "reprompt: {reprompt:?}");
        assert_eq!(reprompt, None);
        let running = classifier.classify_line("• Drafting goodbye response");
        let _ = writeln!(log.file, "running: {running:?}");
        assert_eq!(running, Some(TaskState::Running));

        classifier.simulate_stale_prompt_stable_for_test();
        let second_idle = classifier.classify_partial_line("› Implement {feature}");
        let _ = writeln!(log.file, "second_idle_partial: {second_idle:?}");
        assert_eq!(
            second_idle,
            Some(TaskState::Paused),
            "stable bare prompt-only partial should mark Paused"
        );
    }

    #[test]
    fn pty_classifier_claude_code_bullet_activity_resumes_after_idle() {
        let mut log = TestLog::new("pty_classifier_claude_code_bullet_activity_resumes_after_idle");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Claude Code goes idle
        let _ = classifier.classify_line("● I've completed the analysis.");
        let r_idle = classifier.classify_line("❯ ");
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Agent resumes with a bullet activity line (no spinner marker)
        let r_active = classifier.classify_line("● Writing file tests/new_test.rs");
        let _ = writeln!(log.file, "bullet_activity: {r_active:?}");
        assert_eq!(
            r_active,
            Some(TaskState::Running),
            "Claude Code bullet activity after idle should resume Running"
        );
    }

    // ── Claude Code status transition regression tests ─────────────────────
    //
    // These tests reproduce the three bugs observed in live dashboard sessions
    // where Claude Code agents showed incorrect Running status:
    //
    //   Bug 1: "✻ Brewed for 1m 53s" triggered Running (summary ≠ activity)
    //   Bug 2: "⏵⏵ bypass permissions on...esc to interrupt" triggered Running
    //          (status bar UI chrome ≠ agent activity)
    //   Bug 3: Standalone "❯" prompt failed to trigger Paused when the
    //          previous line wasn't ●-prefixed or a separator

    #[test]
    fn claude_code_brewed_for_does_not_trigger_running() {
        let mut log = TestLog::new("claude_code_brewed_for_does_not_trigger_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Agent goes idle via prompt
        let _ = classifier.classify_line("● I've completed the analysis.");
        let r_idle = classifier.classify_line("❯ ");
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // "✻ Brewed for 1m 53s" is a turn-completion summary, NOT activity.
        // Bug: it was triggering Running because ✻ matched bullet characters.
        let r_brewed = classifier.classify_line("✻ Brewed for 1m 53s");
        let _ = writeln!(log.file, "brewed: {r_brewed:?}");
        assert_eq!(
            r_brewed, None,
            "\"Brewed for\" summary should NOT trigger Running"
        );
        assert_eq!(classifier.current_state, TaskState::Paused);
    }

    #[test]
    fn claude_code_brewed_for_is_completion_summary() {
        let mut log = TestLog::new("claude_code_brewed_for_is_completion_summary");

        assert!(
            log_is_claude_code_completion_summary("✻ Brewed for 1m 53s"),
            "should detect 'Brewed for' pattern"
        );
        assert!(
            log_is_claude_code_completion_summary("✶ Moonwalking… (1m 53s · ↓8.0k tokens)"),
            "should detect duration+tokens pattern"
        );
        assert!(
            !log_is_claude_code_completion_summary("✻ Hatching…"),
            "should NOT match bare spinner without completion markers"
        );
        assert!(
            !log_is_claude_code_completion_summary("● Writing file tests/new_test.rs"),
            "should NOT match regular activity lines"
        );
        let _ = writeln!(log.file, "all assertions passed");
    }

    #[test]
    fn claude_code_status_bar_does_not_trigger_running() {
        let mut log = TestLog::new("claude_code_status_bar_does_not_trigger_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Agent goes idle via prompt
        let _ = classifier.classify_line("● I've completed the analysis.");
        let r_idle = classifier.classify_line("❯ ");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Claude Code's permission/status bar contains "esc to interrupt" as
        // UI chrome. Bug: this was triggering a false Running transition.
        let status_bar = "  ⏵⏵ bypass permissions on (shift+tab to cycle) · esc to interrupt · ctrl+t to hide tasks";
        let r_bar = classifier.classify_line(status_bar);
        let _ = writeln!(log.file, "status_bar: {r_bar:?}");
        assert_eq!(
            r_bar, None,
            "Claude Code status bar should NOT trigger Running"
        );
        assert_eq!(classifier.current_state, TaskState::Paused);
    }

    #[test]
    fn claude_code_status_bar_is_detected() {
        let mut log = TestLog::new("claude_code_status_bar_is_detected");

        assert!(
            log_is_claude_code_status_bar(
                "  ⏵⏵ bypass permissions on (shift+tab to cycle) · esc to interrupt"
            ),
            "should detect status bar with esc to interrupt"
        );
        assert!(
            log_is_claude_code_status_bar("⏵⏵ bypass permissions on (shift+tab to cycle)"),
            "should detect status bar without esc to interrupt"
        );
        assert!(
            !log_is_claude_code_status_bar("● Working on the task"),
            "should NOT match regular activity"
        );
        assert!(
            !log_is_claude_code_status_bar("· Hatching… (0s • esc to interrupt)"),
            "should NOT match spinner line"
        );
        let _ = writeln!(log.file, "all assertions passed");
    }

    #[test]
    fn claude_code_standalone_prompt_triggers_paused_regardless_of_prev() {
        let mut log =
            TestLog::new("claude_code_standalone_prompt_triggers_paused_regardless_of_prev");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Simulate the exact sequence from the live bug:
        // 1. The classifier is Running
        // 2. A status bar line arrives (prev_line set to status bar)
        // 3. "✻ Brewed for 1m 53s" arrives (prev_line set to summary)
        // 4. "❯" arrives — should trigger Paused even though prev is NOT ●-prefixed or separator
        let _ = classifier.classify_line("  ⏵⏵ bypass permissions on (shift+tab to cycle)");
        let _ = classifier.classify_line("✻ Brewed for 1m 53s");
        let _ = writeln!(log.file, "after brewed: {:?}", classifier.current_state);
        // Brewed summary is NOT activity, so state should still be Running
        // (not changed from initial)
        assert_eq!(
            classifier.current_state,
            TaskState::Running,
            "state should still be Running (brewed doesn't trigger Paused itself)"
        );

        let r_prompt = classifier.classify_line("❯ ");
        let _ = writeln!(log.file, "standalone_prompt: {r_prompt:?}");
        assert_eq!(
            r_prompt,
            Some(TaskState::Paused),
            "standalone ❯ should trigger Paused even when prev is 'Brewed for...'"
        );
    }

    #[test]
    fn claude_code_live_bug_full_sequence_no_stuck_running() {
        // Reproduces the exact PTY line sequence from the live "terminal benchmark"
        // session that left the card stuck on Running.
        //
        // The original bug: the last status transition was Running from
        // "✻ Brewed for 1m 53s", and the following "❯" prompt didn't trigger
        // Paused because the previous line was the status bar, not ●-prefixed
        // or a separator.
        let mut log = TestLog::new("claude_code_live_bug_full_sequence_no_stuck_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Screen redraw #1: Claude Code finishes working, emits screen content
        let _ = classifier.classify_line("What would you like to do with this branch?");
        let r_summary = classifier.classify_line("✶Moonwalking…(1m53s·↓8.0ktokens)");
        let _ = writeln!(log.file, "summary: {r_summary:?}");
        // Completion summary should NOT trigger Running (it's not activity)
        assert_ne!(
            r_summary,
            Some(TaskState::Running),
            "completion summary should not trigger Running"
        );

        let _ = classifier.classify_line("⎿ Tip:Use/memorytoviewandmanageClaudememory");
        // Long separator line (546 chars in production, shorter here for test)
        let _ = classifier.classify_line(
            "──────────────────────────────────────────────────────────────────────────────────",
        );
        let r1 = classifier.classify_line("❯");
        let _ = writeln!(log.file, "prompt after separator: {r1:?}");
        assert_eq!(
            r1,
            Some(TaskState::Paused),
            "prompt after separator should trigger Paused"
        );

        // Screen redraw #2: lower portion of screen
        let _ = classifier.classify_line(
            "──────────────────────────────────────────────────────────────────────────────────",
        );
        let _ = classifier.classify_line("  ⏵⏵ bypass permissions on (shift+tab to cycle)");

        // Screen redraw #3 (final): this is where the original bug occurred.
        // "✻ Brewed for 1m 53s" was classified as activity → Running.
        // Then "❯" didn't trigger Paused because prev was the status bar.
        let r_brewed = classifier.classify_line("✻ Brewed for 1m 53s");
        let _ = writeln!(log.file, "brewed: {r_brewed:?}");
        assert_ne!(
            r_brewed,
            Some(TaskState::Running),
            "Brewed summary must NOT trigger Running"
        );

        // The ❯ prompt after Brewed must trigger Paused (or maintain it).
        // The key fix: standalone ❯ triggers Paused regardless of prev line.
        let r_final = classifier.classify_line("❯");
        let _ = writeln!(
            log.file,
            "final prompt: {r_final:?}, state: {:?}",
            classifier.current_state
        );
        assert_eq!(
            classifier.current_state,
            TaskState::Paused,
            "final state must be Paused — the agent is idle at the ❯ prompt"
        );
    }

    #[test]
    fn claude_code_no_oscillation_during_screen_redraw() {
        // Reproduces the rapid Paused→Running→Paused oscillation from the
        // live session at 14:13:59 where the status bar caused a false Running.
        let mut log = TestLog::new("claude_code_no_oscillation_during_screen_redraw");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Agent finishes, separator + prompt → Paused
        let _ = classifier.classify_line(
            "──────────────────────────────────────────────────────────────────────────────────",
        );
        let r_idle = classifier.classify_line("❯");
        let _ = writeln!(log.file, "idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Status bar with "esc to interrupt" — must NOT cause Running
        let r_bar = classifier
            .classify_line("  ⏵⏵ bypass permissions on (shift+tab to cycle) · esc to interrupt");
        let _ = writeln!(log.file, "status_bar: {r_bar:?}");
        assert_eq!(r_bar, None, "status bar should not oscillate to Running");
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Then the agent actually resumes with a genuine activity marker
        let r_resume = classifier.classify_line("·Moonwalking…thinking");
        let _ = writeln!(log.file, "resume: {r_resume:?}");
        assert_eq!(
            r_resume,
            Some(TaskState::Running),
            "genuine activity should resume Running"
        );
    }

    #[test]
    fn claude_code_genuine_activity_still_triggers_running() {
        // Verify that real Claude Code activity markers still trigger Running
        // after the status bar fix.
        let mut log = TestLog::new("claude_code_genuine_activity_still_triggers_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle
        let _ = classifier.classify_line("● I've completed the analysis.");
        let _ = classifier.classify_line("❯ ");
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Genuine spinner line
        let r1 = classifier.classify_line("· Hatching… (0s • esc to interrupt)");
        let _ = writeln!(log.file, "spinner: {r1:?}");
        assert_eq!(r1, Some(TaskState::Running));

        // Go idle again
        let _ = classifier.classify_line(
            "──────────────────────────────────────────────────────────────────────────────────",
        );
        let _ = classifier.classify_line("❯");
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Genuine bullet activity
        let r2 = classifier.classify_line("● Bash(ls -la)");
        let _ = writeln!(log.file, "bash_activity: {r2:?}");
        assert_eq!(r2, Some(TaskState::Running));
    }

    // ── Partial line classification tests ──────────────────────────────────
    //
    // Partial lines (from `maybe_partial_status_line`) are the buffer contents
    // before a `\r` or `\n` terminates the line. Cursor-addressed TUI agents
    // produce partial lines that merge activity output with the stale idle
    // prompt, causing rapid Running↔Paused flapping. The `classify_partial_line`
    // method suppresses Paused from such merged partial lines.

    #[test]
    fn partial_line_merged_activity_and_prompt_stays_running() {
        let mut log = TestLog::new("partial_line_merged_activity_and_prompt_stays_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle via full line
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r_idle = classifier.classify_line(
            "› Use /skills to list available skills? for shortcuts 100% context left",
        );
        assert_eq!(r_idle, Some(TaskState::Paused));

        // User reprompts with "Implement feature". The Codex TUI shows the new
        // prompt in the prompt area before the agent starts working. This full
        // line updates the tracked prompt signature so the stale-prompt check
        // can match it during subsequent active-work partials.
        let r_reprompt =
            classifier.classify_line("›Implement feature? for shortcuts 99% context left");
        let _ = writeln!(log.file, "reprompt: {r_reprompt:?}");
        // Still Paused (new prompt doesn't change state, just updates signature)
        assert_eq!(
            r_reprompt, None,
            "already Paused, reprompt doesn't change state"
        );
        assert_eq!(
            classifier.last_idle_prompt_signature.as_deref(),
            Some("implement feature"),
            "prompt signature updated to the reprompt"
        );

        // Resume via full line (agent started working)
        let r_run = classifier.classify_line("• Searching the codebase for relevant files");
        let _ = writeln!(log.file, "resume: {r_run:?}");
        assert_eq!(r_run, Some(TaskState::Running));

        // Partial line during active work: merges activity bullet with the stale
        // reprompt. The prompt matches the tracked signature → stale → suppressed.
        let partial = "• The agent is reading config files and analyzing dependencies \
            ›Implement feature? for shortcuts 98% context left";
        let r_partial = classifier.classify_partial_line(partial);
        let _ = writeln!(log.file, "merged_partial: {r_partial:?}");
        assert_eq!(
            r_partial, None,
            "merged partial with bullet + stale prompt should NOT transition to Paused"
        );
    }

    #[test]
    fn partial_line_mixed_answer_continuation_with_prompt_stays_running() {
        let mut log =
            TestLog::new("partial_line_mixed_answer_continuation_with_prompt_stays_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle then resume
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line("› Implement feature? for shortcuts 100% context left");
        let _ = classifier.classify_line("• Starting web search for opencode");

        // Partial line that starts with answer continuation text (not a prompt
        // or bullet) followed by the stale idle prompt. The two-line pattern
        // matches because the previous full line was an answer, but this is a
        // screen rendering artifact during active output generation.
        let partial = "  - OpenCode (AI coding agent): an open-source coding agent \
            ›Implement feature? for shortcuts 99% context left";
        let r = classifier.classify_partial_line(partial);
        let _ = writeln!(log.file, "mixed_content: {r:?}");
        assert_eq!(
            r, None,
            "mixed answer continuation + prompt hint partial should NOT trigger Paused"
        );
    }

    #[test]
    fn partial_line_merged_spinner_and_prompt_stays_running() {
        let mut log = TestLog::new("partial_line_merged_spinner_and_prompt_stays_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle then resume
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line("› Use /skills? for shortcuts 100% context left");
        let _ = classifier.classify_line("• Working on the task");

        // Partial line with spinner + idle prompt (common screen merge during work)
        let partial = "opencode.com))•Describing OpenCode AI agent\
            (0s • esc to interrupt)›Implement feature? for shortcuts 97% context left";
        let r = classifier.classify_partial_line(partial);
        let _ = writeln!(log.file, "spinner_partial: {r:?}");
        assert_eq!(
            r, None,
            "partial with esc-to-interrupt + prompt hint should NOT flip to Paused"
        );
    }

    #[test]
    fn partial_line_pure_prompt_triggers_paused() {
        let mut log = TestLog::new("partial_line_pure_prompt_triggers_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Agent finishes answering (full line), then the partial buffer shows
        // just the idle prompt without any activity markers.
        let _ = classifier.classify_line("• Here is the result of the analysis.");

        let partial = "› Use /skills to list available skills? for shortcuts 99% context left";
        let r = classifier.classify_partial_line(partial);
        let _ = writeln!(log.file, "pure_prompt: {r:?}");
        assert_eq!(
            r,
            Some(TaskState::Paused),
            "pure prompt partial (no activity markers) should transition to Paused"
        );
    }

    #[test]
    fn codex_prompt_line_without_shortcuts_after_answer_triggers_paused() {
        let mut log =
            TestLog::new("codex_prompt_line_without_shortcuts_after_answer_triggers_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Newer Codex renders can split idle markers into two lines:
        // 1) prompt-only line (`› ...`)
        // 2) footer line (`100% context left · ? for shortcuts`)
        let _ = classifier
            .classify_line("• Lifetimes in Rust ensure references never outlive their data.");
        let r_prompt = classifier.classify_line("› Improve documentation in @filename");
        let _ = writeln!(log.file, "prompt_only_line: {r_prompt:?}");

        assert_eq!(
            r_prompt,
            Some(TaskState::Paused),
            "prompt-only line after answer should transition to Paused"
        );

        // Footer line should not perturb the Paused state.
        let r_footer = classifier.classify_line("100% context left · ? for shortcuts");
        let _ = writeln!(log.file, "footer_line: {r_footer:?}");
        assert_eq!(r_footer, None);
        assert_eq!(classifier.current_state, TaskState::Paused);
    }

    #[test]
    fn codex_prompt_line_after_wrapped_answer_continuation_triggers_paused() {
        let mut log =
            TestLog::new("codex_prompt_line_after_wrapped_answer_continuation_triggers_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Real Codex output wraps long bullet answers. The final line before
        // the prompt can be continuation text without a leading bullet.
        let _ = classifier
            .classify_line("• Rust lifetimes are compile-time annotations for references.");
        let _ = classifier
            .classify_line("  outlives the reference to it and is checked by the borrow checker.");

        let r_prompt = classifier.classify_line("› Find and fix a bug in @filename");
        let _ = writeln!(log.file, "wrapped_answer_prompt: {r_prompt:?}");

        assert_eq!(
            r_prompt,
            Some(TaskState::Paused),
            "prompt-only line after wrapped answer continuation should transition to Paused"
        );
    }

    #[test]
    fn codex_merged_prompt_hint_on_wrapped_continuation_triggers_paused() {
        let mut log =
            TestLog::new("codex_merged_prompt_hint_on_wrapped_continuation_triggers_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let _ = classifier
            .classify_line("• Rust lifetimes are compile-time annotations for references.");
        let r_merged = classifier.classify_line(
            "  outlives the reference to it.›Find and fix a bug in @filename100% context left · ? for shortcuts",
        );
        let _ = writeln!(log.file, "wrapped_merged_prompt_hint: {r_merged:?}");

        assert_eq!(
            r_merged,
            Some(TaskState::Paused),
            "wrapped continuation merged with prompt hint should transition to Paused"
        );
    }

    #[test]
    fn codex_truncated_context_hint_on_wrapped_continuation_triggers_paused() {
        let mut log =
            TestLog::new("codex_truncated_context_hint_on_wrapped_continuation_triggers_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let _ =
            classifier.classify_line("• Rust is a systems language focused on safety and speed.");
        let r_merged = classifier
            .classify_line("  memory safety guarantees.›Write tests for @filename100% contex");
        let _ = writeln!(log.file, "wrapped_truncated_context_hint: {r_merged:?}");

        assert_eq!(
            r_merged,
            Some(TaskState::Paused),
            "wrapped continuation merged with truncated context hint should transition to Paused"
        );
    }

    #[test]
    fn partial_line_claude_code_pure_prompt_triggers_paused() {
        let mut log = TestLog::new("partial_line_claude_code_pure_prompt_triggers_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Claude Code answer then partial prompt
        let _ = classifier.classify_line("● I've completed the analysis.");
        let r = classifier.classify_partial_line("❯ ");
        let _ = writeln!(log.file, "claude_prompt: {r:?}");
        assert_eq!(
            r,
            Some(TaskState::Paused),
            "Claude Code partial prompt should transition to Paused"
        );
    }

    #[test]
    fn partial_line_running_transition_always_allowed() {
        let mut log = TestLog::new("partial_line_running_transition_always_allowed");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line("› Use /skills? for shortcuts 100% context left");

        // Partial line with spinner (agent resumed) — Running should always be emitted
        let r = classifier.classify_partial_line("• Summarizing tests (0s • esc to interrupt)");
        let _ = writeln!(log.file, "spinner_partial: {r:?}");
        assert_eq!(
            r,
            Some(TaskState::Running),
            "partial line with activity should resume to Running"
        );
    }

    #[test]
    fn partial_line_no_flapping_in_codex_active_work() {
        let mut log = TestLog::new("partial_line_no_flapping_in_codex_active_work");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle via full lines (initial Codex startup: answer then merged prompt)
        let _ = classifier.classify_line("• Hi. How can I help?");
        let _ = classifier.classify_line(
            "•Working(0s • esc to interrupt)›Implement feature? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "initial state: {:?}", classifier.current_state);
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Spinner starts (partial) — resume to Running
        let r1 = classifier
            .classify_partial_line("⚠ Heads up, you have less than 5% left. •Work•Working(0s");
        let _ = writeln!(log.file, "spinner_start: {r1:?}");
        assert_eq!(r1, Some(TaskState::Running));

        // Simulate the rapid partial line sequence that caused flapping.
        // Each partial merges agent output with the stale idle prompt.
        let partials = [
            "• The user asked about opencode, running a web search \
                ›Implement feature? for shortcuts 99% context left",
            "• Several things use that name. The most common recently is OpenCode \
                ›Implement feature? for shortcuts 98% context left",
            "opencode.com))•Describing OpenCode AI agent\
                (0s • esc to interrupt)›Implement feature? for shortcuts 97% context left",
        ];
        for (i, partial) in partials.iter().enumerate() {
            let r = classifier.classify_partial_line(partial);
            let _ = writeln!(log.file, "partial[{i}]: {r:?}");
            assert_eq!(
                r, None,
                "merged partial {i} during active work should NOT cause state transition"
            );
        }

        // Agent finishes: full answer line then pure prompt partial
        let r_answer = classifier.classify_line("• Here is the complete answer about OpenCode.");
        let _ = writeln!(log.file, "answer_line: {r_answer:?}");
        assert_eq!(r_answer, None, "already Running, no transition");

        let r_idle =
            classifier.classify_partial_line("› Implement feature? for shortcuts 95% context left");
        let _ = writeln!(log.file, "final_idle: {r_idle:?}");
        assert_eq!(
            r_idle,
            Some(TaskState::Paused),
            "pure prompt partial at end of turn should transition to Paused"
        );

        let _ = writeln!(
            log.file,
            "PASS: exactly one Running and one Paused, no flapping"
        );
    }

    #[test]
    fn partial_line_stale_artifact_suppresses_running() {
        let mut log = TestLog::new("partial_line_stale_artifact_suppresses_running");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Go idle via full merged answer+prompt line
        let _ = classifier.classify_line("• Hi. How can I help?");
        let r = classifier
            .classify_line("• Answer text about the topic›prompt? for shortcuts 100% context left");
        let _ = writeln!(
            log.file,
            "idle: {r:?}, state={:?}",
            classifier.current_state
        );
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Partial line with answer content BEFORE "esc to interrupt" — stale artifact.
        // This simulates a cursor-addressed redraw where answer rows are concatenated
        // with the stale spinner row.
        let r = classifier.classify_partial_line(
            "  It can also refer to:•Clarifying multiple meanings\
             (0s • esc to interrupt)›prompt? for shortcuts 99% context left",
        );
        let _ = writeln!(log.file, "stale_artifact: {r:?}");
        assert_eq!(
            r, None,
            "partial line with answer text before 'esc to interrupt' is a stale artifact"
        );
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Partial line with answer content before "Working(" — also stale.
        let r = classifier.classify_partial_line(
            "  - Opencode Systems, a telecom provider. (opencode.com)\
             •Working(0s • esc to interrupt)›prompt? for shortcuts 98% context left",
        );
        let _ = writeln!(log.file, "stale_artifact_working: {r:?}");
        assert_eq!(
            r, None,
            "partial line with answer text before 'Working(' is a stale artifact"
        );
        assert_eq!(classifier.current_state, TaskState::Paused);

        // After the agent goes idle, subsequent partials show the pure prompt,
        // updating previous_line. Then genuine activity starts with a spinner.
        let r = classifier.classify_partial_line("›prompt? for shortcuts 100% context left");
        let _ = writeln!(log.file, "pure_prompt_partial: {r:?}");
        assert_eq!(r, None, "already Paused, no transition from pure prompt");

        // Genuine partial line: prompt character BEFORE activity markers.
        // Now previous_line is the pure prompt (not the answer), so this correctly
        // skips the codex_turn_complete path and reaches the Running check.
        let r = classifier.classify_partial_line(
            "›prompt? for shortcuts 100% context left•Working(0s • esc to interrupt)\
             ›prompt? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "genuine_activity: {r:?}");
        assert_eq!(
            r,
            Some(TaskState::Running),
            "partial line starting with prompt before activity is genuine"
        );

        let _ = writeln!(log.file, "PASS");
    }

    #[test]
    fn partial_running_is_stale_artifact_unit() {
        let mut log = TestLog::new("partial_running_is_stale_artifact_unit");

        // Stale: answer content before activity markers
        assert!(
            partial_running_is_stale_artifact(
                "  It can refer to:•Clarifying(0s • esc to interrupt)›prompt? for shortcuts"
            ),
            "answer text before 'esc to interrupt' is stale"
        );
        assert!(
            partial_running_is_stale_artifact(
                "  - Opencode Systems, telecom.•Working(0s)›prompt? for shortcuts"
            ),
            "answer text before 'Working(' is stale"
        );

        // Genuine: prompt character before activity
        assert!(
            !partial_running_is_stale_artifact(
                "›prompt? for shortcuts 100%•Working(0s • esc to interrupt)"
            ),
            "prompt char before activity is genuine"
        );

        // Genuine: bullet character before activity
        assert!(
            !partial_running_is_stale_artifact(
                "•Working(0s • esc to interrupt)›prompt? for shortcuts"
            ),
            "bullet char before activity is genuine"
        );

        // Genuine: activity at very start
        assert!(
            !partial_running_is_stale_artifact("Working(0s • esc to interrupt)"),
            "activity at start is genuine"
        );
        assert!(
            !partial_running_is_stale_artifact("esc to interrupt"),
            "activity at very start is genuine"
        );

        // Genuine: no prompt hint (only activity area, not merged screen)
        assert!(
            !partial_running_is_stale_artifact(
                "⚠ Heads up, you have less than 5% left. •Work•Working(0s"
            ),
            "warning + spinner without prompt hint is genuine"
        );

        // No activity markers at all
        assert!(
            !partial_running_is_stale_artifact("just regular text"),
            "no activity markers means not stale"
        );

        let _ = writeln!(log.file, "PASS");
    }

    /// Verifies that a mixed-content partial (answer bullet + prompt) emits
    /// Paused when the prompt signature DIFFERS from the last idle prompt.
    ///
    /// Scenario: short-answer task like "hi" — the agent answers quickly and
    /// the merged partial buffer contains `• Hi!...›New suggestion? for shortcuts`.
    /// The original prompt was "hi", so the suggestion is different → fresh idle.
    #[test]
    fn mixed_partial_with_different_prompt_emits_paused() {
        let mut log = TestLog::new("mixed_partial_with_different_prompt_emits_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Simulate initial prompt display → Paused.
        // log_indicates_codex_turn_complete requires a preceding answer line.
        let _ = classifier.classify_line("• Welcome to Codex.");
        let r0 = classifier.classify_line("›hi? for shortcuts 100% context left");
        let _ = writeln!(log.file, "initial_prompt: {r0:?}");
        assert_eq!(r0, Some(TaskState::Paused));
        assert_eq!(classifier.last_idle_prompt_signature.as_deref(), Some("hi"));

        // Spinner → Running. Use a non-bare spinner (includes warning text) because
        // bare `Working(0s • esc to interrupt)` after an idle prompt is treated as a
        // stale redraw by `should_apply_running_marker_from_log`. Real Codex always
        // includes status/warning context with the spinner.
        let r1 = classifier.classify_partial_line(
            "⚠ Heads up, you have less than 5% of your weekly limit left. \
             •Working(0s • esc to interrupt)",
        );
        let _ = writeln!(log.file, "spinner: {r1:?}");
        assert_eq!(r1, Some(TaskState::Running));

        // Merged answer+prompt partial with DIFFERENT prompt signature.
        // The agent answered "Hi!" and Codex now suggests "Run /review on my changes".
        let r2 = classifier.classify_partial_line(
            "• Hi! What can I do for you today?\
             ›Run /review on my current changes? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "mixed_different_prompt: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "mixed partial with different prompt signature is a fresh idle"
        );

        // Verify the stored signature is updated to the new prompt
        assert_eq!(
            classifier.last_idle_prompt_signature.as_deref(),
            Some("run /review on my current changes")
        );

        let _ = writeln!(log.file, "PASS");
    }

    /// Verifies that a mixed-content partial with the SAME prompt signature as
    /// the last idle is suppressed (stale prompt from previous idle screen).
    #[test]
    fn mixed_partial_with_same_prompt_suppressed() {
        let mut log = TestLog::new("mixed_partial_with_same_prompt_suppressed");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Initial idle with prompt "implement feature".
        // log_indicates_codex_turn_complete needs a preceding answer line.
        let _ = classifier.classify_line("• Codex started.");
        let r0 = classifier.classify_line("›Implement feature? for shortcuts 100% context left");
        let _ = writeln!(log.file, "initial_prompt: {r0:?}");
        assert_eq!(r0, Some(TaskState::Paused));
        assert_eq!(
            classifier.last_idle_prompt_signature.as_deref(),
            Some("implement feature")
        );

        // Spinner → Running
        let r1 = classifier.classify_partial_line("•Working(0s • esc to interrupt)");
        let _ = writeln!(log.file, "spinner: {r1:?}");
        assert_eq!(r1, Some(TaskState::Running));

        // Mixed content with SAME prompt — stale, should be suppressed
        let r2 = classifier.classify_partial_line(
            "• The user asked about the feature, searching codebase\
             ›Implement feature? for shortcuts 98% context left",
        );
        let _ = writeln!(log.file, "mixed_same_prompt: {r2:?}");
        assert_eq!(
            r2, None,
            "mixed partial with same prompt signature is stale — suppress"
        );
        assert_eq!(classifier.current_state, TaskState::Running);

        // Agent finishes: pure prompt partial (starts with ›) — always emits Paused
        let r3 =
            classifier.classify_partial_line("› Implement feature? for shortcuts 95% context left");
        let _ = writeln!(log.file, "pure_prompt_final: {r3:?}");
        assert_eq!(
            r3,
            Some(TaskState::Paused),
            "pure prompt partial always emits Paused even with same signature"
        );

        let _ = writeln!(log.file, "PASS");
    }

    /// Regression: Codex can keep the same prompt signature while changing the
    /// answer/status prefix across partial redraws. Exact-repeat detection does
    /// not fire in that case, so stale-prompt stability must still transition to
    /// Paused after the threshold when activity markers are absent.
    #[test]
    fn mixed_partial_same_prompt_stable_without_exact_repeat_emits_paused() {
        let mut log =
            TestLog::new("mixed_partial_same_prompt_stable_without_exact_repeat_emits_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Initial idle prompt with signature "write tests for @filename".
        let _ = classifier.classify_line("• Codex started.");
        let r_idle =
            classifier.classify_line("›Write tests for @filename? for shortcuts100% context left");
        let _ = writeln!(log.file, "initial_idle: {r_idle:?}");
        assert_eq!(r_idle, Some(TaskState::Paused));

        // Resume to Running with spinner/activity.
        let r_run = classifier.classify_partial_line("•Working(0s • esc to interrupt)");
        let _ = writeln!(log.file, "resume_running: {r_run:?}");
        assert_eq!(r_run, Some(TaskState::Running));

        // First stale-same-signature partial (no activity markers) is suppressed.
        let p1 = "• Hello world›Write tests for @filename? for shortcuts100% context left";
        let r1 = classifier.classify_partial_line(p1);
        let _ = writeln!(log.file, "partial1: {r1:?}");
        assert_eq!(r1, None);

        // Simulate stable stale-prompt window and send a *different* partial with
        // the same prompt signature (non-exact-repeat).
        classifier.simulate_stale_prompt_stable_for_test();
        let p2 = "• I can expand those tests next›Write tests for @filename? for shortcuts100% context left";
        let r2 = classifier.classify_partial_line(p2);
        let _ = writeln!(log.file, "partial2: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "stable stale-prompt partials without activity should transition to Paused even when not exact repeats"
        );

        let _ = writeln!(log.file, "PASS");
    }

    /// Verifies that when no previous idle exists (first task launch), mixed
    /// content partials are treated as fresh idle signals.
    #[test]
    fn mixed_partial_no_prior_idle_emits_paused() {
        let mut log = TestLog::new("mixed_partial_no_prior_idle_emits_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);
        // No prior idle — last_idle_prompt_signature is None

        // Simulate agent immediately answering (no separate prompt line seen).
        // This can happen when Codex processes a fast task and the only PtyData
        // is the merged answer + prompt.
        let r = classifier.classify_partial_line(
            "• Hello! How can I help you?\
             ›Run /review on my changes? for shortcuts 100% context left",
        );
        let _ = writeln!(log.file, "mixed_no_prior_idle: {r:?}");
        assert_eq!(
            r,
            Some(TaskState::Paused),
            "with no prior idle signature, mixed content is treated as fresh"
        );

        let _ = writeln!(log.file, "PASS");
    }

    /// Regression test for narrow tmux panes: the Codex TUI shows the same
    /// suggested prompt at startup (brief flap before the spinner) and at
    /// genuine idle. In wide panes a full line (terminated by \r/\n) provides
    /// reliable idle detection, but in narrow panes (23 columns) ALL rendering
    /// is cursor-addressed and produces ONLY partial lines.
    ///
    /// Without repeat partial detection, Rule 3 (stale prompt suppression)
    /// incorrectly suppresses the genuine idle because the startup flap
    /// recorded the same prompt signature.
    ///
    /// With repeat partial detection, the second consecutive identical partial
    /// signals a stable screen (idle) and bypasses Rule 3.
    #[test]
    fn repeat_partial_bypasses_stale_prompt_rule3_in_narrow_pane() {
        let mut log = TestLog::new("repeat_partial_bypasses_stale_prompt_rule3_in_narrow_pane");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // --- Startup flap ---
        // In a narrow pane, the Codex TUI briefly shows the idle prompt as a
        // partial before the spinner starts. This is the ONLY line seen at
        // startup — no full lines because everything is cursor-addressed.
        let startup_partial =
            "• Hi — how can I help?›Implement {feature}? for shortcuts100% context left";
        let r_startup = classifier.classify_partial_line(startup_partial);
        let _ = writeln!(log.file, "startup_flap: {r_startup:?}");
        // First task, no prior idle → treated as fresh → Paused
        assert_eq!(r_startup, Some(TaskState::Paused));
        assert_eq!(
            classifier.last_idle_prompt_signature.as_deref(),
            Some("implement {feature}")
        );

        // --- Spinner starts (different partial content) ---
        let spinner_partial = "•Working(0s • esc to interrupt)";
        let r_spinner = classifier.classify_partial_line(spinner_partial);
        let _ = writeln!(log.file, "spinner: {r_spinner:?}");
        assert_eq!(r_spinner, Some(TaskState::Running));

        // --- Active work: changing partials (never repeat) ---
        let work_partials = [
            "• Searching codebase for relevant files›Implement {feature}? for shortcuts98% context left",
            "• Reading src/main.rs and analyzing imports›Implement {feature}? for shortcuts97% context left",
        ];
        for (i, partial) in work_partials.iter().enumerate() {
            let r = classifier.classify_partial_line(partial);
            let _ = writeln!(log.file, "work_partial[{i}]: {r:?}");
            assert_eq!(
                r, None,
                "work partial {i} with stale prompt should be suppressed by Rule 3"
            );
        }

        // --- Agent finishes: screen stabilizes (idle prompt same as startup) ---
        // First occurrence: Rule 3 suppresses because prompt matches last idle.
        let idle_partial =
            "• Hi — how can I help?›Implement {feature}? for shortcuts100% context left";
        let r_first = classifier.classify_partial_line(idle_partial);
        let _ = writeln!(log.file, "idle_first: {r_first:?}");
        assert_eq!(
            r_first, None,
            "first idle partial with same prompt should be suppressed by Rule 3"
        );

        // Second occurrence (repeat): same content → stable screen → bypass Rule 3.
        // Simulate that the screen has been stable for longer than the threshold.
        classifier.simulate_stable_repeat_for_test();
        let r_repeat = classifier.classify_repeat_partial_line(idle_partial);
        let _ = writeln!(log.file, "idle_repeat: {r_repeat:?}");
        assert_eq!(
            r_repeat,
            Some(TaskState::Paused),
            "repeat partial (stable screen) should bypass Rule 3 and emit Paused"
        );

        let _ = writeln!(
            log.file,
            "PASS: narrow pane scenario correctly detects idle via repeat partial"
        );
    }

    /// Verifies that repeat partials do NOT bypass Rule 2 (activity markers).
    /// Even if the screen shows the same content twice, if it contains "esc to
    /// interrupt" or "Working(", the agent is still working — not idle.
    #[test]
    fn repeat_partial_does_not_bypass_activity_marker_suppression() {
        let mut log = TestLog::new("repeat_partial_does_not_bypass_activity_marker_suppression");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Initial idle
        let _ = classifier.classify_line("• Welcome to Codex.");
        let _ = classifier.classify_line("›Implement feature? for shortcuts 100% context left");
        assert_eq!(classifier.current_state, TaskState::Paused);

        // Resume
        let _ = classifier.classify_partial_line("•Working(0s • esc to interrupt)");
        assert_eq!(classifier.current_state, TaskState::Running);

        // Repeat partial WITH activity markers — should stay Running (Rule 2).
        // Even with enough stability time, activity markers prevent idle.
        classifier.simulate_stable_repeat_for_test();
        let active_partial = "•Working(3s • esc to interrupt)\
            ›Implement feature? for shortcuts 98% context left";
        let r = classifier.classify_repeat_partial_line(active_partial);
        let _ = writeln!(log.file, "repeat_active: {r:?}");
        assert_eq!(
            r, None,
            "repeat partial with activity markers should NOT transition to Paused"
        );
        assert_eq!(classifier.current_state, TaskState::Running);

        let _ = writeln!(log.file, "PASS");
    }

    /// Regression: repeated Codex partials can include stale merged Running markers
    /// (`Working(... esc to interrupt)`) even after turn completion. Treat repeated
    /// stale-marker partials as idle once stability threshold is met.
    #[test]
    fn repeat_partial_with_stale_running_marker_emits_paused() {
        let mut log = TestLog::new("repeat_partial_with_stale_running_marker_emits_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        let merged = "💭 ›Summarize recent commits? for shortcuts100% context left•Working(0s • esc to interrupt)›Summa";
        let r1 = classifier.classify_partial_line(merged);
        let _ = writeln!(log.file, "first_partial: {r1:?}");
        assert_eq!(r1, None);

        classifier.simulate_stable_repeat_for_test();
        let r2 = classifier.classify_repeat_partial_line(merged);
        let _ = writeln!(log.file, "repeat_partial: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "stable repeat partial with stale running marker should transition to Paused"
        );

        let _ = writeln!(log.file, "PASS");
    }

    /// End-to-end test combining `PtyLineExtractor` repeat detection with
    /// `PtyStatusClassifier` to verify the full pipeline works.
    #[test]
    fn extractor_repeat_feeds_classifier_bypass() {
        let mut log = TestLog::new("extractor_repeat_feeds_classifier_bypass");
        let mut extractor = PtyLineExtractor::default();
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // Simulate the startup flap: first partial shows idle prompt.
        let idle_bytes =
            "• Hi — how can I help?›Implement {feature}? for shortcuts100% context left";
        let _ = extractor.push(idle_bytes.as_bytes());
        let (line, is_repeat) = extractor.maybe_partial_status_line().unwrap();
        let _ = writeln!(log.file, "startup: is_repeat={is_repeat}");
        assert!(!is_repeat, "first partial should not be a repeat");
        let r = classifier.classify_partial_line(&line);
        let _ = writeln!(log.file, "startup_classify: {r:?}");
        assert_eq!(r, Some(TaskState::Paused), "first task → fresh → Paused");

        // Spinner starts: different content in the buffer.
        // Simulate cursor-addressed overwrite by pushing \r then new content.
        let _ = extractor.push(b"\r");
        let _ = extractor.push(b"\x1b[H\x1b[2J"); // clear screen
        let _ = extractor.push("•Working(0s • esc to interrupt)".as_bytes());
        let (line2, is_repeat2) = extractor.maybe_partial_status_line().unwrap();
        let _ = writeln!(log.file, "spinner: is_repeat={is_repeat2}");
        assert!(!is_repeat2, "different content should not be a repeat");
        let r2 = classifier.classify_partial_line(&line2);
        assert_eq!(r2, Some(TaskState::Running));

        // Agent finishes: screen returns to idle prompt. First occurrence.
        let _ = extractor.push(b"\r");
        let _ = extractor.push(b"\x1b[H\x1b[2J");
        let _ = extractor.push(idle_bytes.as_bytes());
        let (line3, is_repeat3) = extractor.maybe_partial_status_line().unwrap();
        let _ = writeln!(log.file, "idle_first: is_repeat={is_repeat3}");
        assert!(!is_repeat3, "different from spinner → not a repeat");
        let r3 = classifier.classify_partial_line(&line3);
        let _ = writeln!(log.file, "idle_first_classify: {r3:?}");
        assert_eq!(r3, None, "Rule 3 suppresses (same prompt as startup)");

        // Next PtyData chunk: same screen content → repeat.
        // No \r or screen clear — the PTY just sends the same bytes again
        // (cursor-addressed redraw with no changes).
        let (line4, is_repeat4) = extractor.maybe_partial_status_line().unwrap();
        let _ = writeln!(log.file, "idle_repeat: is_repeat={is_repeat4}");
        assert!(is_repeat4, "same content as previous → repeat");
        // Simulate that the screen has been stable for > REPEAT_STABLE_THRESHOLD
        // (in real usage, multiple PtyData chunks over 1.5s would accumulate).
        classifier.simulate_stable_repeat_for_test();
        let r4 = classifier.classify_repeat_partial_line(&line4);
        let _ = writeln!(log.file, "idle_repeat_classify: {r4:?}");
        assert_eq!(
            r4,
            Some(TaskState::Paused),
            "repeat partial bypasses Rule 3 → Paused"
        );

        let _ = writeln!(log.file, "PASS: full pipeline works");
    }

    /// Regression test for oscillation bug: in narrow panes, the merged partial
    /// contains both a `•` bullet (answer text) and a `›` prompt marker.
    /// After the fast path fires Paused, subsequent repeats must NOT fall
    /// through to regular classification which sees the `•` as an activity
    /// marker and fires Running — creating a Paused↔Running loop.
    ///
    /// Observed in live testing with `• hello world›Find and fix a100% context le`.
    #[test]
    fn repeat_partial_no_oscillation_after_fast_path_paused() {
        let mut log = TestLog::new("repeat_partial_no_oscillation_after_fast_path_paused");
        let mut classifier = PtyStatusClassifier::new(TaskState::Running);

        // The narrow-pane line: answer bullet + prompt, no spinner markers.
        let line = "• hello world\u{203A}Find and fix a100% context le";

        // 1. First repeat: starts stability timer but doesn't fire (not stable enough).
        let r1 = classifier.classify_repeat_partial_line(line);
        let _ = writeln!(log.file, "first_repeat: {r1:?}");
        assert_eq!(r1, None, "first repeat: not stable enough yet → None");
        assert_eq!(
            classifier.current_state,
            TaskState::Running,
            "state stays Running while waiting for stability"
        );

        // 2. Simulate stability threshold elapsed.
        classifier.simulate_stable_repeat_for_test();

        // 3. Next repeat: fast path fires Paused.
        let r2 = classifier.classify_repeat_partial_line(line);
        let _ = writeln!(log.file, "stable_repeat: {r2:?}");
        assert_eq!(
            r2,
            Some(TaskState::Paused),
            "stable repeat → fast path fires Paused"
        );

        // 4. Subsequent repeats: MUST NOT oscillate back to Running.
        //    This is the regression check — before the fix, the repeat
        //    fell through to regular classification which saw `•` as an
        //    activity marker and fired Running.
        for i in 0..5 {
            let r = classifier.classify_repeat_partial_line(line);
            let _ = writeln!(log.file, "subsequent_repeat_{i}: {r:?}");
            assert_eq!(
                r, None,
                "subsequent repeat {i}: already Paused → must return None, not Running"
            );
            assert_eq!(
                classifier.current_state,
                TaskState::Paused,
                "state must stay Paused during repeat {i}"
            );
        }

        let _ = writeln!(log.file, "PASS: no oscillation after fast path Paused");
    }

    // -----------------------------------------------------------------------
    // sanitize_tmux_window_name() tests
    // -----------------------------------------------------------------------

    #[test]
    fn sanitize_tmux_window_name_replaces_dot_and_colon() {
        assert_eq!(
            super::sanitize_tmux_window_name("fix.auth:bug"),
            "fix_auth_bug"
        );
    }

    #[test]
    fn sanitize_tmux_window_name_truncates_to_80_chars() {
        let long_name = "a".repeat(120);
        let sanitized = super::sanitize_tmux_window_name(&long_name);
        assert_eq!(sanitized.len(), 80);
    }

    #[test]
    fn sanitize_tmux_window_name_preserves_normal_chars() {
        assert_eq!(
            super::sanitize_tmux_window_name("Fix auth bug [a3f2]"),
            "Fix auth bug [a3f2]"
        );
    }

    #[test]
    fn sanitize_tmux_window_name_empty_input() {
        assert_eq!(super::sanitize_tmux_window_name(""), "");
    }

    #[test]
    fn tmux_task_window_title_includes_repo_branch_and_f1_hint() {
        let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .find(|path| path.join(".git").exists())
            .expect("workspace root should exist");
        let params = crate::task_manager::TaskLaunchParams::builder()
            .task_id("tmux-task-title-test".to_string())
            .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                repository: workspace_root.display().to_string(),
                branch: "main".to_string(),
            })
            .description("fix the failing test".to_string())
            .agents(vec![ah_domain_types::AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: Some("GPT-5.2 Codex".to_string()),
                acp_stdio_launch_command: None,
            }])
            .agent_type(ah_domain_types::AgentSoftware::Codex)
            .title("Fix failing test".to_string())
            .build()
            .expect("task launch params should build");

        let title = super::tmux_task_window_title(&params, "session-1234");
        assert!(title.starts_with("ah-task-1234"));
        assert!(title.contains("agent-harbor-2"));
        assert!(title.contains("main"));
        assert!(title.contains("F1"));
    }

    /// DS-114: Broadcast channel capacity prevents `Lagged` errors.
    ///
    /// The broadcast channel buffer must be >= 1000 to handle high-volume
    /// PTY output from concurrent agents without receivers hitting `Lagged`.
    /// This test verifies the capacity by sending 1000 events without any
    /// receiver reading — a `Lagged` error would prove the buffer is too small.
    #[test]
    fn broadcast_buffer_capacity_prevents_lagged() {
        // Reproduce the exact channel creation from run_agent_session (line ~2368).
        let (tx, mut rx) = tokio::sync::broadcast::channel::<SessionEvent>(1000);

        // Send 1000 events without the receiver reading.
        for i in 0..1000 {
            let event = SessionEvent::Log {
                level: ah_domain_types::task::LogLevel::Info,
                message: format!("event-{}", i),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            };
            tx.send(event).expect("send must succeed with capacity 1000");
        }

        // The receiver should be able to read all 1000 without Lagged.
        for i in 0..1000 {
            match rx.try_recv() {
                Ok(SessionEvent::Log { message, .. }) => {
                    assert_eq!(message, format!("event-{}", i));
                }
                Ok(_) => panic!("unexpected event type at index {}", i),
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                    panic!(
                        "receiver lagged at index {} (lost {} events) — buffer too small",
                        i, n
                    );
                }
                Err(e) => panic!("unexpected error at index {}: {:?}", i, e),
            }
        }
    }

    /// DS-115: Watch channel provides latest-value recovery after lag.
    ///
    /// The per-task `watch::channel` gives receivers the most recent value
    /// even if they missed intermediate updates. This test verifies that
    /// sending multiple rapid status updates through a watch channel always
    /// delivers the latest value to a slow receiver.
    #[tokio::test]
    async fn watch_channel_provides_latest_status_after_lag() {
        use tokio::sync::watch;

        let (tx, mut rx) = watch::channel(TaskState::Running);

        // Send multiple rapid updates without the receiver reading.
        tx.send(TaskState::Paused).expect("send paused");
        tx.send(TaskState::Running).expect("send running");
        tx.send(TaskState::Completed).expect("send completed");

        // Receiver should see the latest value, not a queue.
        rx.changed().await.expect("changed notification");
        let latest = *rx.borrow();
        assert_eq!(
            latest,
            TaskState::Completed,
            "watch receiver must always see the latest value, got {:?}",
            latest
        );

        // Confirm no more pending changes.
        let change_result =
            tokio::time::timeout(std::time::Duration::from_millis(50), rx.changed()).await;
        assert!(
            change_result.is_err(),
            "no more changes should be pending after reading latest"
        );
    }
}
