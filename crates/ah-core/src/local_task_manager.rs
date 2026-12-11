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
use crate::scan_budget;
use crate::session_workspace_cleanup::SessionWorkspaceLifecycle;
use crate::structured_prompt::{PromptSubscriberRegistry, exchange_prompt_request};
use crate::task_manager::{
    PlanEntry, PlanEntryStatus, PreparedSession, SaveDraftResult, SessionEvent, TaskLaunchCommand,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult,
    agent_choices_from_persisted_draft,
};
use crate::task_manager_ipc::{BoxedIpcStream, IpcListener as TaskManagerListener};
use crate::task_manager_wire::{
    MAX_TASK_MANAGER_FRAME_BYTES, MAX_TASK_MANAGER_REGISTRATION_BYTES,
    TASK_MANAGER_REGISTRATION_TIMEOUT, TaskManagerMessage, portable_socket_path,
};
use ah_domain_types::{
    AgentChoice, LogLevel, TaskExecution, TaskInfo, TaskState, ToolStatus, WorkspacePrepareOutput,
};
use ah_local_db::models::DraftRecord;
use ah_process_output::ReliableOutput;
use async_trait::async_trait;
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as TokioMutex, broadcast, mpsc};

fn task_manager_message_debug_name(msg: &TaskManagerMessage) -> &'static str {
    match msg {
        TaskManagerMessage::SessionEvent(_) => "SessionEvent",
        TaskManagerMessage::InjectInput(_) => "InjectInput",
        TaskManagerMessage::PtyData(_) => "PtyData",
        TaskManagerMessage::PtyResize(_) => "PtyResize",
        TaskManagerMessage::CommandChunk(_) => "CommandChunk",
        TaskManagerMessage::PtyExit(_) => "PtyExit",
        TaskManagerMessage::Signal(_) => "Signal",
        TaskManagerMessage::ExitStatus(_) => "ExitStatus",
        TaskManagerMessage::SessionFileEvent(_) => "SessionFileEvent",
        TaskManagerMessage::RegisterSession(_) => "RegisterSession",
        TaskManagerMessage::SessionEventSeq(_) => "SessionEventSeq",
        TaskManagerMessage::SendPrompt(_) => "SendPrompt",
        TaskManagerMessage::PassthroughPing(_) => "PassthroughPing",
        TaskManagerMessage::PassthroughPong(_) => "PassthroughPong",
        TaskManagerMessage::RegisterRunner(_) => "RegisterRunner",
        TaskManagerMessage::DeliverQuestionAnswer(_) => "DeliverQuestionAnswer",
        TaskManagerMessage::DeliverManagerQuestionAnswer(_) => "DeliverManagerQuestionAnswer",
        TaskManagerMessage::BacklogFloor(_) => "BacklogFloor",
        TaskManagerMessage::RegisterPromptSubscriber(_) => "RegisterPromptSubscriber",
        TaskManagerMessage::SendPromptOperation(_) => "SendPromptOperation",
        TaskManagerMessage::PromptDeliveryAck(_) => "PromptDeliveryAck",
        TaskManagerMessage::PromptSubscriberReady(_) => "PromptSubscriberReady",
        TaskManagerMessage::TerminalStatusPublished(_) => "TerminalStatusPublished",
        TaskManagerMessage::ProducerDrained(_) => "ProducerDrained",
        TaskManagerMessage::ScreenBacklogRequest(_) => "ScreenBacklogRequest",
        TaskManagerMessage::RegisterRecorderControl(_) => "RegisterRecorderControl",
        TaskManagerMessage::RecorderControlVerdict(_) => "RecorderControlVerdict",
        TaskManagerMessage::PrepareUpgrade(_) => "PrepareUpgrade",
        TaskManagerMessage::RunnerReplacing(_) => "RunnerReplacing",
        TaskManagerMessage::UpgradePrepared(_) => "UpgradePrepared",
        TaskManagerMessage::RunnerReplacingAborted(_) => "RunnerReplacingAborted",
        TaskManagerMessage::PtyExitSignal(_) => "PtyExitSignal",
        TaskManagerMessage::SessionControlAckRequest(_) => "SessionControlAckRequest",
        TaskManagerMessage::SessionControlAck(_) => "SessionControlAck",
        TaskManagerMessage::RegisterNativeWatchSubscriber(_) => "RegisterNativeWatchSubscriber",
        TaskManagerMessage::NativeWatchVerdict(_) => "NativeWatchVerdict",
        TaskManagerMessage::NativeFilesChanged(_) => "NativeFilesChanged",
        TaskManagerMessage::EventsAcknowledged(_) => "EventsAcknowledged",
        TaskManagerMessage::InterruptTurn(_) => "InterruptTurn",
        TaskManagerMessage::RegisterTurnControl(_) => "RegisterTurnControl",
        TaskManagerMessage::GateDecision(_) => "GateDecision",
    }
}

/// Session id → digest of its registered recorder's capability.
type RecorderOwners = Arc<Mutex<HashMap<String, String>>>;

enum TaskManagerConnectionRegistration {
    /// A PTY recorder's control opener, with the capability it presented.
    Recorder {
        session_id: String,
        capability: Vec<u8>,
    },
    EventRunner {
        session_id: String,
        advertise_terminal_publication: bool,
    },
    PromptSubscriber(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiParseState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// The byte and item caps of [`PtyLineExtractor`] (audit-mgr #681; the rule
/// and the table of every scanner's caps are in [`crate::scan_budget`]):
///
/// - a line keeps its first 4096 bytes, what the dashboard shows of it, and
///   ends in [`scan_budget::TRUNCATION_MARKER`] when it was longer; a partial
///   line also keeps its last 4096, where a TUI draws its status line;
/// - one PTY chunk yields at most 4096 lines and 1 MiB of them, the latest:
///   the classifier and the dashboard's "last N lines" need the newest
///   output, so when a chunk holds more, its earliest lines are left out and
///   one marker line ([`scan_budget::Truncation::marker`]) says how many.
///
/// The recorder sends PTY chunks of up to `MAX_TASK_MANAGER_FRAME_BYTES`
/// (16 MiB), and a line can span any number of them, so neither the line
/// buffer nor a chunk's lines may grow with the output.
const PTY_LINE_BUDGET: scan_budget::ScanBudget = scan_budget::ScanBudget::new(4096, 4096, 1 << 20);

/// Extracts plain-text lines from streamed PTY bytes, stripping ANSI control sequences.
///
/// This is intentionally minimal and only needs to support "last N lines" style activity
/// rendering in the dashboard. It does not attempt to reconstruct a full terminal screen.
/// What it keeps and emits is bounded by [`PTY_LINE_BUDGET`].
#[derive(Debug)]
struct PtyLineExtractor {
    state: AnsiParseState,
    /// The line being written: its first and last
    /// `PTY_LINE_BUDGET.max_item_bytes` bytes.
    current: scan_budget::BoundedBytes,
    last_partial_status_line: Option<String>,
}

impl Default for PtyLineExtractor {
    fn default() -> Self {
        Self {
            state: AnsiParseState::Ground,
            current: scan_budget::BoundedBytes::with_tail(PTY_LINE_BUDGET.max_item_bytes),
            last_partial_status_line: None,
        }
    }
}

impl PtyLineExtractor {
    /// Feed one PTY chunk; returns the lines it completed, at most
    /// [`PTY_LINE_BUDGET`]'s items and bytes of them (the latest), preceded
    /// by a marker line when it left earlier ones out.
    fn push(&mut self, data: &[u8]) -> Vec<String> {
        let mut lines = PTY_LINE_BUDGET.emission(scan_budget::Keep::Last);

        for &byte in data {
            match byte {
                b'\n' => {
                    if let Some(line) = self.finish_line() {
                        let bytes = line.len();
                        lines.push(line, bytes);
                    }
                }
                b'\r' => {
                    // Treat carriage returns as "line updates": flush the current line if it has
                    // meaningful content, then start a new line.
                    if let Some(line) = self.finish_line() {
                        let bytes = line.len();
                        lines.push(line, bytes);
                    }
                }
                0x08 => {
                    // Backspace: best-effort remove the last visible character.
                    let _ = self.current.pop();
                }
                _ => self.push_byte(byte),
            }
        }

        let (mut lines, truncation) = lines.into_parts();
        if truncation.is_truncated() {
            lines.insert(0, truncation.marker("lines"));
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

        // Keep the tail of large partial buffers: prompt/status markers
        // usually appear at the end of the screen snapshot. The buffer keeps
        // the line's last `max_item_bytes` bytes; a cut start skips to the
        // next character. The status line is a view of the screen's end, not
        // an emission of the line, and the classifier matches its start, so
        // it carries no marker; the line itself does once it completes.
        let tail = self.current.last_bytes(PTY_LINE_BUDGET.max_item_bytes);
        let tail = if self.current.is_truncated() {
            scan_budget::utf8_suffix(&tail)
        } else {
            &tail[..]
        };
        let line = String::from_utf8_lossy(tail);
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
        // The line's first `max_item_bytes` bytes, cut at a character
        // boundary; a longer line is marked as cut.
        let (line, cut) =
            scan_budget::decode_prefix(self.current.head(), PTY_LINE_BUDGET.max_item_bytes);
        let cut = cut || self.current.is_truncated();
        self.current.clear();
        self.last_partial_status_line = None;
        // Avoid embedding trailing whitespace noise in the dashboard. A line
        // whose kept part is blank stays unemitted, cut or not, as before:
        // a lone marker would be noise in the dashboard and the classifier.
        let mut line = line.trim_end().to_string();
        if line.is_empty() {
            return None;
        }
        if cut {
            scan_budget::mark_cut(&mut line);
        }
        Some(line)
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

        // Stale-prompt stability is tracked independently from exact-repeat
        // stability. Reset it when not in a stale-prompt partial context.
        //
        // We keep stability tracking alive for mixed partials where Running
        // markers are present but classified as stale screen artifacts.
        let in_stale_prompt_partial_context = is_partial
            && log_contains_codex_prompt_hint(line)
            && (self.partial_has_stale_prompt(line) || partial_has_stale_activity_artifact)
            && (!log_indicates_agent_turn_active(line) || partial_has_stale_activity_artifact);
        if !in_stale_prompt_partial_context {
            self.stale_prompt_stable_since = None;
        }

        let turn_active = log_indicates_agent_turn_active(line);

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
    // Stale artifacts only occur in merged screen buffers that include the Codex
    // idle prompt. Without the prompt hint, the activity markers are from a
    // genuine activity-only screen region (e.g. "⚠ Heads up...•Working(0s").
    if !log_contains_codex_prompt_hint(line) {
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

#[allow(dead_code)]
fn expand_user_shell_template(template: &str, working_dir: &Path) -> String {
    let workspace =
        crate::agent_executor::AgentExecutor::shell_escape(working_dir.to_string_lossy().as_ref());
    template.replace("{workspace}", &workspace)
}

#[allow(dead_code)]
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

#[allow(dead_code)]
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
    static NEXT_SOCKET_ID: AtomicU64 = AtomicU64::new(0);

    let pid = std::process::id();
    let nonce = NEXT_SOCKET_ID.fetch_add(1, Ordering::Relaxed);
    portable_socket_path(&format!("tm-{pid}-{nonce:x}.sock"))
}

/// Headless Local task manager.
///
/// In M13c the multiplexer-driving code moved out of `ah-core` into
/// `ah-tui-multiplexer::SessionLauncher`. This task manager now exposes
/// only the `prepare_session` / `register_external_session` pair plus
/// session bookkeeping (recorder socket listener, broadcast channels,
/// SQLite drafts). The legacy `launch_task` method returns an error.
pub struct GenericLocalTaskManager {
    agent_executor: std::sync::Arc<crate::AgentExecutor>,
    db_manager: DatabaseManager,
    /// Retained for the TUI launch path which still threads a user-shell
    /// template through `TaskManagerConfig`. Currently unread by the
    /// headless task manager itself.
    #[allow(dead_code)]
    tui_user_shell: Option<String>,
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
    /// Identity (`ah_core::recorder_control` capability digest) of each
    /// session's registered recorder, so a live one is only replaced by itself.
    recorder_owners: RecorderOwners,
    /// Per-session list of "prompt subscriber" senders. The launcher
    /// (`ah tui acp-client`) opens a side connection with a `prompt:`
    /// session-id prefix to request SendPrompt forwarding without
    /// hijacking the primary recorder-sender slot. Registration is an
    /// exclusive per-session readiness lease: a replacement launcher
    /// supersedes the old consumer so one non-idempotent ACP turn cannot be
    /// dispatched by two overlapping launchers.
    prompt_subscribers: PromptSubscriberRegistry,
    /// Tracks sessions for which a stop was requested so we can map exit into Cancelled.
    stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
    /// Flag to track if the accept loop is running
    accept_loop_running: Arc<Mutex<bool>>,
    /// Handle to the accept loop task
    accept_loop_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    /// The workspaces `prepare_session` materialized, keyed by session id, and
    /// the durable obligation to remove the Git worktrees among them when their
    /// session ends (`crate::session_workspace_cleanup`). Shared with the
    /// recorder-connection handlers, which observe the session's end.
    workspace_lifecycle: SessionWorkspaceLifecycle,
    /// Sessions registered via [`register_external_session`] (M13c headless mode).
    /// The TUI calls this after spawning the agent in its own multiplexer pane;
    /// the daemon's task manager records the metadata here so the session
    /// shows up in `get_initial_tasks` and the M8 tray feed even though the
    /// daemon never spawned the agent itself.
    external_sessions: Arc<Mutex<HashMap<String, ExternalSessionRecord>>>,
}

/// Bookkeeping for a session that was spawned externally (typically by
/// the TUI) and registered with this task manager so it can be tracked.
#[derive(Clone, Debug)]
pub struct ExternalSessionRecord {
    pub session_id: String,
    pub agent_pid: u32,
    pub mux_kind: String,
    pub window_ref: String,
    pub pane_ref: String,
    pub agent_choice: AgentChoice,
    pub registered_at: chrono::DateTime<chrono::Utc>,
}

fn zfs_owned_agent_argv(
    ah_path: &std::path::Path,
    workspace: &WorkspacePrepareOutput,
    agent_argv: Vec<std::ffi::OsString>,
) -> Result<Vec<std::ffi::OsString>, String> {
    if workspace.provider != "zfs" {
        return Ok(agent_argv);
    }
    let branch_id = workspace
        .branch_id
        .as_deref()
        .ok_or_else(|| "ZFS workspace is missing its durable branch id".to_string())?;
    let cleanup_token = workspace
        .cleanup_token
        .as_deref()
        .ok_or_else(|| "ZFS workspace is missing its cleanup token".to_string())?;
    if agent_argv.is_empty() {
        return Err("ZFS workspace agent command is empty".to_string());
    }

    let mut owned_argv = vec![
        ah_path.as_os_str().to_owned(),
        "agent".into(),
        "workspace".into(),
        "run-owned".into(),
        "--branch-id".into(),
        branch_id.into(),
        "--cleanup-token".into(),
        cleanup_token.into(),
        "--exec-path".into(),
        workspace.exec_path.as_os_str().to_owned(),
        "--".into(),
    ];
    owned_argv.extend(agent_argv);
    Ok(owned_argv)
}

/// The multiplexer's `ah branch create` (WA3b G1-3,
/// [`crate::branch_ops::BranchCreate`]): its real choices are the working
/// copy, the source, the provider (`disable` and an empty value mean
/// `auto`), the task and base branches, and a filesystem-snapshot starting
/// point, which it forwards as `--from-snapshot`. The branch is the
/// launched session's, so cleanup goes with its obligation.
pub(crate) fn multiplexer_branch_create(
    params: &TaskLaunchParams,
    starting_dir: &std::path::Path,
) -> crate::branch_ops::BranchCreate {
    let working_copy = match params.working_copy_mode() {
        crate::WorkingCopyMode::Isolated => "isolated",
        crate::WorkingCopyMode::CowOverlay => "cow-overlay",
        crate::WorkingCopyMode::Worktree => "worktree",
        crate::WorkingCopyMode::InPlace => "in-place",
    };
    let non_empty = |value: &str| (!value.is_empty()).then(|| value.to_string());
    crate::branch_ops::BranchCreate {
        branch_id: None,
        name: None,
        working_copy: Some(working_copy.to_string()),
        fs_snapshots: params
            .fs_snapshots()
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "disable")
            .map(str::to_string),
        cwd: Some(starting_dir.to_path_buf()),
        from_snapshot: match params.starting_point() {
            crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } => {
                Some(snapshot_id.clone())
            }
            _ => None,
        },
        task_id: non_empty(params.task_id()),
        base_branch: non_empty(params.branch()),
        ephemeral_owner: true,
    }
}

impl GenericLocalTaskManager {
    /// Whether an interactive launcher has registered a structured consumer for
    /// `session_id`. Recorder and PTY connections never satisfy this check.
    pub async fn structured_prompt_ready(&self, session_id: &str) -> bool {
        self.prompt_subscribers.is_ready(session_id).await
    }

    /// Deliver one stable durable operation through the production launcher
    /// registry. The launcher acknowledgement covers its actual ACP
    /// `session/prompt` dispatch, not merely a socket write.
    pub async fn send_prompt_operation(
        &self,
        session_id: &str,
        operation_id: &str,
        prompt: Vec<u8>,
    ) -> Result<(), crate::structured_prompt::StructuredPromptDeliveryError> {
        self.prompt_subscribers
            .send_prompt_operation(session_id, operation_id, prompt)
            .await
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
    #[allow(dead_code)]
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
            .reliable_output()
            .map_err(|e| anyhow::anyhow!("Failed to check git repository: {}", e))?;

        if !git_check.status.success() {
            anyhow::bail!(
                "Directory {} is not a git repository",
                workspace_path.display()
            );
        }

        // Check for uncommitted changes (excluding untracked files)
        let status_check = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(workspace_path)
            .reliable_output()
            .map_err(|e| anyhow::anyhow!("Failed to check git status: {}", e))?;

        let status_output = String::from_utf8_lossy(&status_check.stdout);
        let uncommitted_changes: Vec<&str> =
            status_output.lines().filter(|line| !line.starts_with("??")).collect();

        if !uncommitted_changes.is_empty() {
            anyhow::bail!(
                "Cannot switch branches: working directory has uncommitted changes.\n\
                 Uncommitted files:\n{}",
                uncommitted_changes.join("\n")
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
            .reliable_output()
            .map_err(|e| anyhow::anyhow!("Failed to check if branch exists: {}", e))?;

        if branch_exists.status.success() {
            // Branch exists, check it out
            let checkout = Command::new("git")
                .args(["checkout", branch_name])
                .current_dir(workspace_path)
                .reliable_output()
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
                .reliable_output()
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

    /// Create a new headless local task manager.
    ///
    /// Workspace lifecycle ownership is carried by the branch-create output;
    /// the compatibility constructor still accepts an optional provider below.
    pub async fn new(
        config: crate::AgentExecutionConfig,
        tui_user_shell: Option<String>,
    ) -> anyhow::Result<Self> {
        Self::new_with_snapshot_provider(config, tui_user_shell, None).await
    }

    /// SC23 B1: create a manager whose backing SQLite database lives at
    /// the caller-supplied URL.
    ///
    /// Tests use this to point each test at a per-test tempdir so
    /// parallel runs don't race on the shared `Database::open_default`
    /// file (which `serde::with_path` resolves under `$AH_HOME` or
    /// `$XDG_DATA_HOME`, both of which are process-global). Production
    /// continues to use [`Self::new`] which calls
    /// `DatabaseManager::new()` → `Database::open_default`.
    ///
    /// The `db_url` is passed through `DatabaseManager::with_path`,
    /// which accepts both `sqlite:<absolute-path>` and bare paths the
    /// sqlx driver will normalise.
    pub async fn new_with_db_path(
        config: crate::AgentExecutionConfig,
        tui_user_shell: Option<String>,
        db_url: &str,
    ) -> anyhow::Result<Self> {
        Self::new_with_snapshot_provider_and_db_path(
            config,
            tui_user_shell,
            None,
            Some(db_url),
            None,
        )
        .await
    }

    /// Create a manager with a caller-supplied SQLite/Postgres pool config.
    ///
    /// Load-sensitive tests use this to keep an isolated database path while
    /// giving SQLite migrations enough acquire budget under workspace-wide I/O.
    pub async fn new_with_db_path_and_pool_config(
        config: crate::AgentExecutionConfig,
        tui_user_shell: Option<String>,
        db_url: &str,
        pool_config: &ah_local_db::PoolConfig,
    ) -> anyhow::Result<Self> {
        Self::new_with_snapshot_provider_and_db_path(
            config,
            tui_user_shell,
            None,
            Some(db_url),
            Some(pool_config),
        )
        .await
    }

    /// Create a new local task manager with an optional snapshot provider for COW isolation.
    pub async fn new_with_snapshot_provider(
        config: crate::AgentExecutionConfig,
        tui_user_shell: Option<String>,
        snapshot_provider: Option<Arc<dyn ah_fs_snapshots_traits::FsSnapshotProvider>>,
    ) -> anyhow::Result<Self> {
        Self::new_with_snapshot_provider_and_db_path(
            config,
            tui_user_shell,
            snapshot_provider,
            None,
            None,
        )
        .await
    }

    /// SC23 B1: combined constructor — snapshot provider + db_url
    /// override. Factored out so the two public entry points
    /// (`new_with_snapshot_provider`, `new_with_db_path`) share a
    /// single body.
    async fn new_with_snapshot_provider_and_db_path(
        config: crate::AgentExecutionConfig,
        tui_user_shell: Option<String>,
        _snapshot_provider: Option<Arc<dyn ah_fs_snapshots_traits::FsSnapshotProvider>>,
        db_url: Option<&str>,
        db_pool_config: Option<&ah_local_db::PoolConfig>,
    ) -> anyhow::Result<Self> {
        let agent_executor = std::sync::Arc::new(crate::AgentExecutor::new(config));
        let db_manager = match db_url {
            Some(url) => match db_pool_config {
                Some(pool_config) => {
                    DatabaseManager::with_path_and_pool_config(url, pool_config).await?
                }
                None => DatabaseManager::with_path(url).await?,
            },
            None => DatabaseManager::new().await?,
        };
        let task_manager_socket_path = unique_task_manager_socket_path();
        let shared_listener = Arc::new(TokioMutex::new(None));
        let event_senders = Arc::new(Mutex::new(HashMap::new()));
        let status_watchers = Arc::new(Mutex::new(HashMap::new()));
        let recorder_senders = Arc::new(Mutex::new(HashMap::new()));
        let recorder_owners = RecorderOwners::default();
        let prompt_subscribers = PromptSubscriberRegistry::new();
        let stop_requested_sessions = Arc::new(Mutex::new(HashSet::new()));
        let accept_loop_running = Arc::new(Mutex::new(false));
        let accept_loop_handle = Arc::new(Mutex::new(None));
        let workspace_lifecycle = SessionWorkspaceLifecycle::new(db_manager.clone());
        let external_sessions = Arc::new(Mutex::new(HashMap::new()));
        Ok(Self {
            agent_executor,
            db_manager,
            tui_user_shell,
            task_manager_socket_path,
            shared_listener,
            event_senders,
            status_watchers,
            recorder_senders,
            recorder_owners,
            prompt_subscribers,
            stop_requested_sessions,
            accept_loop_running,
            accept_loop_handle,
            workspace_lifecycle,
            external_sessions,
        })
    }

    /// Get a clone of the database manager
    pub fn db_manager(&self) -> DatabaseManager {
        self.db_manager.clone()
    }

    /// Keep this task manager's workspace-removal obligations in memory only:
    /// for a task manager that exits before the sessions it prepares end, such
    /// as `ah task`'s in-process one. A durable record is finished by the next
    /// daemon start, whose live-session view is its own recorder's; a record
    /// left by a launcher on a private recorder socket would have the daemon
    /// remove a worktree whose session it cannot see, possibly while the agent
    /// still runs in it (Git-Based-Snapshots.md § Cleanup, "Task session
    /// worktrees"). Call before the manager is shared: the recorder accept loop
    /// takes its own handle to the lifecycle when it starts.
    pub fn without_durable_workspace_obligations(mut self) -> Self {
        self.workspace_lifecycle.disable_durable_records();
        self
    }

    /// Resolve the starting directory for a task launch.
    ///
    /// Uses the repository path from the starting point if non-empty, else
    /// the process cwd. Mirrors what the head of `launch_task` used to do
    /// inline; extracted so `prepare_session` and `launch_task` share the
    /// resolution logic.
    fn resolve_starting_dir(params: &TaskLaunchParams) -> std::path::PathBuf {
        let repo_path = params.repository();
        let process_cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        if repo_path.is_empty() {
            process_cwd
        } else {
            std::path::PathBuf::from(repo_path)
        }
    }

    /// Run `ah branch create` for the given launch params, returning the
    /// resolved working directory and parsed output. (M17: `ah branch create`
    /// supersedes the removed `ah agent workspace prepare`.)
    ///
    /// In `InPlace` mode this returns `(starting_dir.clone(), None)`
    /// without invoking the branch-create command.
    ///
    /// Errors are returned as `String` so callers (both `prepare_session`
    /// and `launch_task`) can surface them through their respective
    /// result types.
    fn prepare_workspace_inner(
        params: &TaskLaunchParams,
        starting_dir: &std::path::Path,
    ) -> Result<(std::path::PathBuf, Option<WorkspacePrepareOutput>), String> {
        if *params.working_copy_mode() == crate::WorkingCopyMode::InPlace {
            tracing::info!("Using in-place mode, no workspace isolation");
            return Ok((starting_dir.to_path_buf(), None));
        }

        tracing::info!("Preparing isolated workspace using `ah branch create`");

        let ah_path = crate::agent_executor::ah_full_path()
            .map_err(|e| format!("Failed to get ah path: {}", e))?;

        let create = multiplexer_branch_create(params, starting_dir);
        tracing::debug!(?create, "Executing `ah branch create`");

        let output = std::process::Command::new(&ah_path)
            .args(create.args())
            .envs(create.env())
            // The branch-create parent is this long-lived daemon, not the
            // eventual agent. Registration starts an exact PID-bound worker.
            .env("AH_BRANCH_DISABLE_AUTO_HEARTBEAT", "1")
            .reliable_output()
            .map_err(|e| format!("Failed to execute `ah branch create` command: {}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("Workspace preparation failed: {}", stderr));
        }

        let workspace_output: WorkspacePrepareOutput =
            create.parse_output(&output.stdout).map_err(|e| {
                format!(
                    "{e}. Output was: {}",
                    String::from_utf8_lossy(&output.stdout).trim()
                )
            })?;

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
        Ok((exec_path, Some(workspace_output)))
    }

    /// Build the curated environment vector to pass to a multiplexer pane
    /// (or to a `PreparedSession`). Mirrors the env-collection code that
    /// used to live inline in `launch_task` so both code paths share it.
    fn build_pane_env_vars() -> Result<Vec<(String, String)>, String> {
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
            push_env("PATH", prefer_user_bin_dirs_in_path(&path));
        }

        let tmux_client_termname = || -> Option<String> {
            std::env::var_os("TMUX")?;
            let output = std::process::Command::new("tmux")
                .args(["display-message", "-p", "#{client_termname}"])
                .reliable_output()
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

        if let Some(home) = pane_home_with(
            |name| std::env::var_os(name),
            crate::user_home::resolve_real_user_home,
        )? {
            push_env("HOME", home);
        }

        for key in [
            "USER",
            "LOGNAME",
            "SHELL",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "XDG_CURRENT_DESKTOP",
            "BROWSER",
            "SSH_AUTH_SOCK",
            "SSH_AGENT_PID",
            "SSH_ASKPASS",
            "GIT_ASKPASS",
            "GIT_SSH_COMMAND",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "OPENAI_API_KEY",
            "OPENAI_API_BASE",
            "OPENAI_BASE_URL",
            "OPENAI_ORG_ID",
            "OPENAI_PROJECT",
            "AZURE_OPENAI_API_KEY",
            "AZURE_OPENAI_ENDPOINT",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
        ] {
            if let Ok(value) = std::env::var(key) {
                push_env(key, value);
            }
        }

        for (key, value) in std::env::vars() {
            if key.starts_with("AH_") || key.starts_with("CLAUDE_") || key.starts_with("CODEX_") {
                push_env(&key, value);
            }
        }

        // A ZFS-owned wrapper starts with cwd inside the clone. In development
        // mode, recomputing the daemon DB default there would derive a different
        // worktree suffix and disconnect heartbeat/cleanup from the allocating
        // ledger. Resolve the server's path while still in its original cwd and
        // make that identity explicit for every prepared child.
        if let Ok(path) = ah_local_db::Database::default_daemon_path() {
            push_env("AH_DAEMON_DB_PATH", path.to_string_lossy().into_owned());
        }

        Ok(env_vars)
    }

    /// Allocate broadcast + watch channels for a session id and ensure the
    /// shared task-manager socket listener is up. Mirrors the per-session
    /// bookkeeping `launch_task` does for recording sessions.
    async fn ensure_session_channels(&self, session_id: &str) -> anyhow::Result<()> {
        self.ensure_shared_listener().await?;

        {
            let mut event_senders = self.event_senders.lock().unwrap();
            if !event_senders.contains_key(session_id) {
                let (tx, _rx) = broadcast::channel(1000);
                event_senders.insert(session_id.to_string(), tx);
            }
        }

        {
            let mut watchers = self.status_watchers.lock().unwrap();
            if !watchers.contains_key(session_id) {
                let (watch_tx, _) = tokio::sync::watch::channel(TaskState::Running);
                watchers.insert(session_id.to_string(), watch_tx);
            }
        }

        Ok(())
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
        let recorder_owners = Arc::clone(&self.recorder_owners);
        let prompt_subscribers = self.prompt_subscribers.clone();
        let stop_requested_sessions = Arc::clone(&self.stop_requested_sessions);
        let workspace_lifecycle = self.workspace_lifecycle.clone();
        let accept_loop_running = Arc::clone(&self.accept_loop_running);

        // Start the accept loop
        let handle = tokio::spawn(async move {
            Self::run_accept_loop(
                shared_listener,
                event_senders,
                status_watchers,
                recorder_senders,
                recorder_owners,
                prompt_subscribers,
                stop_requested_sessions,
                workspace_lifecycle,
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

    /// The session reached the terminal `status`: discharge the workspace it
    /// owns, then publish the state to its status watcher. The order is the
    /// contract of Git-Based-Snapshots.md § Cleanup, "Task session worktrees":
    /// an observer of the terminal state can rely on the worktree being gone.
    /// The caller publishes the matching `SessionEvent::Status` afterwards.
    async fn settle_terminal_state(
        workspace_lifecycle: &SessionWorkspaceLifecycle,
        status_watchers: &Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>>,
        session_id: &str,
        status: TaskState,
    ) {
        workspace_lifecycle.release_at_session_end(session_id).await;
        if let Ok(watchers) = status_watchers.lock() {
            if let Some(watch_tx) = watchers.get(session_id) {
                let _ = watch_tx.send(status);
            }
        }
    }

    /// Run the accept loop that handles all incoming recorder connections
    #[allow(clippy::too_many_arguments)]
    async fn run_accept_loop(
        shared_listener: Arc<TokioMutex<Option<TaskManagerListener>>>,
        event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
        status_watchers: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>>,
        recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        recorder_owners: RecorderOwners,
        prompt_subscribers: PromptSubscriberRegistry,
        stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
        workspace_lifecycle: SessionWorkspaceLifecycle,
        accept_loop_running: Arc<Mutex<bool>>,
    ) {
        // Accept connections and spawn handlers concurrently so multiple sessions can stream
        // events at the same time.

        while *accept_loop_running.lock().unwrap() {
            let listener_opt = {
                let mut guard = shared_listener.lock().await;
                match guard.as_mut() {
                    Some(listener) => Some(listener.accept_with_peer().await),
                    None => None,
                }
            };

            match listener_opt {
                Some(Ok((stream, peer))) => {
                    tracing::debug!("Accepted recorder connection");

                    // Clone the event_senders for the connection handler
                    let event_senders = Arc::clone(&event_senders);
                    let status_watchers = Arc::clone(&status_watchers);
                    let recorder_senders = Arc::clone(&recorder_senders);
                    let recorder_owners = Arc::clone(&recorder_owners);
                    let prompt_subscribers = prompt_subscribers.clone();
                    let stop_requested_sessions = Arc::clone(&stop_requested_sessions);
                    let workspace_lifecycle = workspace_lifecycle.clone();

                    // Handle this connection concurrently by spawning a new task
                    tokio::spawn(Self::handle_recorder_connection(
                        stream,
                        peer,
                        event_senders,
                        status_watchers,
                        recorder_senders,
                        recorder_owners,
                        prompt_subscribers,
                        stop_requested_sessions,
                        workspace_lifecycle,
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

    fn remove_recorder_sender_if_current(
        recorder_senders: &Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        session_id: &str,
        identity: &mpsc::WeakUnboundedSender<TaskManagerMessage>,
    ) -> bool {
        let Some(identity) = identity.upgrade() else {
            return false;
        };
        let mut guard = recorder_senders.lock().unwrap();
        let is_current =
            guard.get(session_id).is_some_and(|current| current.same_channel(&identity));
        if is_current {
            guard.remove(session_id);
        }
        is_current
    }

    fn recorder_sender_is_current(
        recorder_senders: &Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        session_id: &str,
        identity: &mpsc::WeakUnboundedSender<TaskManagerMessage>,
    ) -> bool {
        let Some(identity) = identity.upgrade() else {
            return false;
        };
        recorder_senders
            .lock()
            .unwrap()
            .get(session_id)
            .is_some_and(|current| current.same_channel(&identity))
    }

    /// Handle a single recorder connection. `peer` is the kernel's account of
    /// the connecting process: only one attested to run outside every sandbox
    /// may register as a session's recorder (`crate::recorder_control`).
    #[allow(clippy::too_many_arguments)]
    async fn handle_recorder_connection(
        mut stream: BoxedIpcStream,
        peer: ah_ipc::PeerProcess,
        event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
        status_watchers: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>>,
        recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        recorder_owners: RecorderOwners,
        prompt_subscribers: PromptSubscriberRegistry,
        stop_requested_sessions: Arc<Mutex<HashSet<String>>>,
        workspace_lifecycle: SessionWorkspaceLifecycle,
    ) {
        // First, read the session ID (length-prefixed)
        let registration = match tokio::time::timeout(
            TASK_MANAGER_REGISTRATION_TIMEOUT,
            Self::read_connection_registration(&mut stream),
        )
        .await
        {
            Ok(Ok(registration)) => registration,
            Ok(Err(e)) => {
                tracing::warn!("Failed to read session ID from recorder: {}", e);
                return;
            }
            Err(_) => {
                tracing::warn!(
                    timeout_seconds = TASK_MANAGER_REGISTRATION_TIMEOUT.as_secs(),
                    "Timed out waiting for task-manager socket registration"
                );
                return;
            }
        };

        if let TaskManagerConnectionRegistration::PromptSubscriber(session_id) = registration {
            tracing::debug!(
                session_id = %session_id,
                "Prompt subscriber connected (will receive SendPrompt frames)"
            );

            let (subscriber_id, mut rx) = prompt_subscribers.register(session_id.clone()).await;
            if !matches!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    TaskManagerMessage::PromptSubscriberReady(1).write_to(&mut stream),
                )
                .await,
                Ok(Ok(()))
            ) {
                prompt_subscribers.unregister(&session_id, subscriber_id).await;
                tracing::debug!(%session_id, "prompt-subscriber readiness ack failed");
                return;
            }
            let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(10));
            heartbeat.tick().await;
            loop {
                tokio::select! {
                    request = rx.recv() => {
                        let Some(request) = request else {
                            break;
                        };
                        if !exchange_prompt_request(&mut stream, request).await {
                            tracing::debug!(%session_id, "prompt-subscriber exchange failed; exiting");
                            break;
                        }
                    },
                    idle_read = stream.read_u8() => {
                        // The consumer only replies while an exchange is in
                        // progress. An idle read therefore exists solely to
                        // observe EOF promptly; any unsolicited byte is also a
                        // protocol violation and closes this registration.
                        tracing::debug!(
                            %session_id,
                            result = ?idle_read,
                            "prompt-subscriber closed or sent an unsolicited byte"
                        );
                        break;
                    },
                    _ = heartbeat.tick() => {
                        if !matches!(
                            tokio::time::timeout(
                                std::time::Duration::from_secs(5),
                                TaskManagerMessage::PromptSubscriberReady(1).write_to(&mut stream),
                            ).await,
                            Ok(Ok(()))
                        ) {
                            tracing::debug!(%session_id, "prompt-subscriber heartbeat failed; exiting");
                            break;
                        }
                    }
                }
            }

            // Connection closed: deregister this subscriber and stop the
            // writer task. Importantly, we do NOT mark the session as failed
            // here — prompt subscribers are auxiliary, not the primary
            // recorder.
            prompt_subscribers.unregister(&session_id, subscriber_id).await;
            tracing::debug!(
                session_id = %session_id,
                "Prompt subscriber disconnected"
            );
            return;
        }

        let (session_id, recorder_claim, advertise_terminal_publication) = match registration {
            TaskManagerConnectionRegistration::Recorder {
                session_id,
                capability,
            } => match crate::recorder_control::authorize(&peer, &session_id, &capability) {
                Ok(claim) => (session_id, Some(claim), false),
                Err(refusal) => {
                    tracing::warn!(
                        session_id = %session_id,
                        reason = %refusal,
                        "refusing a recorder-control registration"
                    );
                    let _ = TaskManagerMessage::RecorderControlVerdict(
                        crate::task_manager_wire::RECORDER_CONTROL_REFUSED,
                    )
                    .write_to(&mut stream)
                    .await;
                    return;
                }
            },
            TaskManagerConnectionRegistration::EventRunner {
                session_id,
                advertise_terminal_publication,
            } => (session_id, None, advertise_terminal_publication),
            TaskManagerConnectionRegistration::PromptSubscriber(_) => {
                unreachable!("prompt subscriber returned above")
            }
        };
        let accepts_recorder_control = recorder_claim.is_some();

        tracing::debug!(
            session_id = %session_id,
            accepts_recorder_control,
            "Task event producer connected"
        );

        // Split stream for bidirectional use
        let (mut reader, mut writer) = tokio::io::split(stream);

        // Only the PTY recorder is registered as a task-manager control target.
        // Event runners still receive lifecycle publication acknowledgements on
        // their own connection, without replacing the recorder control sender.
        let (tx, mut rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
        let terminal_status_sender = tx.clone();
        let recorder_sender_identity = if let Some(claim) = recorder_claim.as_ref() {
            let identity = tx.downgrade();
            let registered = {
                let mut senders = recorder_senders.lock().unwrap();
                let mut owners = recorder_owners.lock().unwrap();
                let live_owner = senders
                    .get(&session_id)
                    .filter(|live| !live.is_closed())
                    .map(|_| owners.get(&session_id).map(String::as_str).unwrap_or_default());
                if claim.may_replace(live_owner) {
                    // The verdict is queued ahead of anything the sender can
                    // carry once it is reachable through the map.
                    let _ = tx.send(TaskManagerMessage::RecorderControlVerdict(
                        crate::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
                    ));
                    senders.insert(session_id.clone(), tx);
                    owners.insert(session_id.clone(), claim.owner_digest().to_string());
                    true
                } else {
                    false
                }
            };
            if !registered {
                tracing::warn!(
                    session_id = %session_id,
                    "refusing a recorder-control registration: a live recorder of another \
                     identity holds the session"
                );
                let mut stream = reader.unsplit(writer);
                let _ = TaskManagerMessage::RecorderControlVerdict(
                    crate::task_manager_wire::RECORDER_CONTROL_REFUSED,
                )
                .write_to(&mut stream)
                .await;
                return;
            }
            Some(identity)
        } else {
            drop(tx);
            None
        };
        let writer_session = session_id.clone();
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
        });
        if advertise_terminal_publication {
            let _ = terminal_status_sender.send(TaskManagerMessage::TerminalStatusPublished(0));
        }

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
        let mut last_reported_session_status = None;
        let mut producer_drained = false;

        // Now read events from the stream and broadcast them
        loop {
            let mut len_buf = [0u8; 4];
            match reader.read(&mut len_buf[..1]).await {
                Ok(0) => {
                    producer_drained = true;
                    break;
                }
                Ok(1) => {}
                Ok(_) => unreachable!("one-byte read returned more than one byte"),
                Err(e) => {
                    tracing::warn!(session_id = %session_id, error = %e, "Recorder socket read error, ending session handler");
                    break;
                }
            }
            if let Err(e) = reader.read_exact(&mut len_buf[1..]).await {
                tracing::warn!(session_id = %session_id, error = %e, "Recorder socket frame length was truncated");
                break;
            }
            let len = u32::from_le_bytes(len_buf) as usize;
            if len > MAX_TASK_MANAGER_FRAME_BYTES {
                tracing::warn!(
                    session_id = %session_id,
                    len,
                    max = MAX_TASK_MANAGER_FRAME_BYTES,
                    "Recorder frame exceeds the global task-manager limit"
                );
                break;
            }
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
                        ah_rest_api_contract::types::SessionEvent::SubAgent(_) => {
                            "SubAgent".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Delegation(_) => {
                            "Delegation".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Orchestration(_) => {
                            "Orchestration".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LlmRequest(_) => {
                            "LlmRequest".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ContextFiles(_) => {
                            "ContextFiles".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::FleetFence(e) => {
                            format!("FleetFence({})", String::from_utf8_lossy(&e.kind))
                        }
                        ah_rest_api_contract::types::SessionEvent::FleetHost(e) => {
                            format!(
                                "FleetHost({} {})",
                                String::from_utf8_lossy(&e.kind),
                                String::from_utf8_lossy(&e.host)
                            )
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionStarted(_) => {
                            "SessionStarted".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionAwaitingInput(_) => {
                            "SessionAwaitingInput".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionResumed(_) => {
                            "SessionResumed".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionEnded(_) => {
                            "SessionEnded".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ProxyCredentialRotated(_) => {
                            "ProxyCredentialRotated".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ProxyRateLimitAbsorbed(_) => {
                            "ProxyRateLimitAbsorbed".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SpendWarning(_) => {
                            "SpendWarning".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::BudgetCircuitBreakerTripped(
                            _,
                        ) => "BudgetCircuitBreakerTripped".to_string(),
                        ah_rest_api_contract::types::SessionEvent::BudgetOverrideApproved(_) => {
                            "BudgetOverrideApproved".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::BudgetConstraintExpired(_) => {
                            "BudgetConstraintExpired".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::DispatcherRestarted(_) => {
                            "DispatcherRestarted".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::AntiHaltingResumeConfirmed(
                            _,
                        ) => "AntiHaltingResumeConfirmed".to_string(),
                        ah_rest_api_contract::types::SessionEvent::SessionLeadershipMigrated(_) => {
                            "SessionLeadershipMigrated".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::AgentQuestion(_) => {
                            "AgentQuestion".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Participant(_) => {
                            "Participant".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ContextInjection(_) => {
                            "ContextInjection".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LoginRequired(_) => {
                            "LoginRequired".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ApprovalRequired(_) => {
                            "ApprovalRequired".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LinkSpans(_) => {
                            "LinkSpans".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionWaitingForRateLimitReset(
                            _,
                        ) => "SessionWaitingForRateLimitReset".to_string(),
                        ah_rest_api_contract::types::SessionEvent::SessionRateLimitWaitCompleted(
                            _,
                        ) => "SessionRateLimitWaitCompleted".to_string(),
                        ah_rest_api_contract::types::SessionEvent::SessionAccountSwitched(_) => {
                            "SessionAccountSwitched".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::PriorityChanged(_) => {
                            "PriorityChanged".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LlmTraffic(_) => {
                            "LlmTraffic".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LlmTrafficCapReached(_) => {
                            "LlmTrafficCapReached".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ProxySilence(_) => {
                            "ProxySilence".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::InvestigationVerdict(_) => {
                            "InvestigationVerdict".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionActivityObservation(_) => {
                            "SessionActivityObservation".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionAwaitingInputKind(_) => {
                            "SessionAwaitingInputKind".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ProxyRateLimitAbsorbedReason(_) => {
                            "ProxyRateLimitAbsorbedReason".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionResumedKind(_) => {
                            "SessionResumedKind".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionGitCommitAttributed(_) => {
                            "SessionGitCommitAttributed".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionPullRequestAttributed(_) => {
                            "SessionPullRequestAttributed".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionRepoInventorySample(_) => {
                            "SessionRepoInventorySample".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionDeepResearchCompleted(_) => {
                            "SessionDeepResearchCompleted".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionGitCommitPatchId(_) => {
                            "SessionGitCommitPatchId".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionGitCommitMessageDigest(
                            _,
                        ) => "SessionGitCommitMessageDigest".to_string(),
                        ah_rest_api_contract::types::SessionEvent::SessionPullRequestMergeObserved(
                            _,
                        ) => "SessionPullRequestMergeObserved".to_string(),
                        ah_rest_api_contract::types::SessionEvent::SessionPullRequestBaseBranch(
                            _,
                        ) => "SessionPullRequestBaseBranch".to_string(),
                        ah_rest_api_contract::types::SessionEvent::AgentCacheReport(_) => {
                            "AgentCacheReport".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LlmUsage(_) => {
                            "LlmUsage".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::AgentSessionReport(_) => {
                            "AgentSessionReport".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::LlmUsageTiming(_) => {
                            "LlmUsageTiming".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::PreventedHalts(_) => {
                            "PreventedHalts".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::RunnerReport(_) => {
                            "RunnerReport".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ProxyOverloadHold(_) => {
                            "ProxyOverloadHold".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::OverloadResume(_) => {
                            "OverloadResume".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionAccountHandoff(_) => {
                            "SessionAccountHandoff".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::CommandHandedToPerson(_) => {
                            "CommandHandedToPerson".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::CommandReturned(_) => {
                            "CommandReturned".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::SessionSupervision(_) => {
                            "SessionSupervision".to_string()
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
                                    | TaskState::Stopped
                                    | TaskState::Merged
                            );
                            last_reported_session_status = Some(*status);
                            // Terminal-looking ACP turn failures are not process
                            // termination. Defer the authoritative watch update
                            // and publication acknowledgement until clean EOF.
                            if !is_final {
                                if let Ok(watchers) = status_watchers.lock() {
                                    if let Some(watch_tx) = watchers.get(&session_id) {
                                        let _ = watch_tx.send(*status);
                                    }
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
                Ok(TaskManagerMessage::SendPrompt(_)) => {
                    // SendPrompt is task manager → recorder/launcher only.
                    // Drop unexpected reverse traffic from the recorder.
                    tracing::warn!(
                        "Unexpected SendPrompt from recorder for session {}",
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
                        let (status, level, message) = agent_exit_task_state(code, stop_requested);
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
                        Self::settle_terminal_state(
                            &workspace_lifecycle,
                            &status_watchers,
                            &session_id,
                            status,
                        )
                        .await;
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
                        let (status, level, message) = agent_exit_task_state(code, stop_requested);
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
                        Self::settle_terminal_state(
                            &workspace_lifecycle,
                            &status_watchers,
                            &session_id,
                            status,
                        )
                        .await;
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
                Ok(TaskManagerMessage::SessionFileEvent(_payload)) => {
                    // Session file events are forwarded to the recorder's fusion buffer.
                    // In the local task manager, these are logged but not processed
                    // (the fusion buffer lives in the recorder process).
                    tracing::trace!(
                        session_id = %session_id,
                        "Received SessionFileEvent (fusion buffer target)"
                    );
                }
                Ok(TaskManagerMessage::RegisterSession(_)) => {
                    // RegisterSession is the M7 daemon-mediated aggregator handshake;
                    // local task manager sockets should not receive it.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring RegisterSession frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::RecorderControlVerdict(_)) => {
                    // Task manager -> recorder only.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring RecorderControlVerdict frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::ScreenBacklogRequest(_)) => {
                    // A follower's request, read by the session socket. The task
                    // manager never serves followers, so it has nothing to do.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring ScreenBacklogRequest frame on local task manager socket"
                    );
                }
                Ok(
                    TaskManagerMessage::PrepareUpgrade(_)
                    | TaskManagerMessage::RunnerReplacing(_)
                    | TaskManagerMessage::UpgradePrepared(_)
                    | TaskManagerMessage::RunnerReplacingAborted(_),
                ) => {
                    // The upgrade frames belong to the per-user daemon's
                    // recording aggregator (Live-Upgrades "Stop and resume");
                    // this task manager drives no upgrades.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring an upgrade frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::PtyExitSignal(_)) => {
                    // Only the remote-session daemon's command-exec channel
                    // carries it, to the recorder that reads that channel.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring a PtyExitSignal frame on local task manager socket"
                    );
                }
                Ok(
                    TaskManagerMessage::SessionControlAckRequest(_)
                    | TaskManagerMessage::SessionControlAck(_)
                    | TaskManagerMessage::RegisterNativeWatchSubscriber(_)
                    | TaskManagerMessage::NativeWatchVerdict(_)
                    | TaskManagerMessage::NativeFilesChanged(_)
                    | TaskManagerMessage::EventsAcknowledged(_)
                    | TaskManagerMessage::InterruptTurn(_)
                    | TaskManagerMessage::RegisterTurnControl(_)
                    | TaskManagerMessage::GateDecision(_),
                ) => {
                    // Acknowledgements of session-socket commands travel
                    // between a recorder and its followers only.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring a session-socket acknowledgement frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::RegisterRecorderControl(_)) => {
                    // A registration is only valid as the opening frame.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring repeated RegisterRecorderControl frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::RegisterRunner(_)) => {
                    // RegisterRunner is the versioned daemon-mediated
                    // aggregator handshake; local task manager sockets should
                    // not receive it.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring RegisterRunner frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::SessionEventSeq(_)) => {
                    // M9 sequence-numbered session events are only consumed
                    // by the daemon-mediated aggregator. The local task
                    // manager's socket does not de-dup, so drop them.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring SessionEventSeq frame on local task manager socket"
                    );
                }
                Ok(TaskManagerMessage::PassthroughPing(_))
                | Ok(TaskManagerMessage::PassthroughPong(_)) => {
                    // Session-socket follower latency probes are handled by
                    // ah-recorder::passthrough_recorder::serve_follower, not
                    // by the task-manager event stream.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring passthrough latency probe on local task manager socket"
                    );
                }
                Ok(
                    TaskManagerMessage::DeliverQuestionAnswer(_)
                    | TaskManagerMessage::DeliverManagerQuestionAnswer(_),
                ) => {
                    // M14 human-answer delivery is a task-manager → recorder control
                    // message consumed by the recorder's session-socket handler
                    // (record.rs setup_session_socket), not by the event stream.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring DeliverQuestionAnswer frame on local task manager event stream"
                    );
                }
                Ok(TaskManagerMessage::BacklogFloor(_)) => {
                    // Session-Sharing M14: the backlog-floor frame is a recorder →
                    // follower session-socket control frame consumed by the follower
                    // (ah-cli show_execution), not by the task-manager event stream.
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring BacklogFloor frame on local task manager event stream"
                    );
                }
                Ok(TaskManagerMessage::RegisterPromptSubscriber(_)) => {
                    tracing::trace!(
                        session_id = %session_id,
                        "Ignoring repeated prompt-subscriber registration on task manager event stream"
                    );
                }
                Ok(TaskManagerMessage::ProducerDrained(version)) => {
                    // The portable publication barrier. Treat it exactly like
                    // the clean EOF above so the status that arrived before it
                    // is the authoritative process-exit status. See
                    // `TaskManagerMessage::ProducerDrained` for why an EOF
                    // barrier alone cannot work on a Windows named pipe.
                    if version != crate::task_manager_wire::PRODUCER_DRAINED_VERSION_CURRENT {
                        tracing::debug!(
                            session_id = %session_id,
                            version,
                            "Producer announced its drain with an unrecognized version; honoring the barrier"
                        );
                    }
                    producer_drained = true;
                    break;
                }
                Ok(TaskManagerMessage::SendPromptOperation(_))
                | Ok(TaskManagerMessage::PromptDeliveryAck(_))
                | Ok(TaskManagerMessage::PromptSubscriberReady(_))
                | Ok(TaskManagerMessage::TerminalStatusPublished(_)) => {
                    // These frames are confined to the dedicated structured-
                    // prompt connection. Treating them as recorder traffic
                    // would conflate raw PTY availability with prompt support.
                    tracing::warn!(
                        session_id = %session_id,
                        "Ignoring structured-prompt protocol frame on recorder event stream"
                    );
                }
                Err(_) => {
                    match <ah_rest_api_contract::types::SessionEvent as ssz::Decode>::from_ssz_bytes(
                        &buf,
                    ) {
                        Ok(session_event) => {
                            if let Some(task_event) = convert_api_session_event(session_event) {
                                if let SessionEvent::Status { status, .. } = &task_event {
                                    let is_final = matches!(
                                        status,
                                        TaskState::Completed
                                            | TaskState::Failed
                                            | TaskState::Cancelled
                                            | TaskState::Stopped
                                            | TaskState::Merged
                                    );
                                    last_reported_session_status = Some(*status);
                                    if !is_final {
                                        if let Ok(watchers) = status_watchers.lock() {
                                            if let Some(watch_tx) = watchers.get(&session_id) {
                                                let _ = watch_tx.send(*status);
                                            }
                                        }
                                    }
                                }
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

        let final_session_status = producer_drained
            .then_some(last_reported_session_status)
            .flatten()
            .filter(|status| {
                matches!(
                    status,
                    TaskState::Completed
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Stopped
                        | TaskState::Merged
                )
            });
        if let Some(status) = final_session_status {
            exit_status_reported = true;
            if let Ok(mut guard) = stop_requested_sessions.lock() {
                guard.remove(&session_id);
            }
            Self::settle_terminal_state(
                &workspace_lifecycle,
                &status_watchers,
                &session_id,
                status,
            )
            .await;
            if advertise_terminal_publication {
                let _ = terminal_status_sender.send(TaskManagerMessage::TerminalStatusPublished(1));
            }
        }

        let owns_current_recorder_control = recorder_sender_identity
            .as_ref()
            .is_some_and(|id| Self::recorder_sender_is_current(&recorder_senders, &session_id, id));
        if !exit_status_reported && owns_current_recorder_control {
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
            Self::settle_terminal_state(
                &workspace_lifecycle,
                &status_watchers,
                &session_id,
                status,
            )
            .await;
            let _ = sender.send(SessionEvent::Status {
                status,
                ts: Utc::now(),
            });
            if let Ok(mut guard) = stop_requested_sessions.lock() {
                guard.remove(&session_id);
            }
        }

        // A superseded recorder connection must never remove the control
        // sender installed by a newer reconnect.
        if let Some(identity) = recorder_sender_identity.as_ref() {
            if Self::remove_recorder_sender_if_current(&recorder_senders, &session_id, identity) {
                recorder_owners.lock().unwrap().remove(&session_id);
            }
        }
        drop(terminal_status_sender);
        let _ = writer_handle.await;

        tracing::debug!("Recorder connection closed for session: {}", session_id);
    }

    /// Read and classify the opening task-manager socket registration.
    ///
    /// Accept the legacy raw UTF-8 session id (an event producer), typed
    /// event-runner registrations and the recorder-control opener. Prompt subscribers must use their dedicated
    /// typed opener so an ordinary session id can never be confused with a
    /// capability registration.
    async fn read_connection_registration(
        stream: &mut BoxedIpcStream,
    ) -> anyhow::Result<TaskManagerConnectionRegistration> {
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;
        anyhow::ensure!(
            len <= MAX_TASK_MANAGER_REGISTRATION_BYTES,
            "task manager socket registration is too large: {len} bytes"
        );

        let mut open_buf = vec![0u8; len];
        stream.read_exact(&mut open_buf).await?;

        match <TaskManagerMessage as ssz::Decode>::from_ssz_bytes(&open_buf) {
            Ok(TaskManagerMessage::RegisterSession(payload)) => {
                String::from_utf8(payload.session_id)
                    .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in session ID: {}", e))
                    .map(
                        |session_id| TaskManagerConnectionRegistration::EventRunner {
                            session_id,
                            advertise_terminal_publication: false,
                        },
                    )
            }
            Ok(TaskManagerMessage::RegisterRunner(payload)) => {
                String::from_utf8(payload.session_id)
                    .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in session ID: {}", e))
                    .map(
                        |session_id| TaskManagerConnectionRegistration::EventRunner {
                            session_id,
                            advertise_terminal_publication: true,
                        },
                    )
            }
            Ok(TaskManagerMessage::RegisterPromptSubscriber(session_id)) => {
                let session_id = String::from_utf8(session_id).map_err(|e| {
                    anyhow::anyhow!("Invalid UTF-8 in prompt subscriber session ID: {}", e)
                })?;
                anyhow::ensure!(
                    !session_id.is_empty(),
                    "prompt subscriber session ID is empty"
                );
                Ok(TaskManagerConnectionRegistration::PromptSubscriber(
                    session_id,
                ))
            }
            // The PTY recorder's control opener. This manager allocates the
            // session socket itself, so the announced one is not needed.
            Ok(TaskManagerMessage::RegisterRecorderControl(payload)) => {
                String::from_utf8(payload.session_id)
                    .map(|session_id| TaskManagerConnectionRegistration::Recorder {
                        session_id,
                        capability: payload.capability,
                    })
                    .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in session ID: {}", e))
            }
            Ok(other) => anyhow::bail!(
                "recorder opening frame must register a session, got {}",
                task_manager_message_debug_name(&other)
            ),
            // The legacy raw session id: an event producer. It names a
            // session and proves nothing, so it is never a recorder-control
            // registration (`crate::recorder_control`).
            Err(_) => String::from_utf8(open_buf)
                .map(
                    |session_id| TaskManagerConnectionRegistration::EventRunner {
                        session_id,
                        advertise_terminal_publication: false,
                    },
                )
                .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in session ID: {}", e)),
        }
    }
}

#[async_trait]
impl TaskManager for GenericLocalTaskManager {
    fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.agent_executor.set_mcp_config_path(mcp_config_path);
    }

    /// Prepare a single session for launch without spawning anything.
    ///
    /// This is the M13c "prepare" half of the prepare/register split. The
    /// caller (the TUI in M13c) is responsible for actually creating the
    /// multiplexer pane and spawning the agent process with the returned
    /// argv + env, then calling [`register_external_session`] to hand
    /// tracking back to this task manager.
    ///
    /// In Pass A only the **single-session** case is supported here
    /// (one model entry with `count == 1`); the legacy multi-instance/
    /// arena flow continues to live in [`launch_task`] until Pass B/D
    /// migrates it.
    async fn prepare_session(&self, params: TaskLaunchParams) -> Result<PreparedSession, String> {
        // Only the simple single-session shape is supported in Pass A.
        // Arena (multi-model, multi-instance) launches still go through
        // launch_task. This keeps the surface area minimal while still
        // covering the M13c TUI flow which only ever launches one
        // session via the prepare/register split.
        let total_sessions: usize = params.models().iter().map(|m| m.count).sum();
        if total_sessions != 1 {
            return Err(format!(
                "prepare_session only supports single-session launches in Pass A; got {} session(s)",
                total_sessions
            ));
        }

        // The window's environment is fixed before anything is set up, so a
        // refusal (see `pane_home_with`) leaves no channels or workspace to
        // roll back, and it is read while this process is still in its own
        // cwd (see `build_pane_env_vars` on `AH_DAEMON_DB_PATH`).
        let env = Self::build_pane_env_vars()?;

        let model = params
            .models()
            .first()
            .ok_or_else(|| "TaskLaunchParams.models is empty".to_string())?;

        let session_id = params.task_id().to_string();
        if params.record() {
            self.ensure_session_channels(&session_id).await.map_err(|e| {
                format!(
                    "Failed to set up recording channels for prepared session {}: {}",
                    session_id, e
                )
            })?;
        }

        // Resolve the cleanup executable before allocation. Once branch create
        // returns, every fallible handoff must be able to run exact teardown.
        let ah_path = crate::agent_executor::ah_full_path()
            .map_err(|error| format!("Failed to get ah path: {error}"))?;
        let ah_path = std::path::PathBuf::from(ah_path);

        let starting_dir = Self::resolve_starting_dir(&params);
        tracing::info!(
            session_id = params.task_id(),
            starting_dir = %starting_dir.display(),
            "prepare_session: resolving workspace"
        );

        let (working_dir, workspace_prepare_output) =
            Self::prepare_workspace_inner(&params, &starting_dir)?;

        // Write-ahead: the obligation to remove the workspace when the session
        // ends is durable before anything can start an agent in it, so a daemon
        // that restarts in between still finds the worktree it owes a removal
        // for (Git-Based-Snapshots.md § Cleanup, "Task session worktrees"). A
        // workspace whose obligation cannot be recorded is not launched.
        if let Some(workspace) = workspace_prepare_output.as_ref() {
            if let Err(error) = self.workspace_lifecycle.record(&session_id, workspace).await {
                return Err(self
                    .workspace_lifecycle
                    .rollback(&ah_path, &session_id, Some(workspace), error)
                    .await);
            }
        }

        let snapshot_id = match params.starting_point() {
            crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } => {
                Some(snapshot_id.clone())
            }
            _ => None,
        };

        let task_manager_socket_path = if params.record() {
            Some(self.task_manager_socket_path.to_string_lossy().to_string())
        } else {
            None
        };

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
            Ok(command) => command,
            Err(error) => {
                return Err(self
                    .workspace_lifecycle
                    .rollback(
                        &ah_path,
                        &session_id,
                        workspace_prepare_output.as_ref(),
                        format!("Failed to generate agent command: {error}"),
                    )
                    .await);
            }
        };

        let mut agent_argv: Vec<std::ffi::OsString> =
            agent_cmd_args.into_iter().map(std::ffi::OsString::from).collect();

        if let Some(workspace) = workspace_prepare_output
            .as_ref()
            .filter(|workspace| workspace.provider == "zfs")
        {
            agent_argv = match zfs_owned_agent_argv(&ah_path, workspace, agent_argv) {
                Ok(argv) => argv,
                Err(error) => {
                    return Err(self
                        .workspace_lifecycle
                        .rollback(
                            &ah_path,
                            &session_id,
                            workspace_prepare_output.as_ref(),
                            error,
                        )
                        .await);
                }
            };
        }

        let workspace_path = workspace_prepare_output.as_ref().map(|w| w.exec_path.clone());

        Ok(PreparedSession {
            session_id,
            recorder_socket_path: self.task_manager_socket_path.clone(),
            agent_argv,
            env,
            working_dir,
            workspace_path,
        })
    }

    /// Register a session that the caller already spawned (typically the
    /// TUI's multiplexer driver). This sets up the broadcast/watch
    /// channels and ensures the shared task-manager socket listener is
    /// running so the recorder embedded in the agent can connect back.
    async fn register_external_session(
        &self,
        session_id: String,
        agent_pid: u32,
        mux_kind: String,
        window_ref: String,
        pane_ref: String,
        agent_choice: AgentChoice,
    ) -> Result<(), String> {
        tracing::info!(
            session_id = %session_id,
            agent_pid,
            mux_kind = %mux_kind,
            window_ref = %window_ref,
            pane_ref = %pane_ref,
            "register_external_session"
        );

        self.ensure_session_channels(&session_id).await.map_err(|e| {
            format!(
                "Failed to set up session channels for {}: {}",
                session_id, e
            )
        })?;

        let record = ExternalSessionRecord {
            session_id: session_id.clone(),
            agent_pid,
            mux_kind,
            window_ref,
            pane_ref,
            agent_choice,
            registered_at: chrono::Utc::now(),
        };

        {
            let mut external = self.external_sessions.lock().unwrap();
            external.insert(session_id.clone(), record);
        }

        // Emit a Status event so subscribers get an immediate signal.
        // Mirrors the implicit "Running" state launch_task installs in
        // the watch channel by way of `ensure_session_channels`.
        if let Some(sender) = self.event_senders.lock().unwrap().get(&session_id).cloned() {
            let _ = sender.send(SessionEvent::Status {
                status: TaskState::Running,
                ts: chrono::Utc::now(),
            });
        }

        Ok(())
    }

    /// `launch_task` moved to `ah-tui-multiplexer::SessionLauncher` in
    /// M13c. The headless `LocalTaskManager` only exposes
    /// `prepare_session` + `register_external_session` and returns this
    /// error to keep accidental callers visible.
    async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
        TaskLaunchResult::Failure {
            error: "launch_task moved to ah-tui-multiplexer's SessionLauncher; \
                    use prepare_session + register_external_session instead"
                .to_string(),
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
                (crate::WorkingCopyMode::Isolated, Some(snapshot_id.clone()))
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
        // Surface any externally registered sessions (M13c headless mode)
        // as TaskExecution entries so the dashboard sees them even though
        // this task manager never spawned them itself.
        let external_executions: Vec<TaskExecution> = {
            let external = self.external_sessions.lock().unwrap();
            external
                .values()
                .map(|rec| TaskExecution {
                    id: rec.session_id.clone(),
                    repository: String::new(),
                    branch: String::new(),
                    agents: vec![rec.agent_choice.clone()],
                    state: TaskState::Running,
                    timestamp: rec.registered_at.to_rfc3339(),
                    activity: Vec::new(),
                    delivery_status: Vec::new(),
                    working_dir: None,
                    handle: None,
                })
                .collect()
        };

        // Get draft tasks from the database
        match self.db_manager.list_drafts().await {
            Ok(draft_records) => {
                let draft_tasks = draft_records
                    .into_iter()
                    .map(|draft| {
                        let models = agent_choices_from_persisted_draft(&draft.models)?;
                        Ok::<_, String>(TaskInfo {
                            id: draft.id,
                            title: draft.description,
                            status: "draft".to_string(),
                            repository: draft.repository,
                            branch: draft.branch.unwrap_or_default(),
                            created_at: draft.created_at,
                            models,
                            repository_id: draft.repository_id,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>();

                match draft_tasks {
                    Ok(draft_tasks) => (draft_tasks, external_executions),
                    Err(error) => {
                        tracing::warn!(%error, "refusing malformed persisted draft list");
                        (Vec::new(), external_executions)
                    }
                }
            }
            Err(e) => {
                tracing::warn!("Failed to list drafts: {}", e);
                (Vec::new(), external_executions)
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

    async fn send_prompt(&self, task_id: &str, text: String) -> Result<(), String> {
        self.prompt_subscribers
            .send_prompt(task_id, text.into_bytes())
            .await
            .map_err(|error| error.to_string())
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

    async fn cleanup_arena_workspace(&self, session_id: &str) -> Result<(), String> {
        // Idempotent: a session without a prepared workspace, or one whose
        // workspace was already removed, has nothing to do.
        self.workspace_lifecycle
            .release(session_id)
            .await
            .map(|_| ())
            .map_err(|error| format!("Failed to cleanup arena workspace for {session_id}: {error}"))
    }

    async fn reconcile_session_workspaces(
        &self,
        live_sessions: &HashSet<String>,
    ) -> Result<usize, String> {
        self.workspace_lifecycle.reconcile(live_sessions).await
    }

    fn description(&self) -> &str {
        "Local Task Manager - executes tasks directly on this machine"
    }
}

/// The task state, log level and log line for an agent's exit its recorder
/// reported (`TaskManagerMessage::ExitStatus` or `PtyExit`), before or
/// without the recorder's own terminal status.
///
/// A stop the task manager requested is `Cancelled`, and exit `0` is
/// `Completed`. Any other code is a crash (`specs/Session-Activity-States.md`
/// § How an execution ends, decision 2): the session's execution was lost,
/// `interrupted`, which a task reads as `Stopped`, exactly as it reads the
/// recorder's own `interrupted` (`From<SessionStatus> for TaskState`), so the
/// card does not show a failure the recorder's status then contradicts. An
/// exit whose status the recorder never saw (`u32::MAX`) has no code to read
/// and stays `Failed`. The log line keeps the code either way.
fn agent_exit_task_state(code: u32, stop_requested: bool) -> (TaskState, LogLevel, String) {
    if stop_requested {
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
            TaskState::Stopped,
            LogLevel::Error,
            format!("Process exited with status {code}"),
        )
    }
}

/// The log line of a [`BudgetCircuitBreakerTripped`] event, shared by the local
/// and REST task managers (`specs/Spend-Circuit-Breakers.md` § "Graceful Pause").
///
/// [`BudgetCircuitBreakerTripped`]: ah_rest_api_contract::SessionEvent::BudgetCircuitBreakerTripped
pub(crate) fn budget_tripped_message(
    event: &ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent,
) -> String {
    format!(
        "paused by budget: {} {} {} limit {} reached (spent {}); suggested top-up {}",
        String::from_utf8_lossy(&event.scope),
        String::from_utf8_lossy(&event.window),
        String::from_utf8_lossy(&event.unit),
        event.limit,
        event.spent,
        event.suggested_top_up
    )
}

/// The log line of a [`BudgetOverrideApproved`] event, shared by the local and
/// REST task managers.
///
/// [`BudgetOverrideApproved`]: ah_rest_api_contract::SessionEvent::BudgetOverrideApproved
pub(crate) fn budget_approved_message(
    event: &ah_rest_api_contract::SessionBudgetOverrideApprovedEvent,
) -> String {
    format!(
        "budget approved by {}: {} {} {} +{} (new limit {})",
        String::from_utf8_lossy(&event.approved_by),
        String::from_utf8_lossy(&event.scope),
        String::from_utf8_lossy(&event.window),
        String::from_utf8_lossy(&event.unit),
        event.delta,
        event.new_limit
    )
}

/// The log line of a [`BudgetConstraintExpired`] event, shared by the local
/// and REST task managers.
///
/// [`BudgetConstraintExpired`]: ah_rest_api_contract::SessionEvent::BudgetConstraintExpired
pub(crate) fn budget_constraint_expired_message(
    event: &ah_rest_api_contract::SessionBudgetConstraintExpiredEvent,
) -> String {
    format!(
        "budget hold cleared: the {} {} {} ceiling no longer blocks the session",
        String::from_utf8_lossy(&event.scope),
        String::from_utf8_lossy(&event.window),
        String::from_utf8_lossy(&event.unit),
    )
}

/// Convert a SessionEvent from the REST API contract to a core SessionEvent
fn convert_api_session_event(
    api_event: ah_rest_api_contract::types::SessionEvent,
) -> Option<SessionEvent> {
    use ah_rest_api_contract::types::SessionEvent as ApiSessionEvent;

    // Session events carry milliseconds; recordings of older builds carry
    // seconds for some of them. The REST task manager's reader tells the two
    // apart, so both projections date an event alike.
    let datetime_ts =
        crate::rest_task_manager::session_event_timestamp_to_datetime(api_event.timestamp());

    // Account-bearing lifecycle events (`RAR-AREQ6`): the one lifecycle family
    // the local task manager projects, so its consumers see the bound account,
    // wait-outs and switches.
    if let Some(event) = api_event.account_event() {
        return Some(SessionEvent::SessionAccount {
            event,
            ts: datetime_ts,
        });
    }

    match api_event {
        ApiSessionEvent::Status(event) => {
            // One projection, in the contract, so a status added to the enum
            // cannot be mapped two ways in two files.
            let status = TaskState::from(event.status);
            Some(SessionEvent::Status {
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::SpendWarning(event) => Some(SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "spend warning: {} {} at {}% of {} {} limit (spent {})",
                String::from_utf8_lossy(&event.scope),
                String::from_utf8_lossy(&event.window),
                event.soft_warn_percent,
                String::from_utf8_lossy(&event.unit),
                event.limit,
                event.spent
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        }),
        ApiSessionEvent::BudgetCircuitBreakerTripped(event) => Some(SessionEvent::Log {
            level: LogLevel::Warn,
            message: budget_tripped_message(&event),
            tool_execution_id: None,
            ts: datetime_ts,
        }),
        ApiSessionEvent::BudgetOverrideApproved(event) => Some(SessionEvent::Log {
            level: LogLevel::Info,
            message: budget_approved_message(&event),
            tool_execution_id: None,
            ts: datetime_ts,
        }),
        ApiSessionEvent::BudgetConstraintExpired(event) => Some(SessionEvent::Log {
            level: LogLevel::Info,
            message: budget_constraint_expired_message(&event),
            tool_execution_id: None,
            ts: datetime_ts,
        }),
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
        ApiSessionEvent::SubAgent(event) => {
            let sub_agent_id = String::from_utf8_lossy(&event.sub_agent_id).to_string();
            let parent_session_id = String::from_utf8_lossy(&event.parent_session_id).to_string();
            let inner_json = String::from_utf8_lossy(&event.inner_event).to_string();
            let inner_event: SessionEvent = serde_json::from_str(&inner_json).ok()?;
            Some(SessionEvent::SubAgent {
                sub_agent_id,
                parent_session_id,
                event: Box::new(inner_event),
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Delegation(event) => {
            let kind_str = String::from_utf8_lossy(&event.kind).to_string();
            let kind = crate::DelegationKind::from_str_lossy(&kind_str);
            let description =
                event.description.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            let payload = event.payload.as_ref().and_then(|b| serde_json::from_slice(b).ok());
            Some(SessionEvent::Delegation {
                kind,
                description,
                active_sub_agents: event.active_sub_agents,
                total_sub_agents: event.total_sub_agents,
                payload,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Orchestration(event) => {
            let kind_str = String::from_utf8_lossy(&event.kind).to_string();
            let kind = crate::OrchestrationKind::from_str_lossy(&kind_str);
            let target_session_id =
                event.target_session_id.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            let description =
                event.description.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            let payload = event.payload.as_ref().and_then(|b| serde_json::from_slice(b).ok());
            Some(SessionEvent::Orchestration {
                kind,
                target_session_id,
                description,
                payload,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::LlmRequest(event) => Some(SessionEvent::LlmRequest {
            model: String::from_utf8_lossy(&event.model).to_string(),
            message_count: event.message_count,
            response_summary: String::from_utf8_lossy(&event.response_summary).to_string(),
            has_tool_calls: event.has_tool_calls,
            usage: event.usage.as_deref().map(crate::task_manager::TokenUsage::from).map(Box::new),
            serving_credential_account: event
                .serving_credential_account
                .as_ref()
                .map(|a| String::from_utf8_lossy(a).to_string()),
            is_session_tied: event.is_session_tied,
            ts: datetime_ts,
        }),
        ApiSessionEvent::ContextFiles(event) => {
            let kind = String::from_utf8_lossy(&event.kind).to_string();
            let files_json = String::from_utf8_lossy(&event.files).to_string();
            Some(SessionEvent::ContextFiles {
                kind,
                files_json,
                total_count: event.total_count,
                ts: datetime_ts,
            })
        }
        // Fleet events are surfaced via the REST SSE channel; the local
        // task-manager does not yet have a domain-typed projection for them.
        // Drop them here so the SSZ wire decoder remains exhaustive without
        // requiring downstream consumers to model multi-OS leader/follower
        // semantics.
        ApiSessionEvent::FleetFence(_) | ApiSessionEvent::FleetHost(_) => None,
        // Session-lifecycle transition events are consumed by the REST SSE /
        // analytics surfaces; the local task-manager has no domain-typed
        // projection for them, so drop them here to keep the wire decoder
        // exhaustive without requiring downstream consumers to model them.
        ApiSessionEvent::SessionStarted(_)
        | ApiSessionEvent::SessionAwaitingInput(_)
        | ApiSessionEvent::SessionResumed(_)
        | ApiSessionEvent::SessionEnded(_)
        | ApiSessionEvent::ProxyCredentialRotated(_)
        | ApiSessionEvent::ProxyRateLimitAbsorbed(_)
        | ApiSessionEvent::DispatcherRestarted(_)
        | ApiSessionEvent::AntiHaltingResumeConfirmed(_)
        | ApiSessionEvent::SessionLeadershipMigrated(_)
        | ApiSessionEvent::AgentQuestion(_)
        | ApiSessionEvent::Participant(_)
        | ApiSessionEvent::ContextInjection(_)
        | ApiSessionEvent::LoginRequired(_)
        | ApiSessionEvent::ApprovalRequired(_)
        | ApiSessionEvent::LinkSpans(_)
        | ApiSessionEvent::SessionWaitingForRateLimitReset(_)
        | ApiSessionEvent::SessionRateLimitWaitCompleted(_)
        | ApiSessionEvent::SessionAccountSwitched(_)
        // The account handoff is what a migration or a seed reads from the
        // recording, not a timeline item.
        | ApiSessionEvent::SessionAccountHandoff(_)
        // Captured LLM traffic is evidence for the AHR reader, not a timeline item.
        | ApiSessionEvent::LlmTraffic(_)
        | ApiSessionEvent::LlmTrafficCapReached(_)
        // A session-silence incident (HD-AREQ2) is an anti-halting fact the
        // AHR reader and the notification channel carry, not a timeline item.
        | ApiSessionEvent::ProxySilence(_)
        // A held provider-overload sequence and its resume episodes
        // (HD-AREQ6) travel the same way.
        | ApiSessionEvent::ProxyOverloadHold(_)
        | ApiSessionEvent::OverloadResume(_)
        // Its verdict (HD-AREQ3) travels the same way.
        | ApiSessionEvent::SessionAwaitingInputKind(_)
        | ApiSessionEvent::SessionActivityObservation(_)
        | ApiSessionEvent::ProxyRateLimitAbsorbedReason(_)
        | ApiSessionEvent::SessionResumedKind(_)
        | ApiSessionEvent::InvestigationVerdict(_)
        // Badge attribution facts feed analytics, not the timeline.
        | ApiSessionEvent::SessionGitCommitAttributed(_)
        | ApiSessionEvent::SessionPullRequestAttributed(_)
        | ApiSessionEvent::SessionRepoInventorySample(_)
        | ApiSessionEvent::SessionGitCommitPatchId(_)
        | ApiSessionEvent::SessionGitCommitMessageDigest(_)
        | ApiSessionEvent::SessionPullRequestMergeObserved(_)
        | ApiSessionEvent::SessionPullRequestBaseBranch(_)
        | ApiSessionEvent::SessionDeepResearchCompleted(_)
        | ApiSessionEvent::AgentCacheReport(_) => None,
        // The published prevented-halts count (PHM-AREQ1) is bridged 1:1, as
        // `rest_task_manager::session_event_from_contract` does: the views
        // hold the number the session's host computed. Not a timeline item,
        // and never recomputed here.
        ApiSessionEvent::PreventedHalts(event) => Some(SessionEvent::PreventedHalts {
            count: event.count,
            leaves: event.leaves.iter().map(Into::into).collect(),
            ts: datetime_ts,
        }),
        // A usage record (LRC-AREQ1) is bridged 1:1, as
        // `rest_task_manager::session_event_from_contract` does: the views
        // feed their usage ledger from it; it is not a timeline item.
        ApiSessionEvent::LlmUsage(event) => Some(SessionEvent::LlmUsage {
            record: Box::new(ah_domain_types::LlmUsageRecord::from(&event)),
            ts: datetime_ts,
        }),
        // Likewise the agent's report of its own session (LRC-AREQ2).
        ApiSessionEvent::AgentSessionReport(event) => Some(SessionEvent::AgentSessionReport {
            report: ah_domain_types::AgentSessionReport::from(&event),
            ts: datetime_ts,
        }),
        // A task-manager connection's carrier (a `SessionEventSeq` frame,
        // which this socket ignores); never an event of its own.
        ApiSessionEvent::LlmUsageTiming(_) => None,
        // A runner's report travels the same way (Agent Session Supervision
        // §3.3); never an event of its own.
        ApiSessionEvent::RunnerReport(_) => None,
        // A command handed to a person and its return (ICH1 D0) feed the
        // inbox's `interactive_command` item, which the REST server folds
        // from the session's events; the in-process task model has no view
        // of them yet, so they are not bridged.
        ApiSessionEvent::CommandHandedToPerson(_) | ApiSessionEvent::CommandReturned(_) => None,
        // A supervision record (Agent Session Supervision §10.1); the
        // in-process task model has no view of it.
        ApiSessionEvent::SessionSupervision(_) => None,
        // Bridged 1:1 so in-process consumers (the TUI) see priority changes
        // the same way the REST SSE stream does.
        // The contract stamps this event in milliseconds; decode it with the
        // shared helper that tells milliseconds from legacy seconds.
        ApiSessionEvent::PriorityChanged(event) => Some(SessionEvent::PriorityChanged {
            from: event.from,
            to: event.to,
            by: String::from_utf8_lossy(&event.by).to_string(),
            ts: crate::rest_task_manager::session_event_timestamp_to_datetime(event.timestamp),
        }),
    }
}

impl Drop for GenericLocalTaskManager {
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

/// The `HOME` a task window is given, from an injected environment lookup
/// and real-home resolver (`Ok(None)` leaves `HOME` out of the window's
/// environment).
///
/// Outside the test harness it is the real user's home (`real_home`: the
/// passwd entry, or `_AH_TEST_HOME`), so an agent CLI launched from a
/// sandboxed dashboard still finds the user's credentials, with `$HOME` as
/// the fallback.
///
/// Under the test harness
/// ([`ah_domain_types::test_harness::under_test_run_with`], the predicate a
/// daemon's primary-state guard asks) it is this process's own `HOME`. The
/// window runs `ah agent start`, which drops `AH_HOME` and `AH_DAEMON_*`, so a
/// daemon started from it resolves its state from the window's `HOME`; with
/// the real one it ran in the developer's state root with the developer's
/// configuration (`specs/Auto-Daemonization.md` § "Test-run binding"). With no
/// `HOME` the window is refused rather than opened without one: it would
/// inherit the multiplexer server's `HOME`, which may be the real user's.
fn pane_home_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    real_home: impl FnOnce() -> Option<PathBuf>,
) -> Result<Option<String>, String> {
    if ah_domain_types::test_harness::under_test_run_with(&env) {
        return env("HOME")
            .filter(|home| !home.to_string_lossy().trim().is_empty())
            .map(|home| Some(home.to_string_lossy().into_owned()))
            .ok_or_else(|| {
                "refusing to open a task window under the test harness: HOME is unset or \
                 empty, and the window must not fall back to the real user's home \
                 (specs/Auto-Daemonization.md § Test-run binding)"
                    .to_string()
            });
    }
    if let Some(real_home) = real_home() {
        return Ok(Some(real_home.to_string_lossy().into_owned()));
    }
    Ok(env("HOME").map(|home| home.to_string_lossy().into_owned()))
}

/// Type alias retained for callers that imported `LocalTaskManager` before
/// the headless transition.
pub type LocalTaskManager = GenericLocalTaskManager;

#[cfg(test)]
mod tests {
    // `cleanup_workspace_with_ah` is exercised only by a `#[cfg(unix)]` test
    // below, so importing it unconditionally trips `-D unused-imports` elsewhere.
    use super::{
        PtyLineExtractor, PtyStatusClassifier, expand_user_shell_template,
        log_is_claude_code_completion_summary, log_is_claude_code_status_bar,
        log_is_user_prompt_line, partial_running_is_stale_artifact, resolve_user_shell,
        zfs_owned_agent_argv,
    };
    use crate::SessionEvent;
    use crate::agent_executor::AgentExecutor;
    #[cfg(unix)]
    use crate::session_workspace_cleanup::cleanup_workspace_with_ah;
    use crate::task_manager::TaskManager;
    use crate::task_manager_wire::{TASK_MANAGER_REGISTRATION_TIMEOUT, TaskManagerMessage};
    use ah_domain_types::TaskState;
    use ah_domain_types::{AgentChoice, AgentSoftware, WorkspacePrepareOutput};
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    use std::io::Write;
    #[cfg(unix)]
    use std::path::Path;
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

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_session_command_exec_wrapper_owns_full_agent_lifetime() {
        let mut log = TestLog::new("zfs_session_command_exec_wrapper_owns_full_agent_lifetime");
        let workspace = WorkspacePrepareOutput {
            exec_path: PathBuf::from("/workspaces/zfs task"),
            working_copy: "isolated".to_string(),
            provider: "zfs".to_string(),
            cleanup_token: Some("zfs:cow-v2:4:snapclone".to_string()),
            task_branch: None,
            branch_id: Some("branch-owner".to_string()),
            interpose: None,
        };
        let original = vec!["agent-bin".into(), "--model".into(), "test-model".into()];
        let wrapped =
            zfs_owned_agent_argv(PathBuf::from("/bin/ah").as_path(), &workspace, original)
                .expect("wrap ZFS command");
        let rendered: Vec<_> = wrapped.iter().map(|arg| arg.to_string_lossy()).collect();
        let _ = writeln!(log.file, "argv={rendered:?}");

        assert_eq!(
            rendered,
            vec![
                "/bin/ah",
                "agent",
                "workspace",
                "run-owned",
                "--branch-id",
                "branch-owner",
                "--cleanup-token",
                "zfs:cow-v2:4:snapclone",
                "--exec-path",
                "/workspaces/zfs task",
                "--",
                "agent-bin",
                "--model",
                "test-model",
            ],
            "log={}",
            log.path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prepared_session_pins_daemon_ledger_path_before_workspace_cwd_switch() {
        let mut log =
            TestLog::new("prepared_session_pins_daemon_ledger_path_before_workspace_cwd_switch");
        let expected = ah_local_db::Database::default_daemon_path()
            .expect("resolve daemon ledger from server cwd")
            .to_string_lossy()
            .into_owned();
        let env = super::GenericLocalTaskManager::build_pane_env_vars()
            .expect("build the prepared child environment");
        let actual = env
            .iter()
            .find_map(|(key, value)| (key == "AH_DAEMON_DB_PATH").then_some(value))
            .expect("prepared child environment must pin the daemon ledger");
        writeln!(log.file, "expected={expected:?} actual={actual:?}")
            .expect("write ledger path regression log");
        assert_eq!(
            actual,
            &expected,
            "child must not rediscover the ledger after entering a clone; log={}",
            log.path.display()
        );
    }

    /// A task window opened under the test harness gets the task manager's
    /// own `HOME`, never the real user's: the window runs `ah agent start`,
    /// which drops `AH_HOME`, so with the real `HOME` the daemon it starts
    /// lands in the developer's state root and reads their configuration
    /// (issue of 2026-11-20, resolved). Outside the harness the real home
    /// still comes first, so agents launched from a sandboxed dashboard find
    /// the user's credentials.
    ///
    /// The environment and the real-home resolver are injected closures, not
    /// mocks: they are the inputs `pane_home_with` reads, and injecting them
    /// avoids mutating this process's environment (shared by every test the
    /// binary runs in parallel) and the passwd lookup, whose answer is the
    /// developer's real home.
    #[test]
    fn task_window_home_is_the_harness_home_under_test_and_the_real_home_otherwise() {
        use std::collections::HashMap;
        use std::ffi::OsString;
        let mut log = TestLog::new(
            "task_window_home_is_the_harness_home_under_test_and_the_real_home_otherwise",
        );
        let env = |pairs: &[(&str, &str)]| {
            let map: HashMap<String, OsString> =
                pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
            move |name: &str| map.get(name).cloned()
        };
        let real_home = || Some(PathBuf::from("/real/home"));

        for marker in [
            ("NEXTEST", "1"),
            ("AH_TEST_HARNESS", "1"),
            ("AH_TEST_SUITE_RUN_ID", "run-1"),
        ] {
            let home = super::pane_home_with(env(&[marker, ("HOME", "/scratch/home")]), real_home);
            writeln!(log.file, "marker={marker:?} home={home:?}").expect("write log");
            assert_eq!(
                home,
                Ok(Some("/scratch/home".to_string())),
                "under {marker:?} the window must get the harness HOME; log={}",
                log.path.display()
            );
        }

        // Under the harness with no usable HOME the window is refused rather
        // than handed the real home.
        for home_value in [None, Some("")] {
            let mut pairs = vec![("NEXTEST", "1")];
            if let Some(value) = home_value {
                pairs.push(("HOME", value));
            }
            let home = super::pane_home_with(env(&pairs), real_home);
            writeln!(log.file, "harness HOME={home_value:?} result={home:?}").expect("write log");
            let error = home.expect_err("no harness HOME must refuse the window");
            assert!(
                error.contains("HOME") && !error.contains("/real/home"),
                "{error}; log={}",
                log.path.display()
            );
        }

        // Outside the harness: the real home first, `$HOME` as the fallback.
        // An empty run id or a `0` marker is not the harness.
        for pairs in [
            vec![("HOME", "/scratch/home")],
            vec![("HOME", "/scratch/home"), ("AH_TEST_SUITE_RUN_ID", "")],
            vec![("HOME", "/scratch/home"), ("AH_TEST_HARNESS", "0")],
        ] {
            let home = super::pane_home_with(env(&pairs), real_home);
            writeln!(log.file, "env={pairs:?} home={home:?}").expect("write log");
            assert_eq!(
                home,
                Ok(Some("/real/home".to_string())),
                "log={}",
                log.path.display()
            );
        }
        let home = super::pane_home_with(env(&[("HOME", "/scratch/home")]), || None);
        writeln!(log.file, "no real home: home={home:?}").expect("write log");
        assert_eq!(
            home,
            Ok(Some("/scratch/home".to_string())),
            "log={}",
            log.path.display()
        );
    }

    /// The local task manager's socket is handed to agents too. Only an
    /// unsandboxed process may register as a session's recorder, a live one
    /// is displaced by nobody else, and a raw session-id opener is an event
    /// producer, never a recorder.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn only_an_unsandboxed_recorder_registers_and_a_live_one_is_kept() {
        use super::{
            GenericLocalTaskManager, PromptSubscriberRegistry, RecorderOwners, TaskManagerListener,
        };
        use std::collections::{HashMap, HashSet};
        use std::sync::{Arc, Mutex};
        use tokio::io::AsyncWriteExt as _;
        use tokio::sync::mpsc;
        let mut log = TestLog::new("only_an_unsandboxed_recorder_registers");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tm.sock");
        let mut listener = TaskManagerListener::bind(&path).expect("bind");
        let session_id = "ses-local-owner".to_string();
        let (events_tx, _events_rx) =
            tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = Arc::new(Mutex::new(HashMap::from([(session_id.clone(), events_tx)])));
        let recorder_senders: Arc<
            Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>,
        > = Arc::new(Mutex::new(HashMap::new()));
        let owners = RecorderOwners::default();
        // Each accepted connection's handler, in accept order.
        let (handlers_tx, mut handlers) = mpsc::unbounded_channel();
        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        {
            let event_senders = Arc::clone(&event_senders);
            let recorder_senders = Arc::clone(&recorder_senders);
            let owners = Arc::clone(&owners);
            tokio::spawn(async move {
                while let Ok((stream, peer)) = listener.accept_with_peer().await {
                    let handler =
                        tokio::spawn(GenericLocalTaskManager::handle_recorder_connection(
                            stream,
                            peer,
                            Arc::clone(&event_senders),
                            Arc::new(Mutex::new(HashMap::new())),
                            Arc::clone(&recorder_senders),
                            Arc::clone(&owners),
                            PromptSubscriberRegistry::new(),
                            Arc::new(Mutex::new(HashSet::new())),
                            workspace_lifecycle.clone(),
                        ));
                    if handlers_tx.send(handler).is_err() {
                        break;
                    }
                }
            });
        }
        // The session's recorder: its verdict is the first frame it reads.
        let mut owner = crate::task_manager_ipc::connect(&path).await.expect("connect");
        write_recorder_control_opener(&mut owner, &session_id).await;
        handlers.recv().await.expect("accept loop");
        let verdict = TaskManagerMessage::read_from(&mut owner).await.expect("verdict");
        let _ = writeln!(log.file, "owner verdict: {verdict:?}");
        assert_eq!(
            verdict,
            TaskManagerMessage::RecorderControlVerdict(
                crate::task_manager_wire::RECORDER_CONTROL_ACCEPTED
            )
        );
        let registered =
            recorder_senders.lock().unwrap().get(&session_id).cloned().expect("registered");

        // Another unsandboxed process with another capability.
        let mut other = crate::task_manager_ipc::connect(&path).await.expect("connect");
        write_recorder_control_opener(&mut other, &session_id).await;
        handlers.recv().await.expect("accept loop");
        let verdict = TaskManagerMessage::read_from(&mut other).await.expect("verdict");
        let _ = writeln!(log.file, "other verdict: {verdict:?}");
        assert_eq!(
            verdict,
            TaskManagerMessage::RecorderControlVerdict(
                crate::task_manager_wire::RECORDER_CONTROL_REFUSED
            ),
            "a live recorder of another identity must keep the session"
        );

        // A raw session-id opener.
        let mut raw = crate::task_manager_ipc::connect(&path).await.expect("connect");
        raw.write_all(&(session_id.len() as u32).to_le_bytes()).await.expect("len");
        raw.write_all(session_id.as_bytes()).await.expect("id");
        let raw_handler = handlers.recv().await.expect("accept loop");

        // A process in a new user + PID namespace, as every sandbox runs.
        let mut opener = Vec::new();
        write_recorder_control_opener(&mut opener, &session_id).await;
        let mut nested =
            ah_ipc::peer::nested_namespace_peer::spawn(&path, &opener).expect("nested peer");
        let nested_handler = handlers.recv().await.expect("accept loop");
        let nested_read = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || nested.read_until_closed().expect("read")),
        )
        .await
        .expect("a refused connection must be closed")
        .expect("join");
        let _ = writeln!(log.file, "nested peer read {nested_read:?}");
        let mut expected = Vec::new();
        TaskManagerMessage::RecorderControlVerdict(
            crate::task_manager_wire::RECORDER_CONTROL_REFUSED,
        )
        .write_to(&mut expected)
        .await
        .expect("encode");
        assert_eq!(
            nested_read, expected,
            "a sandboxed process must read exactly one refusal"
        );
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), nested_handler).await;

        // Nor may it claim a session no recorder holds.
        let mut unclaimed_opener = Vec::new();
        write_recorder_control_opener(&mut unclaimed_opener, "ses-local-unclaimed").await;
        let mut nested = ah_ipc::peer::nested_namespace_peer::spawn(&path, &unclaimed_opener)
            .expect("nested peer");
        let unclaimed_handler = handlers.recv().await.expect("accept loop");
        let unclaimed_read = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || nested.read_until_closed().expect("read")),
        )
        .await
        .expect("a refused connection must be closed")
        .expect("join");
        let _ = writeln!(
            log.file,
            "nested peer, unclaimed session, read {unclaimed_read:?}"
        );
        assert_eq!(
            unclaimed_read, expected,
            "a sandboxed process must not claim a session no recorder holds"
        );
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), unclaimed_handler).await;
        assert!(
            !recorder_senders.lock().unwrap().contains_key("ses-local-unclaimed"),
            "no route was handed to the sandboxed process"
        );

        drop(raw);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), raw_handler).await;
        let current = recorder_senders
            .lock()
            .unwrap()
            .get(&session_id)
            .cloned()
            .expect("still registered");
        assert!(
            current.same_channel(&registered),
            "nothing may have displaced the session's own recorder"
        );
        assert_eq!(owners.lock().unwrap().len(), 1);
    }

    /// A connection whose peer is this test process (unsandboxed), as a real
    /// recorder's would be: only such a peer may register recorder control.
    #[cfg(unix)]
    fn attested_socket_pair() -> (
        tokio::net::UnixStream,
        ah_ipc::PeerProcess,
        tokio::net::UnixStream,
    ) {
        let (client, server) = tokio::net::UnixStream::pair().expect("socketpair");
        let peer = ah_ipc::PeerProcess::of_unix_stream(&server);
        (server, peer, client)
    }

    /// Open `stream` as `session_id`'s recorder-control connection.
    #[cfg(unix)]
    async fn write_recorder_control_opener(
        stream: &mut (impl tokio::io::AsyncWrite + Unpin),
        session_id: &str,
    ) {
        TaskManagerMessage::RegisterRecorderControl(
            crate::task_manager_wire::RegisterRecorderControlPayload::new(
                session_id,
                None,
                &crate::recorder_control::RecorderControlCapability::mint(),
            ),
        )
        .write_to(stream)
        .await
        .expect("write the recorder-control opener");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn task_workspace_rollback_executes_exact_production_cleanup_command() {
        use std::os::unix::fs::PermissionsExt as _;

        let mut log =
            TestLog::new("task_workspace_rollback_executes_exact_production_cleanup_command");
        let temp = tempfile::tempdir().expect("create cleanup command tempdir");
        let fake_ah = temp.path().join("ah");
        std::fs::write(
            &fake_ah,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$AH_CLEANUP_CAPTURE\"\n",
        )
        .expect("write fake ah");
        std::fs::set_permissions(&fake_ah, std::fs::Permissions::from_mode(0o755))
            .expect("make fake ah executable");
        let capture = temp.path().join("cleanup-argv.log");
        let _capture_guard = EnvVarGuard::new(
            "AH_CLEANUP_CAPTURE",
            Some(capture.to_str().expect("UTF-8 capture path")),
        );
        let workspace = WorkspacePrepareOutput {
            exec_path: temp.path().join("workspace with spaces"),
            working_copy: "isolated".to_string(),
            provider: "zfs".to_string(),
            cleanup_token: Some("zfs:cow-v2:4:snapclone".to_string()),
            task_branch: None,
            branch_id: Some("branch-rollback".to_string()),
            interpose: None,
        };

        cleanup_workspace_with_ah(&fake_ah, &workspace)
            .await
            .expect("production cleanup subprocess must succeed");
        let argv = std::fs::read_to_string(&capture).expect("read captured cleanup argv");
        writeln!(log.file, "cleanup_argv={argv:?}").expect("write cleanup regression log");
        assert_eq!(
            argv.lines().collect::<Vec<_>>(),
            vec![
                "agent",
                "workspace",
                "cleanup",
                "--cleanup-token",
                "zfs:cow-v2:4:snapclone",
                "--exec-path",
                workspace.exec_path.to_str().expect("UTF-8 workspace path"),
            ],
            "post-allocation task failures must invoke exact durable cleanup; log={}",
            log.path.display()
        );
    }

    /// A stand-in for the two `ah` subcommands the task manager shells out to
    /// while a Git-worktree task session lives: `ah branch create --json`
    /// (materializes the worktree the way `GitProvider` does — a detached
    /// `git worktree add` under `<AH_CACHE_HOME>/ah/git-worktrees`, reported
    /// with a `git:worktree:` token) and `ah agent workspace cleanup` (removes
    /// it with `git worktree remove --force` and prunes the repository, and
    /// appends its argv to `$AH_FAKE_AH_CAPTURE`). `ah-fs-snapshots` depends
    /// on this crate, so the real provider cannot run in-process here; what
    /// this layer pins is that the task manager invokes the cleanup for the
    /// workspace it prepared, with that workspace's token, at session end.
    #[cfg(unix)]
    const FAKE_AH_CLI: &str = r#"#!/bin/sh
set -eu
case "$1 $2" in
  "branch create")
    cwd=""
    while [ $# -gt 0 ]; do
      case "$1" in --cwd) cwd="$2"; shift ;; esac
      shift
    done
    sid="ah_fake_$$"
    worktree="$AH_CACHE_HOME/ah/git-worktrees/${sid}_main"
    mkdir -p "$(dirname "$worktree")"
    git -C "$cwd" worktree add --detach "$worktree" HEAD >/dev/null 2>&1
    printf '{"exec_path":"%s","working_copy":"worktree","provider":"git","cleanup_token":"git:worktree:%s:main","branch_id":"fake-branch"}\n' "$worktree" "$sid"
    ;;
  "agent workspace")
    [ "$3" = cleanup ] || { echo "fake ah: unsupported: $*" >&2; exit 2; }
    printf '%s\n' "$@" >> "$AH_FAKE_AH_CAPTURE"
    exec_path=""
    while [ $# -gt 0 ]; do
      case "$1" in --exec-path) exec_path="$2"; shift ;; esac
      shift
    done
    common_dir=$(git -C "$exec_path" rev-parse --path-format=absolute --git-common-dir)
    repo=$(dirname "$common_dir")
    git -C "$repo" worktree remove --force "$exec_path"
    git -C "$repo" worktree prune
    ;;
  *)
    echo "fake ah: unsupported: $*" >&2
    exit 2
    ;;
esac
"#;

    /// A scratch repository, a scratch cache root and the stand-in `ah`
    /// ([`FAKE_AH_CLI`]) wired up through `AH_BIN`, `AH_CACHE_HOME` and
    /// `AH_FAKE_AH_CAPTURE`, so a `Worktree` + `git` launch through the real
    /// `prepare_session` lands in the scratch cache and never in the host's.
    #[cfg(unix)]
    struct GitWorktreeSessionFixture {
        dir: tempfile::TempDir,
        repo: PathBuf,
        cache: PathBuf,
        capture: PathBuf,
        _ah_bin: EnvVarGuard,
        _cache_home: EnvVarGuard,
        _capture: EnvVarGuard,
    }

    #[cfg(unix)]
    impl GitWorktreeSessionFixture {
        fn new(test_name: &str) -> Self {
            use std::os::unix::fs::PermissionsExt as _;

            let dir = tempfile::Builder::new()
                .prefix(&format!("ah-core-{test_name}-"))
                .tempdir()
                .expect("create Git worktree session fixture");
            let repo = dir.path().join("repo");
            let cache = dir.path().join("cache");
            let capture = dir.path().join("cleanup-argv.log");
            std::fs::create_dir_all(&repo).expect("create scratch repository directory");
            std::fs::create_dir_all(&cache).expect("create scratch cache root");
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["config", "user.email", "test@example.invalid"],
                &["config", "user.name", "Test User"],
                &["config", "commit.gpgsign", "false"],
            ] {
                let status = std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .expect("run git");
                assert!(status.success(), "git {args:?} failed");
            }
            std::fs::write(repo.join("README.md"), "scratch\n").expect("write README");
            for args in [&["add", "."][..], &["commit", "-q", "-m", "initial"]] {
                let status = std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .expect("run git");
                assert!(status.success(), "git {args:?} failed");
            }

            let fake_ah = dir.path().join("ah");
            std::fs::write(&fake_ah, FAKE_AH_CLI).expect("write fake ah");
            std::fs::set_permissions(&fake_ah, std::fs::Permissions::from_mode(0o755))
                .expect("make fake ah executable");

            let ah_bin = EnvVarGuard::new("AH_BIN", Some(fake_ah.to_str().expect("UTF-8 path")));
            let cache_home =
                EnvVarGuard::new("AH_CACHE_HOME", Some(cache.to_str().expect("UTF-8 path")));
            let capture_guard = EnvVarGuard::new(
                "AH_FAKE_AH_CAPTURE",
                Some(capture.to_str().expect("UTF-8 path")),
            );
            Self {
                dir,
                repo,
                cache,
                capture,
                _ah_bin: ah_bin,
                _cache_home: cache_home,
                _capture: capture_guard,
            }
        }

        /// The scratch directory the fixture owns: a place for a test's own
        /// files, such as a task-manager database that must outlive one
        /// task-manager instance.
        fn dir_path(&self) -> &Path {
            self.dir.path()
        }

        /// Where the Git provider (and the stand-in) puts session worktrees.
        fn worktrees_dir(&self) -> PathBuf {
            self.cache.join("ah").join("git-worktrees")
        }

        /// The entries of the scratch cache's worktree directory.
        fn cache_entries(&self) -> Vec<String> {
            match std::fs::read_dir(self.worktrees_dir()) {
                Ok(entries) => entries
                    .map(|entry| {
                        entry.expect("read cache entry").file_name().to_string_lossy().into_owned()
                    })
                    .collect(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => panic!("read {}: {error}", self.worktrees_dir().display()),
            }
        }

        /// The worktrees the scratch repository registers (`git worktree list
        /// --porcelain`, the `worktree ` lines): the main one, plus one per
        /// session worktree still attached.
        fn registered_worktrees(&self) -> Vec<String> {
            let output = std::process::Command::new("git")
                .args(["worktree", "list", "--porcelain"])
                .current_dir(&self.repo)
                .reliable_output()
                .expect("run git worktree list");
            assert!(output.status.success(), "git worktree list failed");
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.strip_prefix("worktree "))
                .map(str::to_owned)
                .collect()
        }

        /// The argv of every `ah agent workspace cleanup` the stand-in ran.
        fn cleanup_invocations(&self) -> String {
            std::fs::read_to_string(&self.capture).unwrap_or_default()
        }

        /// A single-session launch of the scratch repository in a Git worktree:
        /// the shape `ah task --working-copy worktree --fs-snapshots git` hands
        /// to `prepare_session`.
        fn launch_params(&self, task_id: &str) -> crate::task_manager::TaskLaunchParams {
            use ah_domain_types::AgentSoftwareBuild;
            crate::task_manager::TaskLaunchParams::builder()
                .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                    repository: self.repo.to_string_lossy().to_string(),
                    branch: "main".to_string(),
                })
                .working_copy_mode(crate::WorkingCopyMode::Worktree)
                .fs_snapshots("git".to_string())
                .description("Git worktree task session".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-test".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                    tier: None,
                }])
                .agent_type(AgentSoftware::Codex)
                .split_mode(ah_domain_types::SplitMode::None)
                .focus(false)
                .record(true)
                .task_id(task_id.to_string())
                .build()
                .expect("build Git worktree launch params")
        }
    }

    /// Connect to the manager's recorder socket as `session_id`'s producer and
    /// report the agent's exit, the way the recorder does when the agent ends.
    #[cfg(unix)]
    async fn report_exit_status(socket_path: &Path, session_id: &str, code: u32) {
        let mut client =
            ah_ipc::connect(socket_path).await.expect("connect to the recorder socket");
        client
            .write_all(&(session_id.len() as u32).to_le_bytes())
            .await
            .expect("write session id length");
        client.write_all(session_id.as_bytes()).await.expect("write session id");
        client
            .write_all(&TaskManagerMessage::ExitStatus(code).to_length_prefixed_bytes())
            .await
            .expect("write exit status");
        client.shutdown().await.expect("close the recorder connection");
    }

    /// The first terminal state `watcher` reports, within a bounded wait.
    #[cfg(unix)]
    async fn wait_for_terminal_state(
        watcher: &mut tokio::sync::watch::Receiver<TaskState>,
    ) -> TaskState {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let current = *watcher.borrow_and_update();
                if matches!(
                    current,
                    TaskState::Completed
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Stopped
                        | TaskState::Merged
                ) {
                    return current;
                }
                watcher.changed().await.expect("status watcher stays open");
            }
        })
        .await
        .expect("the session reaches a terminal state")
    }

    /// Git-Based-Snapshots.md § Cleanup: a worktree the task manager prepared
    /// for a task session is removed when the session ends. The session is
    /// prepared through the real `prepare_session` (a `Worktree` + `git`
    /// launch), ends the way every recorded session does — its recorder
    /// reports the agent's exit on the task-manager socket — and once the
    /// manager has published the terminal state, the scratch cache holds no
    /// worktree and the scratch repository registers only its main one.
    ///
    /// Issue `2026-10-31-the-local-task-manager-never-removes-a-git-task-sessions-worktree`.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn git_task_session_worktree_is_removed_when_the_session_ends() {
        let mut log = TestLog::new("git_task_session_worktree_is_removed_when_the_session_ends");
        let (_ah_home, manager) = isolated_local_task_manager(
            "git_task_session_worktree_is_removed_when_the_session_ends",
        )
        .await;
        let fixture = GitWorktreeSessionFixture::new(
            "git_task_session_worktree_is_removed_when_the_session_ends",
        );
        let session_id = "git-worktree-session-end";

        let prepared = manager
            .prepare_session(fixture.launch_params(session_id))
            .await
            .expect("prepare a Git worktree session");
        let worktree = prepared
            .workspace_path
            .clone()
            .expect("a Worktree launch prepares an isolated workspace");
        let _ = writeln!(log.file, "prepared worktree: {}", worktree.display());
        assert!(
            worktree.starts_with(fixture.worktrees_dir()),
            "the session worktree must live in the scratch cache: {}",
            worktree.display()
        );
        assert_eq!(
            fixture.registered_worktrees().len(),
            2,
            "the scratch repository registers its main worktree and the session's"
        );

        let mut status = manager
            .task_status_watcher(session_id)
            .expect("a recorded session has a status watcher");
        report_exit_status(&manager.task_manager_socket_path, session_id, 0).await;
        let terminal = wait_for_terminal_state(&mut status).await;
        let _ = writeln!(log.file, "terminal state: {terminal:?}");
        assert_eq!(terminal, TaskState::Completed);

        let cache_entries = fixture.cache_entries();
        let registered = fixture.registered_worktrees();
        let cleanups = fixture.cleanup_invocations();
        let _ = writeln!(
            log.file,
            "cache entries after session end: {cache_entries:?}\nregistered worktrees after session end: {registered:?}\ncleanup invocations:\n{cleanups}"
        );
        assert!(
            cache_entries.is_empty(),
            "the session's worktree must be removed from the cache when the session ends; \
             still present: {cache_entries:?}; log={}",
            log.path.display()
        );
        assert_eq!(
            registered.len(),
            1,
            "only the main worktree may stay registered after the session ends; \
             registered: {registered:?}; log={}",
            log.path.display()
        );
        assert!(
            !worktree.exists(),
            "the session worktree directory must be gone: {}",
            worktree.display()
        );
        assert!(
            cleanups.contains("--cleanup-token\ngit:worktree:")
                && cleanups.contains(&format!("--exec-path\n{}", worktree.display())),
            "the cleanup must be invoked with the prepared workspace's token and path; \
             invocations:\n{cleanups}"
        );
    }

    /// Git-Based-Snapshots.md § Cleanup, "Task session worktrees": the removal
    /// is a durable obligation. A task manager prepares a Git worktree session
    /// and dies before the session ends (dropped without ever seeing the
    /// recorder's exit report — a daemon crash or restart). A new task manager
    /// on the same database finds the record, keeps the worktree while the
    /// session is reported live (its recorder reconnected within the grace
    /// period), and removes it — and discharges the record — once the session
    /// is not.
    ///
    /// Issue `2026-10-31-the-local-task-manager-never-removes-a-git-task-sessions-worktree`.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn recorded_git_worktree_obligation_survives_a_task_manager_restart() {
        use std::collections::HashSet;

        let mut log =
            TestLog::new("recorded_git_worktree_obligation_survives_a_task_manager_restart");
        let _ah_home =
            IsolatedAhHome::new("recorded_git_worktree_obligation_survives_a_task_manager_restart");
        let fixture = GitWorktreeSessionFixture::new(
            "recorded_git_worktree_obligation_survives_a_task_manager_restart",
        );
        let db_url = format!(
            "sqlite:{}",
            fixture.dir_path().join("task-manager.sqlite").display()
        );
        let config = || crate::AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        };
        let session_id = "git-worktree-session-restart";

        // The task manager that prepared the session.
        let before_restart =
            super::GenericLocalTaskManager::new_with_db_path(config(), None, &db_url)
                .await
                .expect("create the first task manager");
        let prepared = before_restart
            .prepare_session(fixture.launch_params(session_id))
            .await
            .expect("prepare a Git worktree session");
        let worktree =
            prepared.workspace_path.clone().expect("a Worktree launch prepares a workspace");
        let _ = writeln!(log.file, "prepared worktree: {}", worktree.display());
        assert_eq!(fixture.registered_worktrees().len(), 2);
        // It never sees the session end.
        drop(before_restart);

        // The task manager that starts in its place, on the same database.
        let after_restart =
            super::GenericLocalTaskManager::new_with_db_path(config(), None, &db_url)
                .await
                .expect("create the second task manager");

        // While the daemon reports the session's recorder as live, the worktree
        // is a running session's and is kept.
        let live: HashSet<String> = HashSet::from([session_id.to_string()]);
        let removed_while_live = after_restart
            .reconcile_session_workspaces(&live)
            .await
            .expect("reconcile with a live session");
        let _ = writeln!(log.file, "removed while live: {removed_while_live}");
        assert_eq!(
            removed_while_live, 0,
            "a live session's worktree is never removed"
        );
        assert!(
            worktree.exists(),
            "the live session's worktree must be kept"
        );
        assert_eq!(fixture.registered_worktrees().len(), 2);

        // Once it is not, the recorded obligation is discharged.
        let removed = after_restart
            .reconcile_session_workspaces(&HashSet::new())
            .await
            .expect("reconcile after the session ended");
        let cache_entries = fixture.cache_entries();
        let registered = fixture.registered_worktrees();
        let _ = writeln!(
            log.file,
            "removed after end: {removed}\ncache entries: {cache_entries:?}\nregistered: {registered:?}\ncleanup invocations:\n{}",
            fixture.cleanup_invocations()
        );
        assert_eq!(
            removed,
            1,
            "the ended session's worktree is removed; log={}",
            log.path.display()
        );
        assert!(
            cache_entries.is_empty(),
            "cache still holds {cache_entries:?}"
        );
        assert_eq!(
            registered.len(),
            1,
            "only the main worktree stays registered: {registered:?}"
        );
        assert!(!worktree.exists());

        // The record went with the worktree: a further pass has nothing to do.
        let removed_again = after_restart
            .reconcile_session_workspaces(&HashSet::new())
            .await
            .expect("reconcile with nothing recorded");
        assert_eq!(removed_again, 0, "a discharged obligation is not retried");
    }

    /// Git-Based-Snapshots.md § Cleanup, "Task session worktrees": only a task
    /// manager that outlives its sessions records the removal obligation
    /// durably. One that does not (`ah task`'s in-process manager, gone with
    /// the CLI right after the launch) prepares a Git worktree session and is
    /// dropped; a durable task manager on the same database — the daemon's,
    /// at its next start — reconciles with no live session at all and must
    /// not touch that worktree: it has no record of it, and the session may
    /// still be running there.
    ///
    /// Issue `2026-10-31-the-local-task-manager-never-removes-a-git-task-sessions-worktree`.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_task_manager_that_exits_with_its_launcher_leaves_no_obligation_for_the_daemon_to_reap()
     {
        use std::collections::HashSet;

        let mut log = TestLog::new(
            "a_task_manager_that_exits_with_its_launcher_leaves_no_obligation_for_the_daemon_to_reap",
        );
        let _ah_home = IsolatedAhHome::new(
            "a_task_manager_that_exits_with_its_launcher_leaves_no_obligation_for_the_daemon_to_reap",
        );
        let fixture = GitWorktreeSessionFixture::new(
            "a_task_manager_that_exits_with_its_launcher_leaves_no_obligation_for_the_daemon_to_reap",
        );
        let db_url = format!(
            "sqlite:{}",
            fixture.dir_path().join("task-manager.sqlite").display()
        );
        let config = || crate::AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        };
        let session_id = "git-worktree-session-launcher-exits";

        // The launcher's task manager: it will not live to see the session end.
        let launcher = super::GenericLocalTaskManager::new_with_db_path(config(), None, &db_url)
            .await
            .expect("create the launcher's task manager")
            .without_durable_workspace_obligations();
        let prepared = launcher
            .prepare_session(fixture.launch_params(session_id))
            .await
            .expect("prepare a Git worktree session");
        let worktree =
            prepared.workspace_path.clone().expect("a Worktree launch prepares a workspace");
        let _ = writeln!(log.file, "prepared worktree: {}", worktree.display());
        assert_eq!(fixture.registered_worktrees().len(), 2);
        drop(launcher);

        // The daemon's task manager starts on the same database and sees no
        // live session: the launcher's recorder socket was never its own.
        let daemon = super::GenericLocalTaskManager::new_with_db_path(config(), None, &db_url)
            .await
            .expect("create the daemon's task manager");
        let removed = daemon
            .reconcile_session_workspaces(&HashSet::new())
            .await
            .expect("reconcile with no live session");
        let cache_entries = fixture.cache_entries();
        let registered = fixture.registered_worktrees();
        let _ = writeln!(
            log.file,
            "removed: {removed}\ncache entries: {cache_entries:?}\nregistered: {registered:?}\ncleanup invocations:\n{}",
            fixture.cleanup_invocations()
        );
        assert_eq!(
            removed,
            0,
            "a worktree the daemon has no record of is never removed; log={}",
            log.path.display()
        );
        assert!(
            worktree.exists(),
            "the launcher's worktree must survive the daemon's reconciliation: {}",
            worktree.display()
        );
        assert_eq!(
            registered.len(),
            2,
            "the scratch repository still registers the session's worktree: {registered:?}"
        );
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

    struct IsolatedAhHome {
        _dir: tempfile::TempDir,
        _guard: EnvVarGuard,
    }

    impl IsolatedAhHome {
        fn new(test_name: &str) -> Self {
            let dir = tempfile::Builder::new()
                .prefix(&format!("ah-core-{test_name}-"))
                .tempdir()
                .expect("create isolated AH_HOME");
            let ah_home = dir.path().to_str().expect("isolated AH_HOME path should be utf8");
            Self {
                _guard: EnvVarGuard::new("AH_HOME", Some(ah_home)),
                _dir: dir,
            }
        }
    }

    /// A workspace lifecycle over a scratch database, for the tests that drive
    /// `handle_recorder_connection` without a task manager. The directory is
    /// returned so the caller keeps the database alive for the handler.
    async fn scratch_workspace_lifecycle() -> (
        tempfile::TempDir,
        crate::session_workspace_cleanup::SessionWorkspaceLifecycle,
    ) {
        let dir = tempfile::tempdir().expect("create scratch database directory");
        let db_url = format!(
            "sqlite:{}",
            dir.path().join("task-manager.sqlite").display()
        );
        let db = crate::db::DatabaseManager::with_path(&db_url)
            .await
            .expect("open scratch database");
        (
            dir,
            crate::session_workspace_cleanup::SessionWorkspaceLifecycle::new(db),
        )
    }

    async fn isolated_local_task_manager(
        test_name: &str,
    ) -> (IsolatedAhHome, super::GenericLocalTaskManager) {
        let ah_home = IsolatedAhHome::new(test_name);
        let manager = super::GenericLocalTaskManager::new(
            crate::AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            None,
        )
        .await
        .expect("create local task manager");
        (ah_home, manager)
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// The most bytes a `PtyLineExtractor` may allocate for its line, whatever
    /// the output (audit-mgr #681): its first and last 4096 bytes, with room
    /// for allocator rounding. An unbounded buffer passes it within the
    /// first megabyte.
    const PTY_LINE_HELD_MAX: usize = 4 * 4096;

    /// The longest line a `PtyLineExtractor` emits: 4096 bytes, a space and
    /// the truncation marker.
    const PTY_LINE_EMITTED_MAX: usize = 4096 + 1 + crate::scan_budget::TRUNCATION_MARKER.len();

    #[test]
    #[serial_test::parallel(env)]
    fn pty_line_extractor_bounds_a_100_mib_line_and_marks_it() {
        // #681: one line of 100 MiB, fed in 1 MiB chunks with the partial
        // status probe the session loop runs after each.
        let mut log = TestLog::new("pty_line_extractor_bounds_a_100_mib_line_and_marks_it");
        let mut extractor = PtyLineExtractor::default();
        let chunk = vec![b'x'; 1 << 20];
        for index in 0..100 {
            let lines = extractor.push(&chunk);
            let partial = extractor.maybe_partial_status_line();
            assert!(
                lines.is_empty() && partial.is_none(),
                "chunk {index}: {} lines, partial {:?} (log: {})",
                lines.len(),
                partial.map(|(line, _)| line.len()),
                log.path.display()
            );
            assert!(
                extractor.current.capacity() <= PTY_LINE_HELD_MAX,
                "chunk {index}: the line buffer holds {} bytes (log: {})",
                extractor.current.capacity(),
                log.path.display()
            );
        }
        let lines = extractor.push(b"\n");
        let _ = writeln!(
            log.file,
            "line lengths: {:?}",
            lines.iter().map(String::len).collect::<Vec<_>>()
        );
        assert_eq!(lines.len(), 1, "log: {}", log.path.display());
        let line = &lines[0];
        assert!(
            line.starts_with(&"x".repeat(4096)),
            "log: {}",
            log.path.display()
        );
        assert!(
            line.ends_with(crate::scan_budget::TRUNCATION_MARKER),
            "the cut line carries no truncation marker: ...{:?} (log: {})",
            &line[line.len().saturating_sub(32)..],
            log.path.display()
        );
        assert!(
            line.len() <= PTY_LINE_EMITTED_MAX,
            "log: {}",
            log.path.display()
        );

        // The control: a normal line after it is unchanged.
        assert_eq!(
            extractor.push(b"normal \x1b[1mline\x1b[0m\n"),
            vec!["normal line".to_string()]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pty_line_extractor_bounds_a_million_lines_in_one_chunk() {
        // #681: one PTY chunk of a million lines.
        let mut log = TestLog::new("pty_line_extractor_bounds_a_million_lines_in_one_chunk");
        let mut extractor = PtyLineExtractor::default();
        let mut chunk = Vec::new();
        for index in 0..1_000_000 {
            chunk.extend_from_slice(format!("line {index}\n").as_bytes());
        }
        let lines = extractor.push(&chunk);
        let _ = writeln!(
            log.file,
            "{} lines; first {:?}; last {:?}",
            lines.len(),
            lines.first(),
            lines.last()
        );
        assert!(
            lines.len() <= 4096 + 1,
            "one chunk emitted {} lines (log: {})",
            lines.len(),
            log.path.display()
        );
        let bytes: usize = lines.iter().map(String::len).sum();
        assert!(bytes <= (1 << 20) + 128, "one chunk emitted {bytes} bytes");
        // The latest lines are kept, after a marker that counts the others.
        assert!(
            lines[0].starts_with(crate::scan_budget::TRUNCATION_MARKER),
            "no truncation marker first: {:?} (log: {})",
            lines[0],
            log.path.display()
        );
        let kept = lines.len() - 1;
        assert!(
            lines[0].contains(&format!(" {} lines ", 1_000_000 - kept)),
            "the marker does not count the lines left out: {:?}",
            lines[0]
        );
        assert_eq!(lines.last().map(String::as_str), Some("line 999999"));
        assert_eq!(lines[1], format!("line {}", 1_000_000 - kept));

        // The control: a chunk within the budget is unchanged.
        assert_eq!(
            extractor.push(b"one\ntwo\r\nthree\n"),
            ["one", "two", "three"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pty_line_extractor_stays_bounded_on_fuzzed_and_nested_output() {
        // #681: 16 MiB of seeded random output mixing deeply nested,
        // never-closed escape introducers, long runs without a line end,
        // line ends, backspaces and random bytes.
        let mut log = TestLog::new("pty_line_extractor_stays_bounded_on_fuzzed_and_nested_output");
        let mut extractor = PtyLineExtractor::default();
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut lines_seen = 0usize;
        for round in 0..64 {
            let mut chunk = Vec::with_capacity(320 * 1024);
            while chunk.len() < 256 * 1024 {
                match next() % 8 {
                    0 => {
                        for _ in 0..1024 {
                            chunk.extend_from_slice(b"\x1b[\x1b]\x1b");
                        }
                    }
                    1 => {
                        let byte = b'a' + (next() % 26) as u8;
                        chunk.extend(std::iter::repeat_n(byte, 64 * 1024));
                    }
                    2 => chunk.push(b'\n'),
                    3 => chunk.push(b'\r'),
                    4 => chunk.push(0x08),
                    _ => chunk.push((next() & 0xff) as u8),
                }
            }
            let lines = extractor.push(&chunk);
            let _ = extractor.maybe_partial_status_line();
            lines_seen += lines.len();
            assert!(
                lines.len() <= 4096 + 1,
                "round {round}: {} lines",
                lines.len()
            );
            if let Some(long) = lines.iter().find(|line| line.len() > PTY_LINE_EMITTED_MAX) {
                panic!(
                    "round {round}: a line of {} bytes (log: {})",
                    long.len(),
                    log.path.display()
                );
            }
            assert!(
                extractor.current.capacity() <= PTY_LINE_HELD_MAX,
                "round {round}: the line buffer holds {} bytes (log: {})",
                extractor.current.capacity(),
                log.path.display()
            );
        }
        let _ = writeln!(log.file, "lines seen: {lines_seen}");
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::serial(env)]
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
    #[serial_test::serial(env)]
    fn resolve_user_shell_falls_back_to_env() {
        let mut log = TestLog::new("resolve_user_shell_falls_back_to_env");
        let _guard = EnvVarGuard::new("SHELL", Some("/bin/fish"));
        let workspace = PathBuf::from("workspace");
        let resolved = resolve_user_shell(None, &workspace);
        let _ = writeln!(log.file, "resolved: {resolved}");
        assert_eq!(resolved, "/bin/fish");
    }

    #[test]
    #[serial_test::parallel(env)]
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

    /// Verifies that prefer_user_bin_dirs_in_path() promotes the user's
    /// ~/.local/bin to the front of PATH.
    ///
    /// Uses `_AH_TEST_HOME` to redirect `resolve_real_user_home()` into a
    /// writable temp directory. This avoids depending on the real passwd
    /// home being writable — on NixOS CI runners, the passwd home may live
    /// on a read-only filesystem (error code 30, EROFS).
    #[test]
    #[serial_test::serial(env)]
    #[cfg(unix)]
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

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recorder_exit_status_marks_session_completed() {
        let mut log = TestLog::new("recorder_exit_status_marks_session_completed");

        let (server, mut client) = tokio::io::duplex(4096);

        let session_id = "test-session-1".to_string();
        let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (status_tx, status_rx) =
            tokio::sync::watch::channel(ah_domain_types::TaskState::Running);
        let status_watchers = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), status_tx)]),
        ));
        let stop_requested = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::clone(&status_watchers),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::clone(&stop_requested),
            workspace_lifecycle,
        ));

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
        assert_eq!(*status_rx.borrow(), ah_domain_types::TaskState::Completed);

        handler.await.expect("handler join");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recorder_register_runner_marks_session_completed() {
        let mut log = TestLog::new("recorder_register_runner_marks_session_completed");

        let (server, mut client) = tokio::io::duplex(4096);

        let session_id = "test-session-register-runner".to_string();
        let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (status_tx, status_rx) =
            tokio::sync::watch::channel(ah_domain_types::TaskState::Running);
        let status_watchers = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), status_tx)]),
        ));
        let stop_requested = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::clone(&status_watchers),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::clone(&stop_requested),
            workspace_lifecycle,
        ));

        crate::task_manager_wire::TaskManagerMessage::RegisterRunner(
            crate::task_manager_wire::RegisterRunnerPayload {
                session_id: session_id.as_bytes().to_vec(),
                runner_protocol_version: crate::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
                last_event_seq: 0,
            },
        )
        .write_to(&mut client)
        .await
        .expect("write RegisterRunner");
        crate::task_manager_wire::TaskManagerMessage::ExitStatus(0)
            .write_to(&mut client)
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
        assert_eq!(*status_rx.borrow(), ah_domain_types::TaskState::Completed);

        handler.await.expect("handler join");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn event_runner_terminal_publication_waits_for_clean_eof() {
        let mut log = TestLog::new("event_runner_terminal_publication_waits_for_clean_eof");
        let (server, mut client) = tokio::io::duplex(4096);
        let session_id = "event-runner-terminal-publication".to_string();
        let (event_tx, mut event_rx) = tokio::sync::broadcast::channel(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), event_tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (status_tx, status_rx) =
            tokio::sync::watch::channel(ah_domain_types::TaskState::Running);
        let status_watchers = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), status_tx)]),
        ));

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            event_senders,
            status_watchers,
            recorder_senders,
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            workspace_lifecycle,
        ));
        TaskManagerMessage::RegisterRunner(crate::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: crate::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .expect("register event runner");
        let capability = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication capability timeout")
        .expect("terminal publication capability missing");
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));

        for status in [
            ah_rest_api_contract::SessionStatus::Failed,
            ah_rest_api_contract::SessionStatus::Running,
            ah_rest_api_contract::SessionStatus::Completed,
        ] {
            TaskManagerMessage::SessionEvent(ah_rest_api_contract::SessionEvent::status(
                status,
                chrono::Utc::now().timestamp_millis() as u64,
            ))
            .write_to(&mut client)
            .await
            .expect("write runner status");
        }
        for expected in [
            ah_domain_types::TaskState::Failed,
            ah_domain_types::TaskState::Running,
            ah_domain_types::TaskState::Completed,
        ] {
            let received = tokio::time::timeout(std::time::Duration::from_secs(1), event_rx.recv())
                .await
                .expect("status event timeout")
                .expect("status event missing");
            let _ = writeln!(log.file, "before EOF event: {received:?}");
            assert!(matches!(
                received,
                crate::task_manager::SessionEvent::Status { status, .. } if status == expected
            ));
        }
        assert_eq!(
            *status_rx.borrow(),
            ah_domain_types::TaskState::Running,
            "terminal-looking turn events must not advance authoritative process state"
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                TaskManagerMessage::read_from(&mut client),
            )
            .await
            .is_err(),
            "terminal publication was acknowledged before producer EOF"
        );

        client.shutdown().await.expect("half-close event runner");
        let acknowledgement = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication acknowledgement timeout")
        .expect("terminal publication acknowledgement missing");
        handler.await.expect("handler join");
        let _ = writeln!(
            log.file,
            "acknowledgement={acknowledgement:?} final_watch={:?}",
            *status_rx.borrow()
        );

        assert_eq!(
            acknowledgement,
            TaskManagerMessage::TerminalStatusPublished(1)
        );
        assert_eq!(*status_rx.borrow(), ah_domain_types::TaskState::Completed);
    }

    /// The explicit [`TaskManagerMessage::ProducerDrained`] frame must be a
    /// sufficient publication barrier *on its own*, with no transport
    /// half-close at all. That is the only barrier available over a Windows
    /// named pipe, whose `poll_shutdown` tokio implements as a plain flush.
    ///
    /// The connection deliberately stays open for the whole assertion, so this
    /// cannot accidentally pass via the legacy EOF path.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn event_runner_terminal_publication_honors_explicit_producer_drain() {
        let mut log =
            TestLog::new("event_runner_terminal_publication_honors_explicit_producer_drain");
        let (server, mut client) = tokio::io::duplex(4096);
        let session_id = "event-runner-explicit-producer-drain".to_string();
        let (event_tx, mut event_rx) = tokio::sync::broadcast::channel(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), event_tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (status_tx, status_rx) =
            tokio::sync::watch::channel(ah_domain_types::TaskState::Running);
        let status_watchers = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), status_tx)]),
        ));

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            event_senders,
            status_watchers,
            recorder_senders,
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            workspace_lifecycle,
        ));
        TaskManagerMessage::RegisterRunner(crate::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: crate::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .expect("register event runner");
        let capability = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication capability timeout")
        .expect("terminal publication capability missing");
        assert_eq!(capability, TaskManagerMessage::TerminalStatusPublished(0));

        // Same shape as the clean-EOF sibling: a failed ACP turn, recovery, and
        // only then the real process-exit status.
        for status in [
            ah_rest_api_contract::SessionStatus::Failed,
            ah_rest_api_contract::SessionStatus::Running,
            ah_rest_api_contract::SessionStatus::Completed,
        ] {
            TaskManagerMessage::SessionEvent(ah_rest_api_contract::SessionEvent::status(
                status,
                chrono::Utc::now().timestamp_millis() as u64,
            ))
            .write_to(&mut client)
            .await
            .expect("write runner status");
        }
        for expected in [
            ah_domain_types::TaskState::Failed,
            ah_domain_types::TaskState::Running,
            ah_domain_types::TaskState::Completed,
        ] {
            let received = tokio::time::timeout(std::time::Duration::from_secs(1), event_rx.recv())
                .await
                .expect("status event timeout")
                .expect("status event missing");
            let _ = writeln!(log.file, "before drain event: {received:?}");
            assert!(matches!(
                received,
                crate::task_manager::SessionEvent::Status { status, .. } if status == expected
            ));
        }
        assert_eq!(
            *status_rx.borrow(),
            ah_domain_types::TaskState::Running,
            "terminal-looking turn events must not advance authoritative process state"
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                TaskManagerMessage::read_from(&mut client),
            )
            .await
            .is_err(),
            "terminal publication was acknowledged before the producer drain"
        );

        TaskManagerMessage::ProducerDrained(
            crate::task_manager_wire::PRODUCER_DRAINED_VERSION_CURRENT,
        )
        .write_to(&mut client)
        .await
        .expect("announce the producer drain");
        let acknowledgement = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("terminal publication acknowledgement timeout")
        .expect("terminal publication acknowledgement missing");
        handler.await.expect("handler join");
        let _ = writeln!(
            log.file,
            "acknowledgement={acknowledgement:?} final_watch={:?}",
            *status_rx.borrow()
        );

        assert_eq!(
            acknowledgement,
            TaskManagerMessage::TerminalStatusPublished(1)
        );
        assert_eq!(*status_rx.borrow(), ah_domain_types::TaskState::Completed);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn event_runner_disconnect_preserves_recorder_control_and_live_status() {
        let mut log =
            TestLog::new("event_runner_disconnect_preserves_recorder_control_and_live_status");
        let (server, mut client) = tokio::io::duplex(4096);
        let session_id = "event-runner-is-not-recorder".to_string();
        let (event_tx, mut event_rx) =
            tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), event_tx)]),
        ));
        let (control_tx, _control_rx) =
            tokio::sync::mpsc::unbounded_channel::<TaskManagerMessage>();
        let expected_control = control_tx.clone();
        let recorder_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), control_tx)]),
        ));
        let (status_tx, status_rx) =
            tokio::sync::watch::channel(ah_domain_types::TaskState::Running);
        let status_watchers = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), status_tx)]),
        ));

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::clone(&status_watchers),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            workspace_lifecycle,
        ));
        TaskManagerMessage::RegisterRunner(crate::task_manager_wire::RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: crate::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        })
        .write_to(&mut client)
        .await
        .expect("register event runner");
        drop(client);
        handler.await.expect("handler join");

        let current_control = recorder_senders
            .lock()
            .expect("recorder senders lock")
            .get(&session_id)
            .cloned()
            .expect("recorder control sender must remain registered");
        let event = event_rx.try_recv();
        writeln!(
            log.file,
            "status={:?} event={:?}",
            *status_rx.borrow(),
            event
        )
        .expect("write regression log");
        assert!(current_control.same_channel(&expected_control));
        assert_eq!(*status_rx.borrow(), ah_domain_types::TaskState::Running);
        assert!(matches!(
            event,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn superseded_recorder_cleanup_preserves_new_control_sender() {
        let mut log = TestLog::new("superseded_recorder_cleanup_preserves_new_control_sender");
        let session_id = "recorder-reconnect".to_string();
        let (old_tx, _old_rx) = tokio::sync::mpsc::unbounded_channel::<TaskManagerMessage>();
        let old_identity = old_tx.downgrade();
        let (new_tx, _new_rx) = tokio::sync::mpsc::unbounded_channel::<TaskManagerMessage>();
        let expected_new = new_tx.clone();
        let new_identity = new_tx.downgrade();
        let senders = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::from(
            [(session_id.clone(), new_tx)],
        )));

        super::GenericLocalTaskManager::remove_recorder_sender_if_current(
            &senders,
            &session_id,
            &old_identity,
        );
        assert!(!super::GenericLocalTaskManager::recorder_sender_is_current(
            &senders,
            &session_id,
            &old_identity,
        ));
        assert!(super::GenericLocalTaskManager::recorder_sender_is_current(
            &senders,
            &session_id,
            &new_identity,
        ));
        let current = senders
            .lock()
            .expect("recorder senders lock")
            .get(&session_id)
            .cloned()
            .expect("new recorder sender must remain registered");
        writeln!(
            log.file,
            "preserved_new={}",
            current.same_channel(&expected_new)
        )
        .expect("write regression log");
        assert!(current.same_channel(&expected_new));
    }

    /// A session that has run **no turn** is prompted through exactly the same
    /// message as any other session, twice, with no empty-session branch in the
    /// delivery path.
    ///
    /// M8's sixth deliverable is that `ah session prompt <id>` "drives a
    /// session started empty exactly as it drives any other, with no special
    /// case for how the session began", and this is the layer where such a
    /// special case would live. Nothing here knows how the session started —
    /// `GenericLocalTaskManager::send_prompt` is a delegation to the subscriber
    /// registry — and that is the property under test, asserted rather than
    /// read: the two deliveries are compared frame for frame and differ only in
    /// their text and their operation id.
    ///
    /// Why *two* prompts: a session that accepted one and then refused the next
    /// would be a session with a first-turn special case, which is the failure
    /// the deliverable names. The first delivery is the one that would be
    /// treated specially, so the second is the control.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_session_started_empty_accepts_a_prompt_on_the_ordinary_path() {
        let mut log = TestLog::new("a_session_started_empty_accepts_a_prompt_on_the_ordinary_path");
        let (_ah_home, manager) = isolated_local_task_manager(
            "a_session_started_empty_accepts_a_prompt_on_the_ordinary_path",
        )
        .await;
        let session_id = "a-session-started-empty";

        // Premise: with nothing registered, delivery is refused. So what the
        // rest of this cell shows is the registration working, and not a
        // delivery that would "succeed" against no consumer at all.
        let before = manager.send_prompt(session_id, "too early".to_string()).await;
        let _ = writeln!(log.file, "before_registration={before:?}");
        assert!(
            before.as_ref().is_err_and(|error| error.contains("no live prompt subscriber")),
            "an unregistered session has no channel: {before:?}"
        );

        // A consumer registers — the shape an empty start's launcher produces
        // and, critically, the *only* shape: the launcher registers after its
        // ACP session starts and before it has dispatched any turn, so at this
        // point the session has run nothing.
        let (server, mut client) = tokio::io::duplex(8192);
        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            Default::default(),
            manager.prompt_subscribers.clone(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            workspace_lifecycle,
        ));
        TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec())
            .write_to(&mut client)
            .await
            .expect("register the prompt subscriber");
        let ready = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("readiness timed out")
        .expect("read readiness");
        assert_eq!(ready, TaskManagerMessage::PromptSubscriberReady(1));

        // Two deliveries, recorded as the consumer sees them.
        let mut delivered: Vec<(String, String)> = Vec::new();
        for text in ["first thing I say to it", "and the next thing"] {
            let delivery = {
                let manager = &manager;
                async move { manager.send_prompt(session_id, text.to_string()).await }
            };
            let consume = async {
                let frame = TaskManagerMessage::read_from(&mut client)
                    .await
                    .expect("read the delivered prompt");
                let TaskManagerMessage::SendPromptOperation(operation) = frame else {
                    panic!(
                        "an empty session's prompt arrives as SendPromptOperation, like \
                            every other session's: {frame:?}"
                    );
                };
                let operation_id =
                    String::from_utf8(operation.operation_id.clone()).expect("utf-8 id");
                let prompt = String::from_utf8(operation.prompt.clone()).expect("utf-8 prompt");
                TaskManagerMessage::PromptDeliveryAck(
                    crate::task_manager_wire::PromptDeliveryAckPayload {
                        operation_id: operation.operation_id,
                        accepted: 1,
                        detail: Vec::new(),
                    },
                )
                .write_to(&mut client)
                .await
                .expect("acknowledge");
                (operation_id, prompt)
            };
            let (result, observed) = tokio::join!(delivery, consume);
            let _ = writeln!(
                log.file,
                "sent={text:?} result={result:?} observed={observed:?}"
            );
            result.unwrap_or_else(|error| {
                panic!("delivering {text:?} to a session that has run no turn: {error}")
            });
            delivered.push(observed);
        }

        assert_eq!(
            delivered.iter().map(|(_, prompt)| prompt.as_str()).collect::<Vec<_>>(),
            vec!["first thing I say to it", "and the next thing"],
            "both prompts arrive, in order, and verbatim"
        );
        assert_ne!(
            delivered[0].0, delivered[1].0,
            "each delivery is its own operation, so a retry of one cannot replay the other"
        );
        // The frame is the same frame. If the first prompt to a turn-less
        // session needed a different message, these two would not be the same
        // variant — which the `let ... else` above has already refused — and
        // the ids would not be the only difference.
        assert!(
            delivered.iter().all(|(id, _)| !id.is_empty()),
            "both deliveries are stable operations: {delivered:?}"
        );

        drop(client);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handler).await;
    }

    /// A closed structured consumer must stop being advertised immediately.
    /// Waiting for the periodic heartbeat leaves a window where callers can
    /// select a dead capability and turn an otherwise pre-send rejection into
    /// an ambiguous transport attempt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prompt_subscriber_eof_unregisters_without_waiting_for_heartbeat() {
        let mut log =
            TestLog::new("prompt_subscriber_eof_unregisters_without_waiting_for_heartbeat");
        let (server, mut client) = tokio::io::duplex(4096);
        let registry = crate::structured_prompt::PromptSubscriberRegistry::new();
        let session_id = "prompt-subscriber-eof";
        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            Default::default(),
            registry.clone(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            workspace_lifecycle,
        ));

        TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec())
            .write_to(&mut client)
            .await
            .expect("write prompt subscriber registration");
        let ready = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            TaskManagerMessage::read_from(&mut client),
        )
        .await
        .expect("prompt subscriber readiness timeout")
        .expect("read prompt subscriber readiness");
        let ready_before_close = registry.is_ready(session_id).await;
        let _ = writeln!(
            log.file,
            "ready_frame={ready:?} ready_before_close={ready_before_close}"
        );
        assert_eq!(ready, TaskManagerMessage::PromptSubscriberReady(1));
        assert!(ready_before_close);

        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(1), handler)
            .await
            .expect("prompt subscriber handler did not observe EOF")
            .expect("prompt subscriber handler panicked");
        let ready_after_close = registry.is_ready(session_id).await;
        let _ = writeln!(log.file, "ready_after_close={ready_after_close}");
        assert!(
            !ready_after_close,
            "closed prompt subscriber must be removed before the heartbeat"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn stop_requested_exit_maps_to_cancelled() {
        let mut log = TestLog::new("stop_requested_exit_maps_to_cancelled");

        let (server, mut client) = tokio::io::duplex(4096);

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

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::clone(&stop_requested),
            workspace_lifecycle,
        ));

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

    /// NI-M7 (2): when a recorder sends `ExitStatus` with a non-zero code and
    /// no stop was requested, the agent crashed: the session's execution is
    /// lost (`interrupted`), which a task card reads as `Stopped`, as it reads
    /// the recorder's own `interrupted` — not `Failed`. The task manager still
    /// logs the exit with its code, at error level and via tracing, so the
    /// death appears in the structured log file (the 2026-02-10 regression:
    /// 3 agents died silently with zero tracing evidence). An exit `0` stays
    /// `Completed`, and an exit whose status the recorder never saw
    /// (`u32::MAX`) stays `Failed`.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_ni_m7_2_a_non_zero_exit_status_reads_as_a_lost_execution() {
        let mut log = TestLog::new("test_ni_m7_2_a_non_zero_exit_status_reads_as_a_lost_execution");

        let (server, mut client) = tokio::io::duplex(4096);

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

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::clone(&stop_requested),
            workspace_lifecycle,
        ));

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
            Some(ah_domain_types::TaskState::Stopped),
            "a non-zero exit no stop explains is a lost execution, not a failure"
        );
        assert!(
            log_message.as_deref().unwrap_or("").contains("101"),
            "log message should contain exit code: got {:?}",
            log_message
        );

        handler.await.expect("handler join");

        // The same rule for `PtyExit`, which shares it.
        assert_eq!(
            super::agent_exit_task_state(0, false).0,
            TaskState::Completed
        );
        assert_eq!(
            super::agent_exit_task_state(u32::MAX, false).0,
            TaskState::Failed
        );
        assert_eq!(
            super::agent_exit_task_state(1, true).0,
            TaskState::Cancelled
        );
    }

    /// Regression test: when a recorder disconnects WITHOUT sending ExitStatus
    /// or PtyExit, the task manager's safety-net fallback must emit
    /// TaskState::Failed AND log via tracing.
    /// See: 3 agents died silently on 2026-02-10 — the socket closed but no
    /// death event was written to the structured log.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recorder_disconnect_without_exit_marks_failed() {
        let mut log = TestLog::new("recorder_disconnect_without_exit_marks_failed");

        let (server, peer, mut client) = attested_socket_pair();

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

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            peer,
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::clone(&stop_requested),
            workspace_lifecycle,
        ));

        // Send session ID only, then immediately close the socket.
        // This simulates a recorder process being killed before it can send
        // PtyExit or ExitStatus.
        write_recorder_control_opener(&mut client, &session_id).await;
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
    #[serial_test::parallel(env)]
    async fn send_prompt_never_falls_back_to_primary_recorder() {
        let mut log = TestLog::new("send_prompt_never_falls_back_to_primary_recorder");
        let (_ah_home, manager) =
            isolated_local_task_manager("send_prompt_never_falls_back_to_primary_recorder").await;
        let session_id = "direct-noninteractive-session".to_string();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        manager
            .recorder_senders
            .lock()
            .expect("recorder_senders lock")
            .insert(session_id.clone(), sender);

        let result = manager.send_prompt(&session_id, "follow up".to_string()).await;
        let recorder_message = receiver.try_recv();
        let _ = writeln!(
            log.file,
            "result={result:?} recorder_message={recorder_message:?}"
        );

        assert!(
            result.as_ref().is_err_and(|error| error.contains("no live prompt subscriber")),
            "a recorder-only session must reject structured prompt delivery: {result:?}"
        );
        assert!(
            matches!(
                recorder_message,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "SendPrompt must never be queued to a recorder that ignores it"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn empty_typed_prompt_subscriber_registration_is_rejected() {
        let mut log = TestLog::new("empty_typed_prompt_subscriber_registration_is_rejected");
        let (mut client, server) = tokio::io::duplex(256);
        let writer = tokio::spawn(async move {
            TaskManagerMessage::RegisterPromptSubscriber(Vec::new())
                .write_to(&mut client)
                .await
        });
        let mut server: crate::task_manager_ipc::BoxedIpcStream = Box::new(server);

        let result =
            super::GenericLocalTaskManager::read_connection_registration(&mut server).await;
        writer.await.expect("registration writer task").expect("write registration");
        let error = match result {
            Ok(_) => panic!("empty typed registration was accepted"),
            Err(error) => error,
        };
        let _ = writeln!(log.file, "error={error:#}");

        assert!(
            error.to_string().contains("session ID is empty"),
            "empty typed registration must be rejected: {error:#}"
        );
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn stalled_connection_registration_is_bounded() {
        let mut log = TestLog::new("stalled_connection_registration_is_bounded");
        let (server, _client) = tokio::io::duplex(64);
        let registry = crate::structured_prompt::PromptSubscriberRegistry::new();
        // The scratch database opens through sqlx's connection timeouts, which
        // fire at once under the paused clock; open it on the real one.
        tokio::time::resume();
        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        tokio::time::pause();
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            ah_ipc::PeerProcess::unknown(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            Default::default(),
            registry.clone(),
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            workspace_lifecycle,
        ));

        tokio::task::yield_now().await;
        tokio::time::advance(
            TASK_MANAGER_REGISTRATION_TIMEOUT + std::time::Duration::from_millis(1),
        )
        .await;
        let result = handler.await;
        let ready = registry.is_ready("never-registered").await;
        let _ = writeln!(log.file, "handler={result:?} ready={ready}");

        assert!(
            result.is_ok(),
            "registration timeout handler panicked: {result:?}"
        );
        assert!(!ready);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn stop_task_sends_interrupt_only() {
        let mut log = TestLog::new("stop_task_sends_interrupt_only");

        let (_ah_home, manager) =
            isolated_local_task_manager("stop_task_sends_interrupt_only").await;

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
    #[serial_test::parallel(env)]
    async fn clear_task_sends_terminate_then_kill() {
        let mut log = TestLog::new("clear_task_sends_terminate_then_kill");

        let (_ah_home, manager) =
            isolated_local_task_manager("clear_task_sends_terminate_then_kill").await;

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

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recorder_disconnect_marks_session_failed() {
        let mut log = TestLog::new("recorder_disconnect_marks_session_failed");

        let (server, peer, mut client) = attested_socket_pair();

        let session_id = "test-session-3".to_string();
        let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::task_manager::SessionEvent>(16);
        let event_senders = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), tx)]),
        ));
        let recorder_senders =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let (status_tx, status_rx) =
            tokio::sync::watch::channel(ah_domain_types::TaskState::Running);
        let status_watchers = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::from([(session_id.clone(), status_tx)]),
        ));
        let stop_requested = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));

        let (_lifecycle_dir, workspace_lifecycle) = scratch_workspace_lifecycle().await;
        let handler = tokio::spawn(super::GenericLocalTaskManager::handle_recorder_connection(
            Box::new(server),
            peer,
            std::sync::Arc::clone(&event_senders),
            std::sync::Arc::clone(&status_watchers),
            std::sync::Arc::clone(&recorder_senders),
            Default::default(),
            crate::structured_prompt::PromptSubscriberRegistry::new(),
            std::sync::Arc::clone(&stop_requested),
            workspace_lifecycle,
        ));

        write_recorder_control_opener(&mut client, &session_id).await;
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
        assert_eq!(
            *status_rx.borrow(),
            ah_domain_types::TaskState::Failed,
            "the lossless status watcher must agree with the broadcast EOF fallback"
        );

        handler.await.expect("handler join");
    }

    // ── PtyStatusClassifier tests ───────────────────────────────────────────
    //
    // These tests verify that PTY log lines are correctly classified as
    // idle/active state transitions. They were originally tested at the TUI
    // layer via event_processing_tests.rs but belong here now that the
    // classification logic lives in the local task manager.

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// DS-114: Broadcast channel capacity prevents `Lagged` errors.
    ///
    /// The broadcast channel buffer must be >= 1000 to handle high-volume
    /// PTY output from concurrent agents without receivers hitting `Lagged`.
    /// This test verifies the capacity by sending 1000 events without any
    /// receiver reading — a `Lagged` error would prove the buffer is too small.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// M13c N3a: `prepare_session` returns a `PreparedSession` with the
    /// session id, recorder socket path, agent argv, env, and working
    /// directory populated. Uses InPlace mode so we don't shell out to
    /// `ah agent workspace prepare`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepare_session_returns_populated_prepared_session() {
        use crate::task_manager::StartingPoint;
        use ah_domain_types::AgentSoftwareBuild;

        let (_ah_home, manager) =
            isolated_local_task_manager("prepare_session_returns_populated_prepared_session").await;

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("prepare_session unit test".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-test".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .split_mode(ah_domain_types::SplitMode::None)
            .focus(false)
            .record(true)
            .task_id("prepare-session-test".to_string())
            .build()
            .expect("build params");

        let prepared = manager
            .prepare_session(params)
            .await
            .expect("prepare_session should succeed for single-session InPlace launch");

        assert_eq!(prepared.session_id, "prepare-session-test");
        // The recorder socket path is allocated by the constructor; just
        // assert it's the same one the manager reports.
        assert_eq!(
            prepared.recorder_socket_path,
            manager.task_manager_socket_path
        );
        #[cfg(unix)]
        assert!(
            manager.task_manager_socket_path.exists(),
            "prepare_session must bind the recorder socket before returning launch argv"
        );
        assert!(
            !prepared.agent_argv.is_empty(),
            "agent_argv must be non-empty (binary + args)"
        );
        assert!(
            prepared.env.iter().any(|(k, _)| k == "PATH"),
            "expected PATH to be in the prepared env vars"
        );
        // InPlace launches reuse the starting dir as the working dir and
        // do not produce a workspace_path.
        assert_eq!(prepared.working_dir, cwd);
        assert!(prepared.workspace_path.is_none());
    }

    /// M13c N3a: `prepare_session` rejects multi-session params in Pass A.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepare_session_rejects_multi_session() {
        use crate::task_manager::StartingPoint;
        use ah_domain_types::AgentSoftwareBuild;

        let (_ah_home, manager) =
            isolated_local_task_manager("prepare_session_rejects_multi_session").await;

        let cwd = std::env::current_dir().expect("current_dir");
        let starting_point = StartingPoint::RepositoryBranch {
            repository: cwd.to_string_lossy().to_string(),
            branch: "main".to_string(),
        };

        let multi_choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-test".to_string(),
            count: 2,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(starting_point)
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("multi-session prepare".to_string())
            .agents(vec![multi_choice])
            .agent_type(AgentSoftware::Codex)
            .split_mode(ah_domain_types::SplitMode::None)
            .focus(false)
            .record(false)
            .task_id("multi-session".to_string())
            .build()
            .expect("build params");

        let err = manager
            .prepare_session(params)
            .await
            .expect_err("multi-session prepare_session should be rejected");
        assert!(
            err.contains("single-session"),
            "expected single-session rejection, got: {err}"
        );
    }

    /// M13c N3a: `register_external_session` records the session in the
    /// task manager's internal state so it shows up in `get_initial_tasks`
    /// and event subscribers see a Status::Running event.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn register_external_session_records_session_visible_in_initial_tasks() {
        use ah_domain_types::AgentSoftwareBuild;

        let (_ah_home, manager) = isolated_local_task_manager(
            "register_external_session_records_session_visible_in_initial_tasks",
        )
        .await;

        let agent_choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-test".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };

        let session_id = "ext-session-1".to_string();

        // Subscribe BEFORE registering so we can observe the Running event
        // emitted by register_external_session.
        manager
            .ensure_session_channels(&session_id)
            .await
            .expect("ensure session channels for subscription");
        let mut rx = manager.task_events_receiver(&session_id);

        manager
            .register_external_session(
                session_id.clone(),
                12345,
                "tmux".to_string(),
                "@1".to_string(),
                "%2".to_string(),
                agent_choice.clone(),
            )
            .await
            .expect("register_external_session should succeed");

        // Status::Running event should arrive on the broadcast channel.
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("status event timeout")
            .expect("status event recv error");
        match event {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, TaskState::Running);
            }
            other => panic!("expected Status event, got {other:?}"),
        }

        // get_initial_tasks should now surface the registered session as a
        // TaskExecution.
        let (_drafts, executions) = manager.get_initial_tasks().await;
        let found = executions.iter().find(|e| e.id == session_id);
        let exec = found.expect("registered session must be visible in get_initial_tasks");
        assert_eq!(exec.state, TaskState::Running);
        assert_eq!(exec.agents.len(), 1);
        assert_eq!(exec.agents[0].model, agent_choice.model);

        // task_status_watcher must report Running too.
        let watcher = manager
            .task_status_watcher(&session_id)
            .expect("status watcher must exist after register_external_session");
        assert_eq!(*watcher.borrow(), TaskState::Running);
    }

    /// The local projection dates a session event by its unit
    /// (`specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`",
    /// round E): a millisecond `SpendWarning` at its millisecond, and one an
    /// older build recorded in seconds at its second. It read every event as
    /// seconds, which put a millisecond event tens of thousands of years out.
    #[test]
    fn the_local_projection_dates_spend_warnings_in_either_unit() {
        let warning = |timestamp: u64| {
            ah_rest_api_contract::SessionEvent::SpendWarning(
                ah_rest_api_contract::SessionSpendWarningEvent {
                    scope: b"campaign".to_vec(),
                    window: b"per_campaign".to_vec(),
                    unit: b"usd".to_vec(),
                    limit: 10_000_000,
                    spent: 8_000_000,
                    soft_warn_percent: 80,
                    timestamp,
                },
            )
        };
        let ts_of = |event| match super::convert_api_session_event(event) {
            Some(SessionEvent::Log { ts, .. }) => ts.timestamp_millis(),
            other => panic!("expected a log line, got {other:?}"),
        };
        assert_eq!(ts_of(warning(1_800_000_000_999)), 1_800_000_000_999);
        assert_eq!(ts_of(warning(1_800_000_000)), 1_800_000_000_000);
    }
}

#[cfg(test)]
mod wa3b_branch_create_tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};

    /// WA3b G1-3: the multiplexer's `ah branch create` is the shared
    /// builder's, with its real choices as parameters, and it forwards a
    /// filesystem-snapshot starting point as `--from-snapshot` (it did not
    /// before). `disable` and an empty provider mean `auto` (no flag).
    #[test]
    fn the_multiplexer_composes_branch_create_through_the_builder() {
        let params = TaskLaunchParams::builder()
            .starting_point(crate::task_manager::StartingPoint::FilesystemSnapshot {
                snapshot_id: "snap-7".into(),
            })
            .working_copy_mode(crate::WorkingCopyMode::CowOverlay)
            .description("multiplexer branch create".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-test".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .split_mode(ah_domain_types::SplitMode::None)
            .focus(false)
            .record(false)
            .task_id("task-1".to_string())
            .fs_snapshots("disable".to_string())
            .build()
            .expect("build params");
        let create = multiplexer_branch_create(&params, std::path::Path::new("/src"));
        assert_eq!(
            create,
            crate::branch_ops::BranchCreate {
                branch_id: None,
                name: None,
                working_copy: Some("cow-overlay".into()),
                fs_snapshots: None,
                cwd: Some("/src".into()),
                from_snapshot: Some("snap-7".into()),
                task_id: Some("task-1".into()),
                // A snapshot starting point names no base branch.
                base_branch: None,
                ephemeral_owner: true,
            }
        );
    }
}
