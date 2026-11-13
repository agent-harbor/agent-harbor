// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading one Claude Code session's transcripts back from disk and replaying
//! them through the task ledger (`specs/Session-Activity-States.md` § The
//! task ledger), outside a recorder: the NI-M5 real-agent lab and the version
//! probe's sub-agent check (Live-Upgrades.md § Versions no declaration
//! covers) both ask what the ledger makes of the lines a real Claude Code
//! wrote.
//!
//! What a session is, and which records are read, follow the recorder: one
//! ledger per session, fed its main transcript `<session>.jsonl` and its
//! sub-agents' `<session>/subagents/agent-<id>.jsonl` (the sub-agent files
//! `recorder_ingest.rs` follows for a session), and a record written again
//! whole read once (`ClaudeRecordsSeen::is_copy`). The order is not the
//! recorder's: the recorder applies each file's lines as its watcher
//! delivers them, while the replay merges the files by each line's own
//! `timestamp`, the time every rule of the ledger uses, so a replay of the
//! same files always gives the same record.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::claude_ledger::{ClaudeTaskLedger, ended_task_ids, parse_rfc3339_ms};
use crate::record::ActivityRecord;
use crate::tracker::{ActivityTracker, Signal};

/// The main transcripts under `projects` (a Claude Code `projects`
/// directory): every `<session>.jsonl` directly in a project's directory,
/// sorted by path. A directory that does not exist holds none.
pub fn session_transcripts(projects: &Path) -> io::Result<Vec<PathBuf>> {
    let mut sessions = Vec::new();
    for project in read_dir_or_empty(projects)? {
        if !project.is_dir() {
            continue;
        }
        sessions.extend(
            read_dir_or_empty(&project)?
                .into_iter()
                .filter(|path| is_jsonl(path) && path.is_file()),
        );
    }
    sessions.sort();
    Ok(sessions)
}

/// The lines of the session whose main transcript is `main`: its own and its
/// sub-agents' (`<main without .jsonl>/subagents/agent-*.jsonl`), merged by
/// each line's own `timestamp`. A line without one takes the time of the line
/// before it in its file (the start of time when it is the file's first), so
/// it stays where its file put it. A record written again whole (the same
/// text as an earlier line of its file, with a `uuid`) is read once; a line
/// that carries an earlier `uuid` with other content is a line of its own, as
/// the recorder reads both. A line that is not JSON is skipped.
pub fn read_session_lines(main: &Path) -> io::Result<Vec<Value>> {
    let mut files = vec![main.to_path_buf()];
    let mut sub_agents: Vec<PathBuf> =
        read_dir_or_empty(&main.with_extension("").join("subagents"))?
            .into_iter()
            .filter(|path| {
                is_jsonl(path)
                    && path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("agent-"))
            })
            .collect();
    sub_agents.sort();
    files.extend(sub_agents);

    let mut timed = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path)?;
        // The copy check is per file, as the watcher's (one watch per file).
        let mut seen = HashSet::new();
        let mut previous_ms = 0;
        for raw in text.lines() {
            let raw = raw.trim().trim_start_matches('\u{feff}');
            let Ok(line) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            let threaded =
                line.get("uuid").and_then(Value::as_str).is_some_and(|uuid| !uuid.is_empty());
            if threaded && !seen.insert(raw.to_string()) {
                continue;
            }
            let at_ms = own_time_ms(&line).unwrap_or(previous_ms);
            previous_ms = at_ms;
            timed.push((at_ms, line));
        }
    }
    // A stable sort: lines of one time keep their file order, and the main
    // transcript's come first.
    timed.sort_by_key(|(at_ms, _)| *at_ms);
    Ok(timed.into_iter().map(|(_, line)| line).collect())
}

/// The lines of the one session under `projects`: an error when there is
/// none or more than one, since a replay of two sessions' lines through one
/// ledger is no session the recorder ever kept.
pub fn read_only_session_lines(projects: &Path) -> io::Result<Vec<Value>> {
    match session_transcripts(projects)?.as_slice() {
        [main] => read_session_lines(main),
        sessions => Err(io::Error::other(format!(
            "{} holds {} sessions, not one: {sessions:?}",
            projects.display(),
            sessions.len()
        ))),
    }
}

/// A line's own `timestamp`, in epoch milliseconds (0 without one).
pub fn line_time_ms(line: &Value) -> u64 {
    own_time_ms(line).unwrap_or(0)
}

fn own_time_ms(line: &Value) -> Option<u64> {
    line.get("timestamp").and_then(Value::as_str).and_then(parse_rfc3339_ms)
}

/// The activity record after replaying `lines` (in the order given, as
/// [`read_session_lines`] returns them) through a fresh ledger, and then the
/// clock at `until_ms`, which expires the deadlines due by then (T3, T7, T8,
/// T9). Each line is applied at its own time, and a line without one at the
/// time of the line before it, so the clock never runs ahead of the lines.
/// The ledger's classes are known from the start: the replay reads the
/// session's transcripts whole, as T0 asks.
pub fn replay_lines(lines: &[Value], until_ms: u64) -> ActivityRecord {
    let mut ledger = ClaudeTaskLedger::default();
    let mut tracker = ActivityTracker::new(ClaudeTaskLedger::observability());
    let mut previous_ms = 0;
    for line in lines {
        let at_ms = own_time_ms(line).unwrap_or(previous_ms);
        previous_ms = at_ms;
        tracker.apply(Signal::Tick { now_ms: at_ms });
        let sidechain = line.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
        for signal in ledger.signals(line, sidechain, at_ms) {
            tracker.apply(signal);
        }
    }
    tracker.apply(Signal::Tick { now_ms: until_ms });
    tracker.record().clone()
}

/// The ids of the tasks `line` ends by a status notification (T4), each
/// `<task-notification>` block judged on its own, as the ledger judges them:
/// a Monitor event (no `<status>`) beside a command's completion in one line
/// ends only the command.
pub fn line_ended_task_ids(line: &Value) -> Vec<String> {
    ended_task_ids(&line.to_string())
}

/// The ids of the tasks `lines` end by a status notification
/// ([`line_ended_task_ids`]), each once, in the order they first end.
pub fn notified_task_ids(lines: &[Value]) -> Vec<String> {
    let mut tasks = Vec::new();
    for task in lines.iter().flat_map(line_ended_task_ids) {
        if !tasks.contains(&task) {
            tasks.push(task);
        }
    }
    tasks
}

fn is_jsonl(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "jsonl")
}

/// The entries of `dir`, or none when it does not exist.
fn read_dir_or_empty(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    entries.map(|entry| Ok(entry?.path())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Observed;
    use serde_json::json;

    fn write(path: &Path, lines: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(path, text).unwrap();
    }

    fn count(class: &Observed) -> Option<usize> {
        match class {
            Observed::Known(items) => Some(items.len()),
            Observed::Unobservable => None,
        }
    }

    fn call() -> Value {
        json!({
            "type": "assistant", "uuid": "u1", "timestamp": "2026-11-13T10:00:00.000Z",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "Agent", "input": {"run_in_background": true}}
            ]}
        })
    }

    fn launched() -> Value {
        json!({
            "type": "user", "uuid": "u2", "timestamp": "2026-11-13T10:00:01.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "launched"}
            ]},
            "toolUseResult": {"isAsync": true, "status": "async_launched", "agentId": "a1", "description": "d"}
        })
    }

    fn notified(at: &str, content: &str) -> Value {
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": at, "content": content})
    }

    const A1_COMPLETED: &str = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>";

    /// A background sub-agent's launch and its notification, written across
    /// the session's main transcript and its sub-agent's, with the launch's
    /// result written again whole and once more without its `toolUseResult`
    /// (both seen from Claude Code 2.1.312): the whole copy is read once, the
    /// other is a line of its own, and the merged lines replay to one
    /// sub-agent between the launch and the notification and none after.
    #[test]
    fn a_replayed_background_sub_agent_runs_until_its_notification() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("-work");
        let mut copy = launched();
        copy["timestamp"] = "2026-11-13T10:00:01.500Z".into();
        copy.as_object_mut().unwrap().remove("toolUseResult");
        let sub = json!({
            "type": "assistant", "uuid": "s1", "isSidechain": true, "agentId": "a1",
            "timestamp": "2026-11-13T10:00:02.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]}
        });
        write(
            &project.join("s.jsonl"),
            &[
                call(),
                launched(),
                launched(),
                copy,
                notified("2026-11-13T10:00:05.000Z", A1_COMPLETED),
            ],
        );
        write(&project.join("s/subagents/agent-a1.jsonl"), &[sub]);

        let lines = read_only_session_lines(dir.path()).unwrap();
        assert_eq!(lines.len(), 5, "the whole copy is read once: {lines:?}");
        assert!(lines[1].get("toolUseResult").is_some());
        assert!(
            lines[2].get("toolUseResult").is_none(),
            "the other copy is read"
        );
        assert_eq!(
            lines[3]["isSidechain"], true,
            "the sub-agent's line is merged in"
        );
        let running_until = line_time_ms(&lines[3]);
        assert_eq!(
            count(&replay_lines(&lines[..4], running_until).sub_agents),
            Some(1)
        );
        let end = line_time_ms(&lines[4]);
        assert_eq!(count(&replay_lines(&lines, end).sub_agents), Some(0));
        assert_eq!(notified_task_ids(&lines), vec!["a1".to_string()]);
    }

    /// One line can carry several queued notifications: a Monitor event (no
    /// `<status>`) beside a sub-agent's completion ends only the sub-agent,
    /// as the ledger reads them.
    #[test]
    fn each_notification_block_is_judged_on_its_own() {
        let both = notified(
            "2026-11-13T10:00:05.000Z",
            "<task-notification>\n<task-id>m1</task-id>\n<event>tick</event>\n</task-notification>\n<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>",
        );
        assert_eq!(notified_task_ids(&[both]), vec!["a1".to_string()]);
    }

    /// A line without a timestamp keeps its place after the line before it
    /// in its file, and does not move the replay's clock ahead of the lines:
    /// a sub-agent launched after it still runs at the launch's time.
    #[test]
    fn a_line_without_a_timestamp_keeps_its_place_and_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let untimed = json!({"type": "system", "subtype": "informational", "content": "x"});
        write(
            &dir.path().join("-work/s.jsonl"),
            &[untimed, call(), launched()],
        );
        let lines = read_only_session_lines(dir.path()).unwrap();
        assert_eq!(lines[0]["type"], "system", "it stays where its file put it");
        let at_launch = line_time_ms(&lines[2]);
        assert_eq!(count(&replay_lines(&lines, at_launch).sub_agents), Some(1));
    }

    /// The replay is of one session: files beside a session that are not its
    /// sub-agents' are not read, and two sessions are no session.
    #[test]
    fn only_the_sessions_own_files_are_read() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("-work/s.jsonl"), &[call()]);
        write(
            &dir.path().join("-work/s/subagents/workflows/w.jsonl"),
            &[launched()],
        );
        write(
            &dir.path().join("-work/s/subagents/notes.jsonl"),
            &[launched()],
        );
        let lines = read_only_session_lines(dir.path()).unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");

        write(&dir.path().join("-other/t.jsonl"), &[call()]);
        assert!(read_only_session_lines(dir.path()).is_err());
    }

    #[test]
    fn a_missing_directory_holds_no_sessions() {
        let dir = tempfile::tempdir().unwrap();
        assert!(session_transcripts(&dir.path().join("absent")).unwrap().is_empty());
        assert!(read_only_session_lines(&dir.path().join("absent")).is_err());
    }
}
