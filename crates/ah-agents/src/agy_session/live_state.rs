// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extract an AntiGravity (`agy`) conversation's still-active scheduled and
//! background work (`specs/Native-Session-Migration.md` R7, trap T8).
//!
//! R7's liveness rules, applied to the transcript's steps:
//!
//! - **Recurring cron**: a `schedule` tool call with a `CronExpression`. `agy`
//!   answers it with a `GENERIC` step saying `… background task with task id:
//!   <id>`. The cron is live while that announcing step is still `RUNNING`
//!   and no later `manage_task` call with `Action` `kill` names `<id>`.
//! - **One-shot wait**: a `schedule` call with `DurationSeconds` (usually
//!   with a `TimerCondition` naming a background task), same rule.
//! - **Background command**: a `run_command` whose result step (`RUN_COMMAND`,
//!   `… running in the background with task id: <id>`) is still `RUNNING`,
//!   and not killed later.
//!
//! The step status comes from the conversation database's `steps.status`
//! column when the database is readable (it is authoritative; the
//! transcripts mirror it and can lag), and from the transcript line's
//! `status` otherwise, or for a step the database has no row for. Each item
//! records which one it used ([`LiveStatusSource`]).
//!
//! Tool-call arguments are double-encoded in the transcript (each value is a
//! JSON document in a string; see
//! `docs/research/AntiGravity-Session-File-Format.md`). Calls carry no IDs:
//! a `PLANNER_RESPONSE`'s calls are answered, in call order, by the
//! non-system steps that follow it, up to the next planner or user step.
//! A schedule pairs with a `GENERIC` announcement and a `run_command` with a
//! `RUN_COMMAND` step, by order among the calls of the same tool when the
//! counts agree and by position otherwise, and no result is shared by two
//! calls (`ResultPairing`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::metadata::{self, step_status};
use crate::session_live_state::{LiveStateItem, LiveStateKind, LiveStatusSource};
use crate::session_watchers::{
    IncrementalJsonlParser, JsonlFramingLimits, json_parse_cost, open_session_file,
};

/// The result of [`extract_agy_live_state`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyLiveStateExtraction {
    /// Live items, in the order of the calls that created them.
    pub items: Vec<LiveStateItem>,
    /// The database statuses were read (`false`: no database, or it could
    /// not be read; see `warnings`).
    pub used_database: bool,
    /// Problems that did not stop the extraction (an unreadable database).
    pub warnings: Vec<String>,
}

/// Why live state could not be extracted at all.
#[derive(Debug, thiserror::Error)]
pub enum AgyLiveStateError {
    #[error("cannot read AntiGravity transcript {}: {source}", .path.display())]
    ReadTranscript {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// One transcript step, as far as the liveness rules need it.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyStep {
    pub index: u64,
    /// `type`: `PLANNER_RESPONSE`, `GENERIC`, `RUN_COMMAND`, …
    pub step_type: String,
    /// `source`: `MODEL`, `SYSTEM`, `USER_EXPLICIT`.
    pub source: String,
    /// `status` as the transcript mirrors it (`RUNNING`, `DONE`).
    pub status: String,
    pub content: String,
    pub tool_calls: Vec<AgyToolCall>,
}

/// A tool call with its arguments decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyToolCall {
    pub name: String,
    pub args: BTreeMap<String, Value>,
}

impl AgyToolCall {
    /// An argument by name, ignoring ASCII case.
    fn arg(&self, name: &str) -> Option<&Value> {
        self.args
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    /// A non-empty string (or number) argument.
    fn text(&self, name: &str) -> Option<String> {
        match self.arg(name)? {
            Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }
}

/// Extract the live state of the conversation whose transcript is
/// `transcript`, reading step statuses from `database` when given and
/// readable.
pub fn extract_agy_live_state(
    transcript: &Path,
    database: Option<&Path>,
) -> Result<AgyLiveStateExtraction, AgyLiveStateError> {
    // A conversation read from its trajectory store: its steps render as
    // transcript records, filled from the transcript beside the store as the
    // converter fills them (a cleared step's calls and output).
    let text = if super::trajectory::AgyStoreKind::of_path(transcript).is_some() {
        super::overlay::read_store_filled(transcript)
            .map(|(read, _)| {
                read.records
                    .into_iter()
                    .map(|record| record.json)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .map_err(|error| AgyLiveStateError::ReadTranscript {
                path: transcript.to_path_buf(),
                source: std::io::Error::other(error.to_string()),
            })?
    } else {
        read_transcript_lines(transcript).map_err(|source| AgyLiveStateError::ReadTranscript {
            path: transcript.to_path_buf(),
            source,
        })?
    };
    let steps = parse_transcript_steps(&text);
    let mut warnings = Vec::new();
    // Step statuses come from a SQLite store; a sealed `.pb` has none to
    // query (its steps carry their status, already in the records).
    let database = database.filter(|database| {
        super::trajectory::AgyStoreKind::of_path(database)
            != Some(super::trajectory::AgyStoreKind::Protobuf)
    });
    let statuses = match database {
        Some(database) => match metadata::read_step_statuses(database) {
            Ok(statuses) => Some(statuses),
            Err(err) => {
                warnings.push(format!(
                    "live state: {err}; step statuses are taken from the transcript, which can \
                     lag the database"
                ));
                None
            }
        },
        None => None,
    };
    Ok(AgyLiveStateExtraction {
        items: live_items(&steps, statuses.as_ref()),
        used_database: statuses.is_some(),
        warnings,
    })
}

/// The lines of the transcript at `transcript`, read as a session watcher
/// reads a session file (SEC-681): opened without following a symlink or
/// blocking on a FIFO, framed so that a line longer than a record is passed
/// over unread, and the lines kept costing at most one parse budget in all
/// ([`json_parse_cost`]); the lines past it are left out, as the transcript
/// overlay leaves them.
fn read_transcript_lines(transcript: &Path) -> std::io::Result<String> {
    let limits = JsonlFramingLimits::SESSION_WATCHERS;
    let mut file = open_session_file(transcript)?;
    let mut parser = IncrementalJsonlParser::with_limits(0, limits);
    let mut text = String::new();
    let mut held = 0_u64;
    let mut keep = |line: String| {
        let cost = json_parse_cost(line.as_bytes(), limits.max_parse_bytes);
        if held.saturating_add(cost) > limits.max_parse_bytes {
            return;
        }
        held += cost;
        text.push_str(line.trim_end());
        text.push('\n');
    };
    parser.read_records_from_blocking(&mut file, limits.max_session_read_bytes, |_, line| {
        keep(line);
    })?;
    if let Some((_, line)) = parser.take_complete_partial_line() {
        keep(line);
    }
    Ok(text)
}

/// Parse transcript lines into steps. Lines that are not JSON objects are
/// skipped (the conversion reports them); a line without `step_index` takes
/// its position.
pub fn parse_transcript_steps(text: &str) -> Vec<AgyStep> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(Value::is_object)
        .enumerate()
        .map(|(position, value)| {
            let string = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default();
            AgyStep {
                index: value.get("step_index").and_then(Value::as_u64).unwrap_or(position as u64),
                step_type: string("type").to_string(),
                source: string("source").to_string(),
                status: string("status").to_string(),
                content: string("content").to_string(),
                tool_calls: value
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(|calls| calls.iter().filter_map(decode_tool_call).collect())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// A transcript tool call, with each double-encoded argument decoded (a
/// value that is not a JSON document is kept as the string it is).
fn decode_tool_call(call: &Value) -> Option<AgyToolCall> {
    // A call without a name keeps its position (pairing is by order).
    let name = call.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let args = call
        .get("args")
        .and_then(Value::as_object)
        .map(|args| {
            args.iter()
                .map(|(key, value)| {
                    let decoded = match value {
                        Value::String(raw) => {
                            crate::session_watchers::parse_embedded_json::<Value>(raw)
                                .unwrap_or_else(|| Value::String(raw.clone()))
                        }
                        other => other.clone(),
                    };
                    (key.clone(), decoded)
                })
                .collect()
        })
        .unwrap_or_default();
    Some(AgyToolCall { name, args })
}

const PLANNER_RESPONSE: &str = "PLANNER_RESPONSE";
const USER_INPUT: &str = "USER_INPUT";
const GENERIC: &str = "GENERIC";
const RUN_COMMAND: &str = "RUN_COMMAND";
const SCHEDULE_ANNOUNCEMENT: &str = "background task with task id:";
const TASK_ID_MARKER: &str = "task id:";

/// The task ID after `marker` in `content`, if any.
fn task_id_after(content: &str, marker: &str) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let at = lower.find(&marker.to_ascii_lowercase())? + marker.len();
    let id: String = content[at..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.' | '/'))
        .collect();
    let id = id.trim_end_matches(['.', ':']).to_string();
    (!id.is_empty()).then_some(id)
}

/// The task a schedule announcement names.
fn announced_task(step: &AgyStep) -> Option<String> {
    task_id_after(&step.content, SCHEDULE_ANNOUNCEMENT)
}

/// Pairs one planner step's calls with the steps that answer them. `agy`
/// records no call IDs, so pairing is by order:
///
/// - when the window holds exactly one matching result (an announcement for
///   `schedule`, a `RUN_COMMAND` step for `run_command`) per call of that
///   tool, the n-th call of the tool takes the n-th such result, whatever
///   else sits between them;
/// - otherwise (a call failed, or a result is missing) a call takes only the
///   result at its own position in the window, and only if that result
///   matches.
///
/// A result is never shared by two calls, so a failed schedule next to a
/// successful one cannot borrow its announcement.
struct ResultPairing<'a> {
    results: &'a [&'a AgyStep],
    calls: &'a [AgyToolCall],
}

impl<'a> ResultPairing<'a> {
    fn result_for(
        &self,
        ordinal: usize,
        tool_ordinal: usize,
        tool: &str,
        matches: impl Fn(&AgyStep) -> bool,
    ) -> Option<&'a AgyStep> {
        let matching: Vec<&'a AgyStep> =
            self.results.iter().copied().filter(|result| matches(result)).collect();
        let calls = self.calls.iter().filter(|call| call.name == tool).count();
        if matching.len() == calls {
            matching.get(tool_ordinal).copied()
        } else {
            self.results.get(ordinal).copied().filter(|result| matches(result))
        }
    }
}

/// Apply R7's liveness rules to `steps`. `statuses` maps `steps.idx` to the
/// database's `steps.status`; a step it lacks falls back to the transcript.
pub fn live_items(steps: &[AgyStep], statuses: Option<&BTreeMap<u64, i64>>) -> Vec<LiveStateItem> {
    // Task ID -> step index of each `manage_task` kill naming it.
    let mut kills: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for step in steps {
        for call in &step.tool_calls {
            if call.name == "manage_task"
                && call.text("Action").is_some_and(|action| action.eq_ignore_ascii_case("kill"))
            {
                if let Some(task) = call.text("TaskId") {
                    kills.entry(task).or_default().push(step.index);
                }
            }
        }
    }
    let killed_after = |task: &str, step: u64| {
        kills
            .get(task)
            .is_some_and(|kill_steps| kill_steps.iter().any(|kill| *kill > step))
    };
    let running = |step: &AgyStep| match statuses.and_then(|statuses| statuses.get(&step.index)) {
        Some(status) => (*status == step_status::RUNNING, LiveStatusSource::Database),
        None => (
            step.status.eq_ignore_ascii_case("RUNNING"),
            LiveStatusSource::Transcript,
        ),
    };

    let mut items = Vec::new();
    for (position, step) in steps.iter().enumerate() {
        if step.step_type != PLANNER_RESPONSE || step.tool_calls.is_empty() {
            continue;
        }
        // The steps that answer this planner step's calls, in call order.
        let results: Vec<&AgyStep> = steps[position + 1..]
            .iter()
            .take_while(|next| next.step_type != PLANNER_RESPONSE && next.step_type != USER_INPUT)
            .filter(|next| next.source != "SYSTEM" && next.source != "USER_EXPLICIT")
            .collect();
        let announces =
            |result: &AgyStep| result.step_type == GENERIC && announced_task(result).is_some();
        let is_command_result = |result: &AgyStep| result.step_type == RUN_COMMAND;
        let pairing = ResultPairing {
            results: &results,
            calls: &step.tool_calls,
        };
        let mut schedule_ordinal = 0;
        let mut command_ordinal = 0;
        for (ordinal, call) in step.tool_calls.iter().enumerate() {
            let item = match call.name.as_str() {
                "schedule" => {
                    let announced =
                        pairing.result_for(ordinal, schedule_ordinal, "schedule", announces);
                    schedule_ordinal += 1;
                    let Some(announced) = announced else {
                        continue;
                    };
                    schedule_item(step, call, announced_task(announced), running(announced))
                }
                "run_command" => {
                    let result = pairing.result_for(
                        ordinal,
                        command_ordinal,
                        "run_command",
                        is_command_result,
                    );
                    command_ordinal += 1;
                    let Some(result) = result else {
                        continue;
                    };
                    let (is_running, from) = running(result);
                    Some(LiveStateItem {
                        kind: LiveStateKind::BackgroundCommand,
                        schedule: None,
                        prompt: None,
                        source_task_id: task_id_after(&result.content, TASK_ID_MARKER),
                        disposition: None,
                        command: call.text("CommandLine"),
                        timer_condition: None,
                        source_step_index: step.index,
                        status_from: from,
                    })
                    .filter(|_| is_running)
                }
                _ => None,
            };
            let Some(item) = item else {
                continue;
            };
            // A kill counts only when it comes after the call that started
            // the task.
            if item
                .source_task_id
                .as_deref()
                .is_some_and(|task| killed_after(task, item.source_step_index))
            {
                continue;
            }
            items.push(item);
        }
    }
    items
}

/// A live `schedule` item, or `None` when the announcing step is no longer
/// running or the call is neither a cron nor a one-shot.
fn schedule_item(
    step: &AgyStep,
    call: &AgyToolCall,
    task: Option<String>,
    (is_running, from): (bool, LiveStatusSource),
) -> Option<LiveStateItem> {
    if !is_running {
        return None;
    }
    let (kind, schedule) = if let Some(cron) = call.text("CronExpression") {
        (LiveStateKind::RecurringCron, cron)
    } else if let Some(seconds) = call.text("DurationSeconds") {
        (LiveStateKind::OneShotWait, format!("{}s", seconds.trim()))
    } else {
        return None;
    };
    Some(LiveStateItem {
        kind,
        schedule: Some(schedule),
        prompt: call.text("Prompt"),
        source_task_id: task,
        disposition: None,
        command: None,
        timer_condition: call.text("TimerCondition"),
        source_step_index: step.index,
        status_from: from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Encode args the way `agy` does: each value as a JSON document in a
    /// string.
    fn args(pairs: &[(&str, Value)]) -> Value {
        Value::Object(
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), Value::String(value.to_string())))
                .collect(),
        )
    }

    struct Script(Vec<Value>);

    impl Script {
        fn push(&mut self, source: &str, kind: &str, status: &str, extra: Value) -> u64 {
            let index = self.0.len() as u64;
            let mut value =
                json!({"step_index": index, "source": source, "type": kind, "status": status});
            value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            self.0.push(value);
            index
        }
        fn call(&mut self, tool: &str, pairs: &[(&str, Value)]) -> u64 {
            self.push(
                "MODEL",
                PLANNER_RESPONSE,
                "DONE",
                json!({"tool_calls": [{"name": tool, "args": args(pairs)}]}),
            )
        }
        fn announce(&mut self, status: &str, task: &str) -> u64 {
            self.push(
                "MODEL",
                "GENERIC",
                status,
                json!({"content": format!("Scheduled. Started background task with task id: {task}")}),
            )
        }
        fn text(&self) -> String {
            self.0.iter().map(|v| format!("{v}\n")).collect()
        }
    }

    /// The five R7 liveness states.
    fn script() -> Script {
        let mut s = Script(Vec::new());
        s.push(
            "USER_EXPLICIT",
            USER_INPUT,
            "DONE",
            json!({"content": "go"}),
        );
        s.call(
            "schedule",
            &[
                ("CronExpression", json!("*/10 * * * *")),
                ("Prompt", json!("report")),
            ],
        );
        s.announce("RUNNING", "cron-live"); // 2
        s.call(
            "schedule",
            &[
                ("CronExpression", json!("*/15 * * * *")),
                ("Prompt", json!("poll")),
            ],
        );
        s.announce("RUNNING", "cron-killed"); // 4
        s.call(
            "manage_task",
            &[("Action", json!("kill")), ("TaskId", json!("cron-killed"))],
        );
        s.push("MODEL", "GENERIC", "DONE", json!({"content": "Killed"}));
        s.call(
            "schedule",
            &[
                ("DurationSeconds", json!("60")),
                ("Prompt", json!("remind")),
                ("TimerCondition", json!("never")),
            ],
        );
        s.announce("DONE", "oneshot-done"); // 8
        s.call(
            "run_command",
            &[("CommandLine", json!("cargo build")), ("Cwd", json!("/w"))],
        );
        s.push(
            "MODEL",
            "RUN_COMMAND",
            "RUNNING",
            json!({"content": "Created At: x\nCompleted At: unspecified\n\n\tThe command is running in the background with task id: bg-1"}),
        ); // 10
        s.call(
            "schedule",
            &[
                ("DurationSeconds", json!("600")),
                ("Prompt", json!("check build")),
                ("TimerCondition", json!("bg-1")),
            ],
        );
        s.announce("RUNNING", "oneshot-live"); // 12
        s
    }

    fn tasks(items: &[LiveStateItem]) -> Vec<(LiveStateKind, String)> {
        items
            .iter()
            .map(|item| (item.kind, item.source_task_id.clone().unwrap_or_default()))
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn transcript_liveness_rules() {
        let steps = parse_transcript_steps(&script().text());
        let items = live_items(&steps, None);
        assert_eq!(
            tasks(&items),
            vec![
                (LiveStateKind::RecurringCron, "cron-live".into()),
                (LiveStateKind::BackgroundCommand, "bg-1".into()),
                (LiveStateKind::OneShotWait, "oneshot-live".into()),
            ]
        );
        let cron = &items[0];
        assert_eq!(cron.schedule.as_deref(), Some("*/10 * * * *"));
        assert_eq!(cron.prompt.as_deref(), Some("report"));
        assert_eq!(cron.source_step_index, 1);
        assert_eq!(cron.status_from, LiveStatusSource::Transcript);
        assert_eq!(items[1].command.as_deref(), Some("cargo build"));
        assert_eq!(items[2].schedule.as_deref(), Some("600s"));
        assert_eq!(items[2].timer_condition.as_deref(), Some("bg-1"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn database_status_wins_over_the_transcript() {
        let steps = parse_transcript_steps(&script().text());
        // The database says the live cron's announcement is DONE and the
        // finished one-shot's is RUNNING; it has no row for step 10.
        let statuses: BTreeMap<u64, i64> = steps
            .iter()
            .filter(|step| step.index != 10)
            .map(|step| {
                let status = match step.index {
                    2 => step_status::DONE,
                    8 => step_status::RUNNING,
                    _ if step.status == "RUNNING" => step_status::RUNNING,
                    _ => step_status::DONE,
                };
                (step.index, status)
            })
            .collect();
        let items = live_items(&steps, Some(&statuses));
        assert_eq!(
            tasks(&items),
            vec![
                (LiveStateKind::OneShotWait, "oneshot-done".into()),
                (LiveStateKind::BackgroundCommand, "bg-1".into()),
                (LiveStateKind::OneShotWait, "oneshot-live".into()),
            ]
        );
        assert_eq!(items[0].status_from, LiveStatusSource::Database);
        assert_eq!(
            items[1].status_from,
            LiveStatusSource::Transcript,
            "no row for step 10"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_kill_before_the_schedule_does_not_end_it_and_multi_call_steps_pair_by_position() {
        let mut s = Script(Vec::new());
        s.call(
            "manage_task",
            &[("Action", json!("Kill")), ("TaskId", json!("t2"))],
        );
        s.push(
            "MODEL",
            "GENERIC",
            "DONE",
            json!({"content": "no such task"}),
        );
        // One planner step, two schedule calls, two announcements; a system
        // step in between is not a result.
        s.push(
            "MODEL",
            PLANNER_RESPONSE,
            "DONE",
            json!({"tool_calls": [
                {"name": "schedule", "args": args(&[("CronExpression", json!("0 * * * *")), ("Prompt", json!("a"))])},
                {"name": "schedule", "args": args(&[("CronExpression", json!("30 * * * *")), ("Prompt", json!("b"))])},
            ]}),
        );
        s.announce("RUNNING", "t1");
        s.push(
            "SYSTEM",
            "SYSTEM_MESSAGE",
            "DONE",
            json!({"content": "scaffolding"}),
        );
        s.announce("RUNNING", "t2");
        let items = live_items(&parse_transcript_steps(&s.text()), None);
        let got: Vec<_> = items
            .iter()
            .map(|item| {
                (
                    item.source_task_id.clone().unwrap(),
                    item.prompt.clone().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![("t1".into(), "a".into()), ("t2".into(), "b".into())]
        );
    }

    /// Parse `s` and return `(task id, prompt or command)` of each live item.
    fn live_pairs(s: &Script) -> Vec<(String, String)> {
        live_items(&parse_transcript_steps(&s.text()), None)
            .into_iter()
            .map(|item| {
                (
                    item.source_task_id.unwrap_or_default(),
                    item.prompt.or(item.command).unwrap_or_default(),
                )
            })
            .collect()
    }

    fn planner(calls: Value) -> Value {
        json!({ "tool_calls": calls })
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_failed_parallel_schedule_does_not_borrow_the_next_announcement() {
        let mut s = Script(Vec::new());
        s.push(
            "MODEL",
            PLANNER_RESPONSE,
            "DONE",
            planner(json!([
                {"name": "schedule", "args": args(&[("CronExpression", json!("bad cron")), ("Prompt", json!("a"))])},
                {"name": "schedule", "args": args(&[("CronExpression", json!("0 * * * *")), ("Prompt", json!("b"))])},
            ])),
        );
        s.push(
            "MODEL",
            "GENERIC",
            "RUNNING",
            json!({"content": "error: invalid cron expression"}),
        );
        s.announce("RUNNING", "t2");
        assert_eq!(live_pairs(&s), vec![("t2".into(), "b".into())]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_extra_step_between_results_does_not_shift_the_pairing() {
        let mut s = Script(Vec::new());
        s.push(
            "MODEL",
            PLANNER_RESPONSE,
            "DONE",
            planner(json!([
                {"name": "schedule", "args": args(&[("CronExpression", json!("0 * * * *")), ("Prompt", json!("a"))])},
                {"name": "run_command", "args": args(&[("CommandLine", json!("make watch"))])},
                {"name": "schedule", "args": args(&[("CronExpression", json!("30 * * * *")), ("Prompt", json!("b"))])},
            ])),
        );
        s.push("MODEL", "GENERIC", "DONE", json!({"content": "a note"}));
        s.announce("RUNNING", "t1");
        s.push(
            "MODEL",
            "RUN_COMMAND",
            "RUNNING",
            json!({"content": "The command is running in the background with task id: bg"}),
        );
        s.announce("RUNNING", "t2");
        assert_eq!(
            live_pairs(&s),
            vec![
                ("t1".into(), "a".into()),
                ("bg".into(), "make watch".into()),
                ("t2".into(), "b".into()),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn kills_count_only_for_their_own_task_and_only_after_the_call() {
        let mut s = Script(Vec::new());
        s.call(
            "schedule",
            &[
                ("CronExpression", json!("0 * * * *")),
                ("Prompt", json!("kept")),
            ],
        );
        s.announce("RUNNING", "keep");
        s.call(
            "schedule",
            &[
                ("CronExpression", json!("5 * * * *")),
                ("Prompt", json!("ended")),
            ],
        );
        s.announce("RUNNING", "end");
        // A kill of another (unknown) ID ends nothing; a kill of `end`
        // with differently-cased keys and action ends it.
        s.call(
            "manage_task",
            &[("Action", json!("kill")), ("TaskId", json!("someone-else"))],
        );
        s.push(
            "MODEL",
            "GENERIC",
            "DONE",
            json!({"content": "no such task"}),
        );
        s.call(
            "manage_task",
            &[("action", json!("KILL")), ("taskId", json!("end"))],
        );
        s.push("MODEL", "GENERIC", "DONE", json!({"content": "Killed"}));
        // A `manage_task` that is not a kill ends nothing.
        s.call(
            "manage_task",
            &[("Action", json!("status")), ("TaskId", json!("keep"))],
        );
        s.push("MODEL", "GENERIC", "DONE", json!({"content": "running"}));
        assert_eq!(live_pairs(&s), vec![("keep".into(), "kept".into())]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn malformed_calls_and_results_are_handled() {
        let mut s = Script(Vec::new());
        // A nameless call keeps its position; a cron that is not
        // double-encoded is read as the string it is; a schedule whose args
        // are not an object is neither cron nor one-shot; a run_command
        // answered by an error (not a RUN_COMMAND step) is not live, and a
        // finished one is not live either.
        s.push(
            "MODEL",
            PLANNER_RESPONSE,
            "DONE",
            planner(json!([
                {"args": {}},
                {"name": "schedule", "args": {"CronExpression": "*/5 * * * *", "Prompt": "plain"}},
                {"name": "schedule", "args": "garbage"},
                {"name": "run_command", "args": args(&[("CommandLine", json!("broken"))])},
                {"name": "run_command", "args": args(&[("CommandLine", json!("done"))])},
            ])),
        );
        s.push(
            "MODEL",
            "GENERIC",
            "DONE",
            json!({"content": "unknown tool"}),
        );
        s.announce("RUNNING", "plain-task");
        s.announce("RUNNING", "garbage-task");
        s.push(
            "MODEL",
            "GENERIC",
            "RUNNING",
            json!({"content": "error: command not allowed"}),
        );
        s.push(
            "MODEL",
            "RUN_COMMAND",
            "DONE",
            json!({"content": "Completed At: x\n\nok"}),
        );
        assert_eq!(live_pairs(&s), vec![("plain-task".into(), "plain".into())]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unannounced_or_unparseable_steps_are_not_live() {
        let mut s = Script(Vec::new());
        s.call("schedule", &[("CronExpression", json!("* * * * *"))]);
        s.push(
            "MODEL",
            "GENERIC",
            "RUNNING",
            json!({"content": "error: invalid cron"}),
        );
        let mut text = s.text();
        text.push_str("not json\n");
        assert!(live_items(&parse_transcript_steps(&text), None).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_ids_are_cut_at_the_end_of_the_token() {
        assert_eq!(
            task_id_after(
                "Started background task with task id: abc-1.",
                SCHEDULE_ANNOUNCEMENT
            ),
            Some("abc-1".into())
        );
        assert_eq!(
            task_id_after("with task id:   x_y\nmore", TASK_ID_MARKER),
            Some("x_y".into())
        );
        assert_eq!(task_id_after("no id here", TASK_ID_MARKER), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn extraction_reads_the_database_and_falls_back_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript_full.jsonl");
        std::fs::write(&transcript, script().text()).unwrap();

        let db = dir.path().join("conv.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0, PRIMARY KEY (idx));")
            .unwrap();
        for step in parse_transcript_steps(&script().text()) {
            // The database says every step is done.
            conn.execute(
                "INSERT INTO steps (idx, status) VALUES (?1, ?2)",
                rusqlite::params![step.index as i64, step_status::DONE],
            )
            .unwrap();
        }
        drop(conn);
        let with_db = extract_agy_live_state(&transcript, Some(&db)).unwrap();
        assert!(with_db.used_database && with_db.warnings.is_empty());
        assert!(with_db.items.is_empty(), "{:?}", with_db.items);

        let without = extract_agy_live_state(&transcript, None).unwrap();
        assert!(!without.used_database);
        assert_eq!(without.items.len(), 3);

        let garbage = dir.path().join("garbage.db");
        std::fs::write(&garbage, b"not a database").unwrap();
        let fallback = extract_agy_live_state(&transcript, Some(&garbage)).unwrap();
        assert!(!fallback.used_database);
        assert_eq!(fallback.items.len(), 3);
        assert!(
            fallback.warnings[0].contains("from the transcript"),
            "{:?}",
            fallback.warnings
        );

        assert!(extract_agy_live_state(&dir.path().join("missing.jsonl"), None).is_err());
    }

    /// The transcript is read as a session watcher reads a session file
    /// (SEC-681): a line longer than a record (here a kill padded to
    /// 40 MiB) is passed over unread, so it changes nothing, and a
    /// transcript reached through a symlink is not read.
    #[test]
    #[serial_test::parallel(env)]
    fn the_transcript_is_framed_and_not_read_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let control_path = dir.path().join("control.jsonl");
        std::fs::write(&control_path, script().text()).unwrap();
        let control = extract_agy_live_state(&control_path, None).unwrap();

        let mut hostile = script();
        hostile.call(
            "manage_task",
            &[
                ("Action", json!("kill")),
                ("TaskId", json!("cron-live")),
                ("Pad", json!("x".repeat(40 << 20))),
            ],
        );
        let hostile_path = dir.path().join("hostile.jsonl");
        std::fs::write(&hostile_path, hostile.text()).unwrap();
        let read = extract_agy_live_state(&hostile_path, None).unwrap();
        assert!(
            format!("{:?}", read.items) == format!("{:?}", control.items),
            "the over-long line was read: {} items, {} without it",
            read.items.len(),
            control.items.len()
        );

        #[cfg(unix)]
        {
            let linked = dir.path().join("linked.jsonl");
            std::os::unix::fs::symlink(&control_path, &linked).unwrap();
            assert!(
                extract_agy_live_state(&linked, None).is_err(),
                "the transcript was read through a symlink"
            );
        }
    }
}
