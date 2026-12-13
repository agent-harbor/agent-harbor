// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Replays recorded Claude Code sessions through the shipped detector and
//! measures it (specs/Session-Activity-States.md § Evidence).
//!
//! ```text
//! cargo run -p ah-agent-activity --example replay_transcripts -- [PROJECTS_DIR] [--bound]
//! ```
//!
//! `PROJECTS_DIR` defaults to `~/.claude/projects`. For each session it merges
//! the main transcript and every sub-agent transcript by timestamp, feeds the
//! lines to [`ClaudeTaskLedger`] and the [`ActivityTracker`], and applies a
//! `Stop` at each `stop_hook_summary` line (where Claude Code records that its
//! `Stop` hooks ran). The ground truth of a `Stop` is what started the next
//! main turn: an operator prompt (`origin.kind: human`, or a plain prompt
//! with no origin) or the session's end means it waited on the operator;
//! anything else means it resumed by itself.
//!
//! It prints counts only, never transcript content.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use ah_agent_activity::{
    ActivityTracker, ClaudeTaskLedger, ParkKind, SessionState, Signal, Ui, parse_rfc3339_ms,
    session_state,
};
use serde_json::Value;

/// How long after a `Stop` its state is read: the quiet period the runner
/// waits before it emits a park (Session-Activity-States.md § Where the
/// state is computed), so a turn that continues at once is not a wait.
const SETTLE_MS: u64 = 5_000;

/// One `Stop` and what the detector and the ground truth said about it.
struct StopOutcome {
    /// Whether the state below has been read (at the end of the quiet period).
    settled: bool,
    /// Whether today's classifier still reported the wait at that point: no
    /// user line and no tool call released it (the shipped `WaitFold`).
    today_waits: bool,
    state: SessionState,
    /// The classes that held items at the `Stop`.
    classes: Vec<&'static str>,
    /// When the `Stop` happened.
    at_ms: u64,
    /// The ids the record held at the `Stop`.
    ids: Vec<String>,
    /// Whether some id held at the `Stop` sent a status notification after
    /// it: that work was still running.
    notified_after: bool,
    /// Whether the operator started the next turn, or the session ended.
    operator: bool,
    /// What started the next turn (`human`, an origin kind, `stop` for a
    /// Stop with no turn start before it, `end` for the session's end).
    next: String,
    /// The first main-transcript record after the `Stop` (diagnostics for a
    /// `Stop` followed by another).
    first_after: Option<&'static str>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut root = None;
    // `--bound` measures the 2 h presumed end NI-OD3 proposed and the
    // operator rejected (2026-12-11); the detector runs without it.
    let mut bound = false;
    for arg in args.by_ref() {
        match arg.as_str() {
            "--bound" => bound = true,
            path => root = Some(PathBuf::from(path)),
        }
    }
    let root = match root {
        Some(root) => root,
        None => PathBuf::from(std::env::var("HOME")?).join(".claude/projects"),
    };
    let mut stops = Vec::new();
    let mut sessions = 0;
    for project in std::fs::read_dir(&root)? {
        let project = project?.path();
        if !project.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&project)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                let outcomes = replay(&path, bound)?;
                if !outcomes.is_empty() {
                    sessions += 1;
                }
                stops.extend(outcomes);
            }
        }
    }
    report(&mut std::io::stdout().lock(), sessions, &stops, bound)?;
    Ok(())
}

/// Every line of a session, main and sub-agent transcripts, in time order.
fn session_lines(main: &Path) -> std::io::Result<Vec<(u64, bool, usize, Value)>> {
    let mut lines = Vec::new();
    let mut read = |path: &Path, sidechain: bool| -> std::io::Result<()> {
        for (index, line) in BufReader::new(File::open(path)?).lines().enumerate() {
            let Ok(value) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            let Some(at) =
                value.get("timestamp").and_then(Value::as_str).and_then(parse_rfc3339_ms)
            else {
                continue;
            };
            lines.push((at, sidechain, index, value));
        }
        Ok(())
    };
    read(main, false)?;
    let subagents = main.with_extension("").join("subagents");
    if let Ok(entries) = std::fs::read_dir(&subagents) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                read(&path, true)?;
            }
        }
    }
    // Main lines first at equal times, then file order.
    lines.sort_by_key(|(at, sidechain, index, _)| (*at, *sidechain, *index));
    Ok(lines)
}

/// The presumed end NI-OD3 proposed for unobserved background work (2 h).
const REJECTED_BACKGROUND_BOUND_MS: u64 = 2 * 60 * 60 * 1_000;

fn replay(main: &Path, bound: bool) -> std::io::Result<Vec<StopOutcome>> {
    let mut tracker = ActivityTracker::new(ClaudeTaskLedger::observability());
    if bound {
        tracker = tracker.with_background_bound(Some(REJECTED_BACKGROUND_BOUND_MS));
    }
    let mut ledger = ClaudeTaskLedger::default();
    let mut outcomes: Vec<StopOutcome> = Vec::new();
    let mut open_stop: Option<StopOutcome> = None;
    // The `Stop` hook fires when the turn's last answer is written, but
    // Claude Code writes `stop_hook_summary` only after its hooks ran, and
    // after the feedback line a blocking hook adds. The park is placed at
    // the last answer, and evidence written between it and the summary is
    // applied after the park, as a runner receiving the hook would see it.
    let mut last_answer_at: Option<u64> = None;
    let mut evidence_since_answer: Option<u64> = None;
    for (at, sidechain, _, line) in session_lines(main)? {
        let is_stop =
            !sidechain && line.get("subtype").and_then(Value::as_str) == Some("stop_hook_summary");
        let starter = if sidechain { None } else { turn_starter(&line) };
        // Read the open Stop's state at the end of its quiet period, or
        // earlier when a turn start or another Stop comes first.
        if let Some(stop) = open_stop.as_mut().filter(|stop| !stop.settled) {
            if at > stop.at_ms + SETTLE_MS || starter.is_some() || is_stop {
                tracker.apply(Signal::Tick {
                    now_ms: at.min(stop.at_ms + SETTLE_MS),
                });
                settle(&tracker, stop);
            }
        }
        tracker.apply(Signal::Tick { now_ms: at });
        if let Some(starter) = &starter {
            if let Some(mut stop) = open_stop.take() {
                stop.operator = starter == "human";
                stop.next = starter.clone();
                outcomes.push(stop);
            }
        }
        if is_stop {
            // A Stop followed by another with no turn start between them
            // continued by itself (a Stop hook's feedback, a wakeup).
            if let Some(mut stop) = open_stop.take() {
                stop.operator = false;
                stop.next = "stop".to_owned();
                outcomes.push(stop);
            }
            let park_at = last_answer_at.map_or(at, |answer| (answer + 1).min(at));
            tracker.apply(Signal::ParkedAt {
                kind: ParkKind::TurnEnded,
                at_ms: park_at,
            });
            tracker.apply(Signal::Screen(Ui::IdlePrompt));
            if let Some(evidence) = evidence_since_answer.take() {
                tracker.apply(Signal::TurnEvidence { at_ms: evidence });
            }
            last_answer_at = None;
            open_stop = Some(StopOutcome {
                first_after: None,
                settled: false,
                today_waits: true,
                state: SessionState::WaitingOnOperator,
                classes: Vec::new(),
                at_ms: park_at,
                ids: Vec::new(),
                notified_after: false,
                operator: true,
                next: "end".to_owned(),
            });
            continue;
        }
        // Today's fold releases a wait on any main user line or tool call
        // (the projector's `UserInput` / `ToolUse`).
        if let Some(stop) = open_stop.as_mut().filter(|stop| !stop.settled) {
            if !sidechain && releases_todays_wait(&line) {
                stop.today_waits = false;
            }
        }
        if !sidechain {
            if let Some(stop) = open_stop.as_mut().filter(|stop| stop.first_after.is_none()) {
                stop.first_after = record_kind(&line);
            }
        }
        let is_answer = !sidechain && line.get("type").and_then(Value::as_str) == Some("assistant");
        for signal in ledger.signals(&line, sidechain, at) {
            if !sidechain && !is_answer && matches!(signal, Signal::TurnEvidence { .. }) {
                evidence_since_answer.get_or_insert(at);
            }
            tracker.apply(signal);
        }
        if is_answer {
            last_answer_at = Some(at);
            evidence_since_answer = None;
        }
    }
    if let Some(mut stop) = open_stop {
        if !stop.settled {
            settle(&tracker, &mut stop);
        }
        outcomes.push(stop);
    }
    // Whether an id outstanding at a Stop notified after it, from every
    // status notification of the session and its time.
    let notified = status_notifications(main)?;
    for stop in &mut outcomes {
        stop.notified_after = stop.ids.iter().any(|id| {
            notified.get(id).is_some_and(|times| times.iter().any(|at| *at > stop.at_ms))
        });
    }
    Ok(outcomes)
}

/// Reads the state, the busy classes and their ids into `stop`.
fn settle(tracker: &ActivityTracker, stop: &mut StopOutcome) {
    let record = tracker.record();
    let classes = [
        ("sub_agents", &record.sub_agents),
        ("tool_executions", &record.tool_executions),
        ("background", &record.background),
        ("watchers", &record.watchers),
        ("schedules", &record.schedules),
        ("queued_input", &record.queued_input),
    ];
    stop.settled = true;
    stop.state = session_state(tracker);
    stop.classes = classes
        .iter()
        .filter(|(_, class)| !class.items().is_empty())
        .map(|(name, _)| *name)
        .collect();
    stop.ids = classes
        .iter()
        .flat_map(|(_, class)| class.items().iter().filter_map(|item| item.id.clone()))
        .collect();
}

/// A short name for a main-transcript record, for the diagnostics.
fn record_kind(line: &Value) -> Option<&'static str> {
    let flag = |key: &str| line.get(key).and_then(Value::as_bool).unwrap_or(false);
    match line.get("type").and_then(Value::as_str)? {
        "assistant" => Some("assistant"),
        "queue-operation" => Some("queue"),
        "system" if line.get("subtype").and_then(Value::as_str) == Some("scheduled_task_fire") => {
            Some("wakeup-fire")
        }
        "user" if turn_starter(line).is_some() => Some("prompt"),
        "user" if line.to_string().contains("Stop hook feedback") => Some("stop-hook-feedback"),
        "user" if flag("isMeta") => Some("meta"),
        "user" => Some("user-other"),
        _ => None,
    }
}

/// Whether the shipped projector turns `line` into an event that releases
/// a wait: any user text line or queued command (`UserInput`) or a tool
/// call (`ToolUse`).
fn releases_todays_wait(line: &Value) -> bool {
    let blocks = line.get("message").and_then(|message| message.get("content"));
    match line.get("type").and_then(Value::as_str) {
        Some("attachment") => {
            line.get("attachment")
                .and_then(|attachment| attachment.get("type"))
                .and_then(Value::as_str)
                == Some("queued_command")
        }
        Some("user") => match blocks {
            Some(Value::String(_)) => true,
            Some(Value::Array(blocks)) => blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("text")),
            _ => false,
        },
        Some("assistant") => blocks.and_then(Value::as_array).is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        }),
        _ => false,
    }
}

/// Who started a main turn, if `line` starts one: `human` for the operator
/// (an origin of kind `human`, or a plain prompt with no origin), else the
/// origin's kind or `self` for the agent's own continuations.
fn turn_starter(line: &Value) -> Option<String> {
    if line.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let content = line.get("message").and_then(|m| m.get("content"));
    let is_result = content.and_then(Value::as_array).is_some_and(|blocks| {
        blocks
            .iter()
            .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
    });
    if is_result {
        return None;
    }
    if let Some(kind) =
        line.get("origin").and_then(|origin| origin.get("kind")).and_then(Value::as_str)
    {
        return Some(kind.to_owned());
    }
    let flag = |key: &str| line.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("isCompactSummary") || flag("isVisibleInTranscriptOnly") {
        return None;
    }
    let meta = flag("isMeta");
    let text = match content {
        Some(Value::String(text)) => text.as_str(),
        _ => "",
    };
    if meta || text.trim_start().starts_with('<') || text.starts_with("[Request interrupted") {
        return None;
    }
    Some("human".to_owned())
}

/// The times of every status notification of the session, by task id.
fn status_notifications(main: &Path) -> std::io::Result<HashMap<String, Vec<u64>>> {
    let mut times: HashMap<String, Vec<u64>> = HashMap::new();
    for (at, _, _, line) in session_lines(main)? {
        let text = line.to_string();
        for block in text.split("<task-notification>").skip(1) {
            if !block.contains("<status>") {
                continue;
            }
            if let Some(start) = block.find("<task-id>") {
                let rest = &block[start + "<task-id>".len()..];
                if let Some(end) = rest.find("</task-id>") {
                    times.entry(rest[..end].trim().to_owned()).or_default().push(at);
                }
            }
        }
    }
    Ok(times)
}

/// A rule that says whether a `Stop` needs input.
type Classifier = dyn Fn(&StopOutcome) -> bool;

fn report(
    out: &mut impl Write,
    sessions: usize,
    stops: &[StopOutcome],
    bound: bool,
) -> std::io::Result<()> {
    let operator = stops.iter().filter(|stop| stop.operator).count();
    writeln!(
        out,
        "sessions {sessions}, Stops {}, operator-resumed or last {operator}, background bound {}",
        stops.len(),
        if bound { "2h" } else { "none" }
    )?;
    let classifiers: [(&str, &Classifier); 4] = [
        ("today (every Stop)", &|_| true),
        ("quiet period alone, no ledger", &|stop| stop.today_waits),
        ("detector (waiting_on_operator)", &|stop| {
            stop.state == SessionState::WaitingOnOperator
        }),
        ("detector, watchers do not block", &|stop| {
            stop.state == SessionState::WaitingOnOperator
                || (stop.state == SessionState::WaitingOnBackground
                    && stop.classes.iter().all(|class| *class == "watchers"))
        }),
    ];
    for (label, flags) in classifiers {
        let flagged: Vec<_> = stops.iter().filter(|stop| flags(stop)).collect();
        let right = flagged.iter().filter(|stop| stop.operator).count();
        writeln!(
            out,
            "{label}: flagged {}, precision {:.3}, recall {:.3}",
            flagged.len(),
            right as f64 / flagged.len().max(1) as f64,
            right as f64 / operator.max(1) as f64
        )?;
    }
    // The operator-resumed Stops the detector called waiting_on_background:
    // were the items still running (they notified later), or stale?
    let missed: Vec<_> = stops
        .iter()
        .filter(|stop| stop.operator && stop.state == SessionState::WaitingOnBackground)
        .collect();
    let still_running = missed.iter().filter(|stop| stop.notified_after).count();
    let queued_only = missed
        .iter()
        .filter(|stop| !stop.notified_after && stop.classes == ["queued_input"])
        .count();
    writeln!(
        out,
        "missed {}: an item notified after the Stop {still_running}, only queued input {queued_only}, other {}",
        missed.len(),
        missed.len() - still_running - queued_only
    )?;
    // The detector's false alarms, by what resumed the session.
    let mut by_next: BTreeMap<&str, usize> = BTreeMap::new();
    for stop in stops
        .iter()
        .filter(|stop| !stop.operator && stop.state == SessionState::WaitingOnOperator)
    {
        *by_next.entry(stop.next.as_str()).or_default() += 1;
    }
    for (next, count) in by_next {
        writeln!(out, "  false alarm resumed by {next}: {count}")?;
    }
    let mut first_after: BTreeMap<&str, usize> = BTreeMap::new();
    for stop in stops.iter().filter(|stop| {
        !stop.operator && stop.state == SessionState::WaitingOnOperator && stop.next == "stop"
    }) {
        *first_after.entry(stop.first_after.unwrap_or("nothing")).or_default() += 1;
    }
    for (kind, count) in first_after {
        writeln!(
            out,
            "    Stop->Stop false alarm, first record after: {kind}: {count}"
        )?;
    }
    let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
    for stop in &missed {
        *by_class.entry(stop.classes.join("+")).or_default() += 1;
    }
    for (classes, count) in by_class {
        writeln!(out, "  missed with {classes}: {count}")?;
    }
    Ok(())
}
