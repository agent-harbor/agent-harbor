// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fill what a trajectory store lost from the transcript beside it.
//!
//! A conversation is read from its trajectory store
//! (`conversations/<id>.db` or `.pb`) whenever it has no
//! `transcript_full.jsonl` ([`super::source::AgyCopyCompleteness`]). The
//! store is complete except in two ways, and the transcript `agy` mirrors
//! it to (`brain/<id>/.system_generated/logs/transcript.jsonl`, the lossy
//! one) keeps what the store does not:
//!
//! - **Cleared steps.** `agy` clears the payload of older steps to bound
//!   the context (`status` `CLEARED`): a planner step's text and thinking,
//!   a tool step's output, even a user prompt. The transcript line was
//!   written before that, so it still holds the content, cut to its first
//!   and last 2 KiB ([`is_cut_text`]) when the transcript is the lossy one.
//! - **Steps the store does not hold yet**, when a store lags its mirror.
//!
//! So neither copy is a superset of the other, and the reader merges them,
//! step by step (`steps.idx` equals the transcript's `step_index`): the
//! store's record is kept, and a text field it lacks (`content`, `thinking`,
//! `error`) is taken from the transcript record of the same step and type.
//! A cleared planner step's `tool_calls` are taken too, except those a
//! later store step already names in its own `tool_call` (with the call's
//! real ID), so no call is announced twice. Which transcript call a store
//! step names is decided by [`match_recorded_calls`]: by the step that
//! executed it (result steps answer a planner step's calls in call order,
//! one each, in the transcript and the store alike, which share their
//! `step_index`), else by its arguments, else by its order among the calls
//! of its tool. However the calls pair up, a tool with `t` transcript calls
//! and `r` recorded ones regains exactly `max(t - r, 0)`, so every call is
//! announced once, never twice and never lost; a step answering a call that
//! another store planner step announces records none of the cleared step's.
//! A regained call gets the positional ID
//! `agy:<planner step>:<ordinal>`, and the store step that executed it, when
//! that step names no call, gets the call as its `tool_call`, so the result
//! is paired with its own call and not with whichever call is pending.
//!
//! A filled record says so in `transcript_fill` (`{"file": …, "fields":
//! […]}`), and lists in `truncated_fields` the filled fields the transcript
//! elided: those its line lists in `truncated_fields`, and those that carry
//! `agy`'s cut marker ([`is_cut_text`], [`is_cut_argument`]), which older
//! releases wrote without listing the field. In a complete read, a
//! transcript step the store does not hold is added with `record_origin`
//! `transcript`, its cut fields listed the same way. A step whose type
//! differs between the two copies is never filled: the indices do not
//! describe the same step.
//!
//! The transcript read is the best copy of the conversation's transcript in
//! any AntiGravity data root beside the store's
//! ([`transcript_beside_store`]).
//!
//! **Complete reads only see the whole planner turn.** The calls a planner
//! step regains are decided from the store records passed to one
//! [`TranscriptOverlay::apply`]. A complete read (every reader in the tree:
//! `ah session-file convert|inspect|audit` and `ah session migrate` read a
//! store through `read_complete_session_file`, and [`read_store_filled`])
//! passes the whole store, so every step answering a planner step is seen.
//! A live store watcher passes each poll's new steps; if a cleared planner
//! step is the last step of one poll and its result steps arrive in the
//! next, they are not seen, its calls are regained, and a later step that
//! records one announces it again. Nothing in the tree watches a store
//! live: the live recorder (`session_watchers/recorder_ingest.rs`) and the
//! in-VM session uploader (`ah-cli` `server/in_vm_local_services.rs`)
//! discover only transcripts (`is_agy_transcript_path`). And `agy` clears
//! older steps to bound the context, not the turn it is running, so a
//! planner step it cleared already has its result steps written. A live
//! store consumer added later has to hold back a cleared planner step that
//! ends a poll until a later planner or user step closes its turn.
//!
//! See `docs/research/AntiGravity-Session-File-Format.md`, "Reading a
//! conversation: which source".

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::TOOL_RESULT_TYPES;
use super::source::{TRANSCRIPT_FULL_FILE_NAME, transcript_beside_store};
use super::trajectory::{AgyStoreError, AgyStoreRead, AgyStoreRecord, read_store};
use crate::session_watchers::{
    IncrementalJsonlParser, JsonlFramingLimits, json_parse_cost, open_session_file,
};

/// Read the whole trajectory store at `path` ([`read_store`]) with what it
/// lost filled from the transcript beside it, and the transcript steps it
/// lacks added: the records a complete read converts, for readers that scan
/// a store without converting it (`ah session-file audit`).
pub fn read_store_filled(path: &Path) -> Result<(AgyStoreRead, OverlayStats), AgyStoreError> {
    let mut read = read_store(path)?;
    let Some(overlay) = TranscriptOverlay::beside_store(path) else {
        return Ok((read, OverlayStats::default()));
    };
    let (records, stats) = overlay.apply(std::mem::take(&mut read.records), 0, true);
    read.records = records;
    Ok((read, stats))
}

/// A store record during [`TranscriptOverlay::apply`]: its step index, and
/// its fields, or its raw JSON when it is not an object (kept as it is).
type ParsedRecord = (u64, Result<Map<String, Value>, String>);

/// The text fields a cleared store step loses and its transcript line keeps.
const TEXT_FIELDS: [&str; 3] = ["content", "thinking", "error"];

/// The field a record filled from the transcript carries.
pub const TRANSCRIPT_FILL_FIELD: &str = "transcript_fill";

/// The `record_origin` of a step only the transcript holds.
pub const TRANSCRIPT_RECORD_ORIGIN: &str = "transcript";

/// The transcript of a conversation, folded to one record per step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptOverlay {
    /// The transcript's file name, named in `transcript_fill`.
    file_name: String,
    /// Is the transcript one `agy` may have cut (anything but
    /// `transcript_full.jsonl`, which `agy` writes without elision)? Only
    /// then is a field carrying the cut's shape ([`is_cut_text`],
    /// [`is_cut_argument`]) listed as truncated: in the complete transcript
    /// the same characters would be the step's own text, so detection there
    /// could only produce false positives.
    lossy: bool,
    steps: BTreeMap<u64, Map<String, Value>>,
}

/// What [`TranscriptOverlay::apply`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayStats {
    /// Store records with at least one field taken from the transcript.
    pub filled_steps: u64,
    /// Transcript steps added because the store does not hold them.
    pub added_steps: u64,
    /// Steps whose type differs between the store and the transcript.
    pub mismatched_steps: u64,
}

impl TranscriptOverlay {
    /// The overlay of the transcript beside `store`
    /// ([`transcript_beside_store`]), or `None` when there is none or it
    /// cannot be read (the store is then read alone).
    pub fn beside_store(store: &Path) -> Option<Self> {
        let transcript = transcript_beside_store(store)?;
        // Opened without following a symlink or blocking on a FIFO (SEC-681).
        let file = open_session_file(&transcript)
            .map_err(|error| {
                tracing::warn!(
                    "AntiGravity: cannot read {} to fill the store {}: {error}",
                    transcript.display(),
                    store.display()
                );
            })
            .ok()?;
        let file_name = transcript.file_name()?.to_string_lossy().into_owned();
        Some(Self::from_reader(&file_name, file))
    }

    /// Fold a transcript read from `reader`. A step written more than once
    /// (`RUNNING`, then `DONE`) keeps every field a later line sets, and a
    /// field a later line leaves blank keeps its earlier value: a later line
    /// of a step that was cleared does not erase what an earlier one held.
    /// Lines that are not objects with a `step_index` are skipped; the store
    /// is what is read, and the transcript only fills it.
    ///
    /// The transcript is read as a session watcher reads one (SEC-681): lines
    /// are framed with the per-line maximum and parse budget of
    /// [`JsonlFramingLimits::SESSION_WATCHERS`] (a longer or costlier line is
    /// skipped), at most its per-session read budget is read, and the lines
    /// folded are held to its parse budget in all
    /// ([`json_parse_cost`]): the overlay is kept for the watcher's life, so
    /// what it holds is bounded, and a transcript past that fills only the
    /// steps before it.
    pub fn from_reader(file_name: &str, mut reader: impl Read) -> Self {
        let limits = JsonlFramingLimits::SESSION_WATCHERS;
        let mut steps: BTreeMap<u64, Map<String, Value>> = BTreeMap::new();
        let mut held = 0_u64;
        let mut full = false;
        let mut fold = |line: String| {
            if full {
                return;
            }
            let cost = json_parse_cost(line.as_bytes(), limits.max_parse_bytes);
            if held.saturating_add(cost) > limits.max_parse_bytes {
                tracing::warn!(
                    "AntiGravity: the transcript {file_name} holds more than its overlay may \
                     keep ({} bytes parsed); the steps past it are not filled from it",
                    limits.max_parse_bytes
                );
                full = true;
                return;
            }
            held += cost;
            let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line.trim()) else {
                return;
            };
            let Some(step_index) = record.get("step_index").and_then(Value::as_u64) else {
                return;
            };
            let folded = steps.entry(step_index).or_default();
            for (key, value) in record {
                if is_blank(&value) && folded.get(&key).is_some_and(|kept| !is_blank(kept)) {
                    continue;
                }
                folded.insert(key, value);
            }
        };
        let mut parser = IncrementalJsonlParser::with_limits(0, limits);
        // A read error ends the transcript where it stopped, as it did when
        // lines were read whole.
        let _ = parser.read_records_from_blocking(
            &mut reader,
            limits.max_session_read_bytes,
            |_, line| fold(line),
        );
        if let Some((_, line)) = parser.take_complete_partial_line() {
            fold(line);
        }
        Self {
            file_name: file_name.to_string(),
            lossy: file_name != TRANSCRIPT_FULL_FILE_NAME,
            steps,
        }
    }

    /// Does the transcript hold no step?
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// `records` (a store's, in index order, from `from_index` on) with what
    /// the store lost filled from the transcript (module docs). With
    /// `add_missing`, the transcript steps from `from_index` on that the
    /// store does not hold are added in index order.
    pub fn apply(
        &self,
        records: Vec<AgyStoreRecord>,
        from_index: u64,
        add_missing: bool,
    ) -> (Vec<AgyStoreRecord>, OverlayStats) {
        let mut stats = OverlayStats::default();
        let mut parsed: Vec<ParsedRecord> = records
            .into_iter()
            .map(|record| {
                let value = match serde_json::from_str::<Value>(&record.json) {
                    Ok(Value::Object(map)) => Ok(map),
                    _ => Err(record.json),
                };
                (record.step_index, value)
            })
            .collect();
        let regained = self.regained_calls(&parsed);
        let held: BTreeSet<u64> = parsed.iter().map(|(index, _)| *index).collect();

        for (position, (step_index, record)) in parsed.iter_mut().enumerate() {
            let (Ok(record), Some(transcript)) = (record, self.steps.get(step_index)) else {
                continue;
            };
            if record.get("type") != transcript.get("type") {
                stats.mismatched_steps += 1;
                continue;
            }
            let mut filled = fill_text_fields(record, transcript);
            if let Some(calls) = regained.planner_calls.get(&position) {
                record.insert("tool_calls".into(), Value::Array(calls.clone()));
                filled.push("tool_calls");
            }
            if let Some(call) = regained.executed.get(step_index) {
                record.insert("tool_call".into(), call.clone());
                filled.push("tool_call");
            }
            if filled.is_empty() {
                continue;
            }
            let elided = elided_fields(record, transcript, &filled, self.lossy);
            if !elided.is_empty() {
                record.insert("truncated_fields".into(), json!(elided));
            }
            record.insert(
                TRANSCRIPT_FILL_FIELD.into(),
                json!({ "file": self.file_name, "fields": filled }),
            );
            stats.filled_steps += 1;
        }

        if add_missing {
            for (step_index, transcript) in self.steps.range(from_index..) {
                if held.contains(step_index) {
                    continue;
                }
                let mut record = transcript.clone();
                if self.lossy {
                    list_cut_fields(&mut record);
                }
                record.insert("record_origin".into(), json!(TRANSCRIPT_RECORD_ORIGIN));
                parsed.push((*step_index, Ok(record)));
                stats.added_steps += 1;
            }
            // Stable: the store's own order is kept among its records.
            parsed.sort_by_key(|(step_index, _)| *step_index);
        }

        let records = parsed
            .into_iter()
            .map(|(step_index, record)| AgyStoreRecord {
                step_index,
                json: match record {
                    Ok(map) => Value::Object(map).to_string(),
                    Err(raw) => raw,
                },
            })
            .collect();
        (records, stats)
    }

    /// Every transcript step from `from_index` on, as records with
    /// `record_origin` `transcript`: what is read when the store itself
    /// cannot be, so that the conversation is not lost with it.
    pub fn records_from(&self, from_index: u64) -> Vec<AgyStoreRecord> {
        self.apply(Vec::new(), from_index, true).0
    }

    /// The calls the cleared planner steps among `records` regain from the
    /// transcript, and the store steps that executed them.
    ///
    /// A planner step regains its transcript calls when the store holds
    /// none (`tool_calls` blank, the step of the same type in both copies),
    /// minus the calls a store step answering it already records
    /// ([`match_recorded_calls`]; a step whose `tool_call` ID another store
    /// planner step announces answers that step, not this one). Each
    /// regained call is given the
    /// positional ID the transcript reader would give it,
    /// `agy:<planner step>:<ordinal>`; when the transcript says which step
    /// executed it ([`Self::executing_steps`]) and the store holds that step
    /// without a call of its own, that step gets the call as `tool_call`.
    fn regained_calls(&self, records: &[ParsedRecord]) -> RegainedCalls {
        let mut regained = RegainedCalls::default();
        let fields = |position: usize| records[position].1.as_ref().ok();
        let kind = |position: usize| fields(position)?.get("type")?.as_str();
        let held: HashMap<u64, usize> = records
            .iter()
            .enumerate()
            .map(|(position, (step_index, _))| (*step_index, position))
            .collect();
        // The call IDs the store's planner steps announce themselves. A step
        // answering one of them (a background command an earlier planner
        // step started) records that step's call, not a cleared one's.
        let announced: HashSet<&str> = (0..records.len())
            .filter(|&position| kind(position) == Some("PLANNER_RESPONSE"))
            .filter_map(|position| fields(position)?.get("tool_calls")?.as_array())
            .flatten()
            .filter_map(|call| call.get("id")?.as_str())
            .collect();
        for position in 0..records.len() {
            let step_index = records[position].0;
            let Some(record) = fields(position) else {
                continue;
            };
            let Some(transcript) = self.steps.get(&step_index) else {
                continue;
            };
            if kind(position) != Some("PLANNER_RESPONSE")
                || record.get("type") != transcript.get("type")
                || !record.get("tool_calls").is_none_or(is_blank)
            {
                continue;
            }
            let calls: Vec<&Value> = transcript
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .collect();
            if calls.is_empty() {
                continue;
            }
            // The store steps that answer this planner step: those after it
            // up to the next planner or user step, except a step answering a
            // call another planner step announces.
            let answers_another = |later: usize| {
                fields(later)
                    .and_then(|step| step.get("tool_call")?.get("id")?.as_str())
                    .is_some_and(|id| announced.contains(id))
            };
            let answering: Vec<usize> = (position + 1..records.len())
                .take_while(|&later| {
                    !matches!(kind(later), Some("PLANNER_RESPONSE" | "USER_INPUT"))
                })
                .filter(|&later| !answers_another(later))
                .collect();
            // The calls those steps record, by their `tool_call`.
            let recorded: Vec<RecordedCall<'_>> = answering
                .iter()
                .filter_map(|&later| {
                    let call = fields(later)?.get("tool_call")?;
                    let name = call.get("name")?.as_str().filter(|name| !name.trim().is_empty())?;
                    Some(RecordedCall {
                        step_index: records[later].0,
                        name,
                        args: call.get("args"),
                    })
                })
                .collect();
            // Which step executed each call: by the transcript, else by the
            // store, whose result steps answer the calls in call order too
            // (the transcript may lag the store by the steps it needs).
            let store_executors: Vec<u64> = answering
                .iter()
                .filter(|&&later| fields(later).is_some_and(is_model_result_step))
                .map(|&later| records[later].0)
                .collect();
            let executors = self
                .executing_steps(step_index, calls.len())
                .or_else(|| (store_executors.len() == calls.len()).then_some(store_executors));
            let matched = match_recorded_calls(&calls, &recorded, executors.as_deref());
            let mut planner_calls = Vec::new();
            for (ordinal, call) in calls.iter().enumerate() {
                if matched[ordinal] {
                    continue;
                }
                let mut call = (*call).clone();
                if let Value::Object(fields) = &mut call {
                    if fields.get("id").is_none_or(is_blank) {
                        fields.insert("id".into(), json!(format!("agy:{step_index}:{ordinal}")));
                    }
                }
                let executor = executors.as_ref().map(|steps| steps[ordinal]).filter(|executor| {
                    held.get(executor).and_then(|&at| fields(at)).is_some_and(|step| {
                        step.get("tool_call").is_none_or(is_blank)
                            && step.get("source").and_then(Value::as_str) != Some("USER_EXPLICIT")
                            && step.get("type")
                                == self.steps.get(executor).and_then(|t| t.get("type"))
                    })
                });
                if let Some(executor) = executor {
                    regained.executed.insert(executor, call.clone());
                }
                planner_calls.push(call);
            }
            if !planner_calls.is_empty() {
                regained.planner_calls.insert(position, planner_calls);
            }
        }
        regained
    }

    /// The transcript steps that executed the `call_count` calls of planner
    /// step `planner`, in call order, when the transcript says so exactly:
    /// `agy` answers a planner step's calls in call order, each with one
    /// result step ([`TOOL_RESULT_TYPES`], not one the user ran) before the
    /// next planner or user step. `None` when the transcript holds another
    /// number of result steps there (a call still running, a step the
    /// mirror skipped): position then says nothing reliable.
    fn executing_steps(&self, planner: u64, call_count: usize) -> Option<Vec<u64>> {
        let steps: Vec<u64> = self
            .steps
            .range(planner.saturating_add(1)..)
            .take_while(|(_, step)| {
                !matches!(
                    step.get("type").and_then(Value::as_str),
                    Some("PLANNER_RESPONSE" | "USER_INPUT")
                )
            })
            .filter(|(_, step)| is_model_result_step(step))
            .map(|(step_index, _)| *step_index)
            .collect();
        (steps.len() == call_count).then_some(steps)
    }
}

/// Is `step` the result of a model's call: a step type `agy` writes for a
/// tool's result ([`TOOL_RESULT_TYPES`]) or one that names the call it
/// answers (`tool_call`, which makes any step type a result), and not a
/// tool the user ran in the IDE (`source` `USER_EXPLICIT`), which answers
/// no call?
fn is_model_result_step(step: &Map<String, Value>) -> bool {
    let is_result = step
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| TOOL_RESULT_TYPES.contains(&kind))
        || step.get("tool_call").is_some_and(|call| !is_blank(call));
    is_result && step.get("source").and_then(Value::as_str) != Some("USER_EXPLICIT")
}

/// What [`TranscriptOverlay::regained_calls`] found.
#[derive(Debug, Default)]
struct RegainedCalls {
    /// For each cleared planner record (by position), the calls it regains.
    planner_calls: HashMap<usize, Vec<Value>>,
    /// For each store step (by step index) that executed a regained call
    /// and names none, that call.
    executed: HashMap<u64, Value>,
}

/// A call a store step records as the one it answers (`tool_call`).
#[derive(Debug, Clone, Copy)]
struct RecordedCall<'a> {
    step_index: u64,
    name: &'a str,
    args: Option<&'a Value>,
}

/// Which of a planner step's transcript `calls` the store steps answering
/// it already record (`recorded`): `true` at a call's ordinal when one
/// does. Each recorded call accounts for one transcript call, matched in
/// three passes, each over what the earlier passes left:
///
/// 1. **By the step that executed it**: with `executors` (the result step
///    of each call, in call order, from the transcript,
///    [`TranscriptOverlay::executing_steps`], else from the store when it
///    holds exactly one result step per call), a store step at that index
///    naming the call's tool records that call.
/// 2. **By its arguments**: a store step naming the call's tool with the
///    same arguments ([`args_match`], which allows for a transcript argument
///    cut at 2 KiB).
/// 3. **By its order among the calls of its tool**: the recorded calls of a
///    tool still unmatched are paired, in step order, with that tool's
///    transcript calls still unmatched, in call order (`agy` runs a planner
///    step's calls in call order).
///
/// Every pass pairs one transcript call with one recorded call of the same
/// tool, and pass 3 pairs as many as both sides have left, so for each tool
/// with `t` transcript calls and `r` recorded calls exactly
/// `max(t - r, 0)` calls are left unmatched and regained, whatever the
/// passes before it paired: each call is announced once (the `r` by their
/// own steps, the rest regained), never twice and never lost. Only which
/// of a tool's calls is regained can be wrong, and only when neither its
/// executing step nor its arguments tell; pass 3 then follows call order.
/// A recorded call of a tool the transcript step did not call accounts for
/// no transcript call. Counting by name alone, as before these passes,
/// regained the wrong one of two calls of one tool when only the second was
/// recorded, and paired it with the first call's result.
fn match_recorded_calls(
    calls: &[&Value],
    recorded: &[RecordedCall<'_>],
    executors: Option<&[u64]>,
) -> Vec<bool> {
    let name =
        |call: &Value| call.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let mut matched = vec![false; calls.len()];
    let mut used = vec![false; recorded.len()];
    let pair = |ordinal: usize,
                matched: &mut Vec<bool>,
                used: &mut Vec<bool>,
                accepts: &dyn Fn(&RecordedCall<'_>) -> bool| {
        if let Some(at) = (0..recorded.len()).find(|&at| !used[at] && accepts(&recorded[at])) {
            used[at] = true;
            matched[ordinal] = true;
        }
    };
    if let Some(executors) = executors {
        for (ordinal, call) in calls.iter().enumerate() {
            let tool = name(call);
            pair(ordinal, &mut matched, &mut used, &|recorded| {
                recorded.step_index == executors[ordinal] && recorded.name == tool
            });
        }
    }
    for (ordinal, call) in calls.iter().enumerate() {
        if matched[ordinal] {
            continue;
        }
        let tool = name(call);
        pair(ordinal, &mut matched, &mut used, &|recorded| {
            recorded.name == tool
                && recorded.args.is_some_and(|args| !is_blank(args))
                && args_match(call.get("args"), recorded.args)
        });
    }
    // `pair` takes the first unused recorded call that accepts, so walking
    // the calls in order pairs the leftovers of each tool in order.
    for (ordinal, call) in calls.iter().enumerate() {
        if matched[ordinal] {
            continue;
        }
        let tool = name(call);
        pair(ordinal, &mut matched, &mut used, &|recorded| {
            recorded.name == tool
        });
    }
    matched
}

/// Are a transcript call's `args` those a store step records? Both map
/// each argument to its JSON-encoded value; the same names, and each value
/// equal, or, where the transcript cut the value ([`is_cut_argument`]),
/// the stored value starting with what the transcript kept.
fn args_match(transcript: Option<&Value>, store: Option<&Value>) -> bool {
    let (Some(Value::Object(transcript)), Some(Value::Object(store))) = (transcript, store) else {
        return transcript.is_none_or(is_blank) && store.is_none_or(is_blank);
    };
    transcript.len() == store.len()
        && transcript.iter().all(|(name, kept)| {
            let Some(stored) = store.get(name) else {
                return false;
            };
            match (kept.as_str().and_then(cut_argument_head), stored.as_str()) {
                (Some(head), Some(stored)) => stored.starts_with(head),
                _ => kept == stored,
            }
        })
}

// ---------------------------------------------------------------------------
// What `agy` cut
// ---------------------------------------------------------------------------

/// The bytes `agy` keeps of each end of a long field of `transcript.jsonl`
/// (the head and the tail of a text, the head of a call argument).
const CUT_KEPT_BYTES: usize = 2048;

/// How far a cut may fall short of [`CUT_KEPT_BYTES`]: `agy` cuts on a
/// UTF-8 character boundary, and a character is at most 4 bytes.
const CUT_BOUNDARY_SLACK: usize = 3;

/// The fields whose cut [`elided_fields`] detects: the text fields, a
/// planner step's calls, and the call a store step answers.
const CUT_CHECKED_FIELDS: [&str; 5] = ["content", "thinking", "error", "tool_calls", "tool_call"];

/// The number of the elision marker `\n<truncated N bytes>` at `at` in
/// `text`, and the byte offset just after it; `None` when there is none.
fn cut_marker_at(text: &str, at: usize) -> Option<usize> {
    let rest = text.get(at..)?.strip_prefix("\n<truncated ")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let elided: u64 = rest.get(..digits)?.parse().ok()?;
    let rest = rest[digits..].strip_prefix(" bytes>")?;
    (elided > 0).then_some(text.len() - rest.len())
}

/// The byte offsets where a cut may start: [`CUT_KEPT_BYTES`], or up to
/// [`CUT_BOUNDARY_SLACK`] bytes before it.
fn cut_offsets() -> impl Iterator<Item = usize> {
    (CUT_KEPT_BYTES - CUT_BOUNDARY_SLACK..=CUT_KEPT_BYTES).rev()
}

/// Is `text` a text field (`content`, `thinking`, `error`) that `agy` cut
/// in `transcript.jsonl`? Every release observed cuts a field longer than
/// 4 KiB to its first and last 2 KiB around `\n<truncated N bytes>\n`, N
/// being the bytes it elided; older ones did so without listing the field
/// in `truncated_fields`. Both ends are cut on a character boundary, so each
/// keeps 2,045 to 2,048 bytes. See
/// `docs/research/AntiGravity-Session-File-Format.md`, "Which transcript is
/// lossy".
pub fn is_cut_text(text: &str) -> bool {
    let tail = CUT_KEPT_BYTES - CUT_BOUNDARY_SLACK..=CUT_KEPT_BYTES;
    cut_offsets().any(|at| {
        cut_marker_at(text, at).is_some_and(|end| {
            text[end..].strip_prefix('\n').is_some_and(|kept| tail.contains(&kept.len()))
        })
    })
}

/// What `agy` kept of a call argument it cut in `transcript.jsonl` (its
/// first 2 KiB, followed by `\n<truncated N bytes>` and nothing else), or
/// `None` when `value` was not cut.
fn cut_argument_head(value: &str) -> Option<&str> {
    cut_offsets()
        .find(|&at| cut_marker_at(value, at) == Some(value.len()))
        .map(|at| &value[..at])
}

/// Is `value` a call argument `agy` cut in `transcript.jsonl`
/// ([`cut_argument_head`])? Older releases did not list `tool_calls` in
/// `truncated_fields` when they cut one.
pub fn is_cut_argument(value: &str) -> bool {
    cut_argument_head(value).is_some()
}

/// Does a call (`{"name", "args"}`) hold an argument `agy` cut?
fn call_is_cut(call: &Value) -> bool {
    call.get("args")
        .and_then(Value::as_object)
        .is_some_and(|args| args.values().filter_map(Value::as_str).any(is_cut_argument))
}

/// The fields among `fields` of `record` that the transcript elided: those
/// its line (`transcript`) lists in `truncated_fields`, and those that
/// carry `agy`'s cut marker ([`is_cut_text`], [`is_cut_argument`]), which
/// older releases wrote without listing the field; the marker is looked for
/// only when `detect_cuts` (the transcript is a lossy one,
/// `TranscriptOverlay::lossy`). A `tool_call` filled from a planner step's
/// call is cut when that call is.
fn elided_fields(
    record: &Map<String, Value>,
    transcript: &Map<String, Value>,
    fields: &[&'static str],
    detect_cuts: bool,
) -> Vec<&'static str> {
    let listed: BTreeSet<&str> = transcript
        .get("truncated_fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    fields
        .iter()
        .copied()
        .filter(|field| {
            listed.contains(field)
                || detect_cuts
                    && match (*field, record.get(*field)) {
                        (_, Some(Value::String(text))) => is_cut_text(text),
                        ("tool_calls", Some(Value::Array(calls))) => calls.iter().any(call_is_cut),
                        ("tool_call", Some(call)) => call_is_cut(call),
                        _ => false,
                    }
        })
        .collect()
}

/// Add to a transcript record's `truncated_fields` the fields that carry
/// `agy`'s cut marker and are not listed yet (an older release listed
/// none); the fields it lists stay listed.
fn list_cut_fields(record: &mut Map<String, Value>) {
    let present: Vec<&'static str> = CUT_CHECKED_FIELDS
        .into_iter()
        .filter(|field| record.get(*field).is_some_and(|value| !is_blank(value)))
        .collect();
    let detected = elided_fields(record, &Map::new(), &present, true);
    let mut listed: Vec<Value> = record
        .get("truncated_fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let before = listed.len();
    for field in detected {
        if !listed.iter().any(|name| name == field) {
            listed.push(json!(field));
        }
    }
    if listed.len() != before {
        record.insert("truncated_fields".into(), Value::Array(listed));
    }
}

/// Fill `record`'s blank text fields from the transcript record of the
/// same step; the names of the fields filled.
fn fill_text_fields(
    record: &mut Map<String, Value>,
    transcript: &Map<String, Value>,
) -> Vec<&'static str> {
    let mut filled = Vec::new();
    for field in TEXT_FIELDS {
        let Some(text) = transcript.get(field).filter(|value| !is_blank(value)) else {
            continue;
        };
        if record.get(field).is_none_or(is_blank) {
            record.insert(field.into(), text.clone());
            filled.push(field);
        }
    }
    filled
}

/// A value that carries nothing: `null`, whitespace, `[]` or `{}`.
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(step_index: u64, value: Value) -> AgyStoreRecord {
        AgyStoreRecord {
            step_index,
            json: value.to_string(),
        }
    }

    fn overlay(lines: &[Value]) -> TranscriptOverlay {
        let text = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        TranscriptOverlay::from_reader("transcript.jsonl", text.as_bytes())
    }

    fn values(records: &[AgyStoreRecord]) -> Vec<Value> {
        records
            .iter()
            .map(|record| serde_json::from_str(&record.json).expect("record is JSON"))
            .collect()
    }

    /// A step written twice keeps what its earlier line held when the later
    /// line leaves it blank, and takes what the later line sets.
    #[test]
    #[serial_test::parallel(env)]
    fn a_step_written_twice_keeps_every_field_any_line_set() {
        let folded = overlay(&[
            json!({"step_index": 3, "type": "VIEW_FILE", "status": "RUNNING", "content": "x"}),
            json!({"step_index": 3, "type": "VIEW_FILE", "status": "CLEARED", "content": ""}),
            json!("not an object"),
            json!({"type": "VIEW_FILE"}),
        ]);
        assert_eq!(folded.steps.len(), 1);
        assert_eq!(folded.steps[&3]["content"], "x");
        assert_eq!(folded.steps[&3]["status"], "CLEARED");
    }

    /// Blank store fields are filled and marked; a field the store holds is
    /// never replaced; a type mismatch fills nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn only_what_the_store_lost_is_filled() {
        let transcript = overlay(&[
            json!({"step_index": 0, "type": "USER_INPUT", "content": "prompt"}),
            json!({"step_index": 1, "type": "VIEW_FILE", "content": "cut",
                   "truncated_fields": ["content"]}),
            json!({"step_index": 2, "type": "PLANNER_RESPONSE", "content": "older"}),
            json!({"step_index": 3, "type": "RUN_COMMAND", "content": "other step"}),
        ]);
        let store = vec![
            record(
                0,
                json!({"step_index": 0, "type": "USER_INPUT", "status": "CLEARED"}),
            ),
            record(
                1,
                json!({"step_index": 1, "type": "VIEW_FILE", "content": " "}),
            ),
            record(
                2,
                json!({"step_index": 2, "type": "PLANNER_RESPONSE", "content": "full"}),
            ),
            record(3, json!({"step_index": 3, "type": "VIEW_FILE"})),
        ];
        let (records, stats) = transcript.apply(store, 0, true);
        let out = values(&records);
        assert_eq!(out[0]["content"], "prompt");
        assert_eq!(out[0]["status"], "CLEARED");
        assert_eq!(
            out[0][TRANSCRIPT_FILL_FIELD],
            json!({"file": "transcript.jsonl", "fields": ["content"]})
        );
        assert_eq!(out[1]["content"], "cut");
        assert_eq!(out[1]["truncated_fields"], json!(["content"]));
        assert_eq!(out[2]["content"], "full");
        assert!(out[2].get(TRANSCRIPT_FILL_FIELD).is_none());
        assert!(out[3].get("content").is_none());
        assert_eq!(
            stats,
            OverlayStats {
                filled_steps: 2,
                added_steps: 0,
                mismatched_steps: 1
            }
        );
    }

    /// A cleared planner step gets back the calls no later store step
    /// records; the recorded ones keep their real IDs on their own steps.
    #[test]
    #[serial_test::parallel(env)]
    fn a_cleared_planner_step_gets_back_only_unrecorded_calls() {
        let transcript = overlay(&[json!({
            "step_index": 0, "type": "PLANNER_RESPONSE",
            "tool_calls": [{"name": "view_file", "args": {}}, {"name": "run_command", "args": {}}]
        })]);
        let store = vec![
            record(0, json!({"step_index": 0, "type": "PLANNER_RESPONSE"})),
            record(
                1,
                json!({"step_index": 1, "type": "VIEW_FILE",
                       "tool_call": {"id": "c1", "name": "view_file"}}),
            ),
            record(
                2,
                json!({"step_index": 2, "type": "USER_INPUT", "content": "next"}),
            ),
            record(
                3,
                json!({"step_index": 3, "type": "RUN_COMMAND",
                       "tool_call": {"id": "c2", "name": "run_command"}}),
            ),
        ];
        let (records, _) = transcript.apply(store, 0, false);
        let out = values(&records);
        assert_eq!(
            out[0]["tool_calls"],
            json!([{"name": "run_command", "args": {}, "id": "agy:0:1"}])
        );
    }

    /// Transcript steps the store does not hold are added in a complete
    /// read, in index order, and only from `from_index` on.
    #[test]
    #[serial_test::parallel(env)]
    fn steps_only_the_transcript_holds_are_added_in_order() {
        let transcript = overlay(&[
            json!({"step_index": 1, "type": "SYSTEM_MESSAGE"}),
            json!({"step_index": 4, "type": "PLANNER_RESPONSE", "content": "tail"}),
        ]);
        let store = vec![
            record(
                2,
                json!({"step_index": 2, "type": "USER_INPUT", "content": "a"}),
            ),
            record(
                3,
                json!({"step_index": 3, "type": "PLANNER_RESPONSE", "content": "b"}),
            ),
        ];
        let (records, stats) = transcript.apply(store.clone(), 2, true);
        assert_eq!(
            records.iter().map(|record| record.step_index).collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert_eq!(
            values(&records)[2]["record_origin"],
            TRANSCRIPT_RECORD_ORIGIN
        );
        assert_eq!(stats.added_steps, 1);
        let (live, _) = transcript.apply(store, 2, false);
        assert_eq!(live.len(), 2);
        assert_eq!(transcript.records_from(0).len(), 2);
    }

    /// A synthetic field `agy` cut: `head` bytes, the marker, `tail` bytes.
    fn cut_text(head: &str, elided: usize, tail: &str) -> String {
        format!("{head}\n<truncated {elided} bytes>\n{tail}")
    }

    /// FSA2m residual (failed before the fix: calls were de-duplicated by
    /// name, so the first `view_file` was taken as the recorded one and the
    /// second, recorded, call was regained and paired with the first read):
    /// a cleared planner step made two calls of one tool and the store
    /// records only the second, on the step that executed it. The first
    /// call is regained, with the positional ID, and attached to the step
    /// that executed it, which names no call; the recorded step is left
    /// alone. Without the result steps in the transcript, the store's own
    /// result steps (and the arguments) decide, and the regained call is the
    /// same.
    #[test]
    #[serial_test::parallel(env)]
    fn two_calls_of_one_tool_are_told_apart_when_only_one_is_recorded() {
        let first = json!({"name": "view_file", "args": {"AbsolutePath": "\"/w/a.txt\""}});
        let second = json!({"name": "view_file", "args": {"AbsolutePath": "\"/w/b.txt\""}});
        let planner = json!({"step_index": 0, "type": "PLANNER_RESPONSE",
                             "tool_calls": [first.clone(), second.clone()]});
        let store = vec![
            record(
                0,
                json!({"step_index": 0, "type": "PLANNER_RESPONSE", "status": "CLEARED"}),
            ),
            record(
                1,
                json!({"step_index": 1, "type": "VIEW_FILE", "status": "CLEARED"}),
            ),
            record(
                2,
                json!({"step_index": 2, "type": "VIEW_FILE", "content": "b",
                       "tool_call": {"id": "c2", "name": "view_file",
                                     "args": {"AbsolutePath": "\"/w/b.txt\""}}}),
            ),
        ];
        let mut regained = first.clone();
        regained["id"] = json!("agy:0:0");

        let with_results = overlay(&[
            planner.clone(),
            json!({"step_index": 1, "type": "VIEW_FILE", "source": "MODEL", "content": "a"}),
            json!({"step_index": 2, "type": "VIEW_FILE", "source": "MODEL", "content": "b"}),
        ]);
        let (records, _) = with_results.apply(store.clone(), 0, false);
        let out = values(&records);
        assert_eq!(out[0]["tool_calls"], json!([regained.clone()]));
        assert_eq!(out[1]["tool_call"], regained);
        assert_eq!(out[1]["content"], "a");
        assert_eq!(
            out[1][TRANSCRIPT_FILL_FIELD]["fields"],
            json!(["content", "tool_call"])
        );
        assert_eq!(out[2]["tool_call"]["id"], "c2");
        assert!(out[2].get(TRANSCRIPT_FILL_FIELD).is_none());

        let without_results = overlay(&[planner]);
        let (records, _) = without_results.apply(store, 0, false);
        let out = values(&records);
        assert_eq!(out[0]["tool_calls"], json!([regained]));
        // The store's result steps still align the calls (pass 1), but the
        // transcript holds no step 1 to fill, so its call is left to the
        // converter's positional pairing, which picks the same call.
        assert!(out[1].get("tool_call").is_none());
    }

    /// A recorded call whose transcript copy was cut still matches by its
    /// arguments; with two calls of one tool left, one recorded and no
    /// other evidence, the recorded call accounts for the first and only the
    /// second is regained, so neither is announced twice.
    #[test]
    #[serial_test::parallel(env)]
    fn arguments_match_through_a_cut_and_leftovers_pair_in_call_order() {
        let long = "x".repeat(3000);
        let kept = cut_text(&long[..2048], 952, "").trim_end_matches('\n').to_string();
        assert!(is_cut_argument(&kept));
        let cut_call = json!({"name": "write_to_file", "args": {"CodeContent": kept}});
        assert!(args_match(
            cut_call.get("args"),
            Some(&json!({"CodeContent": long}))
        ));
        assert!(!args_match(
            cut_call.get("args"),
            Some(&json!({"CodeContent": "y".repeat(3000)}))
        ));

        let calls = [&cut_call];
        let recorded = [RecordedCall {
            step_index: 9,
            name: "write_to_file",
            args: Some(&json!({"CodeContent": long})),
        }];
        assert_eq!(match_recorded_calls(&calls, &recorded, None), vec![true]);

        let a = json!({"name": "run_command", "args": {"CommandLine": "\"a\""}});
        let b = json!({"name": "run_command", "args": {"CommandLine": "\"b\""}});
        let nameless = [RecordedCall {
            step_index: 5,
            name: "run_command",
            args: None,
        }];
        assert_eq!(
            match_recorded_calls(&[&a, &b], &nameless, None),
            vec![true, false]
        );
        assert_eq!(match_recorded_calls(&[&a], &nameless, None), vec![true]);
    }

    /// The matching never announces a call twice and never loses one: over
    /// every planner step of up to three calls of two tools, every set of up
    /// to two recorded calls (of those tools or another, with matching,
    /// different or no arguments, on any answering step) and every
    /// alignment of executing steps, the calls of each tool left unmatched
    /// (and so regained) are exactly `max(t - r, 0)`, `t` being the
    /// transcript calls of that tool and `r` the recorded ones.
    #[test]
    #[serial_test::parallel(env)]
    fn a_call_is_regained_exactly_when_no_recorded_call_accounts_for_it() {
        let tools = ["x", "y"];
        let arguments = [json!({"P": "1"}), json!({"P": "2"})];
        let one_call: Vec<Value> = tools
            .iter()
            .flat_map(|tool| arguments.iter().map(move |args| json!({"name": tool, "args": args})))
            .collect();
        // Every sequence of 0 to 3 calls: each length extends the last.
        let mut transcript_sets: Vec<Vec<Value>> = vec![Vec::new()];
        let mut frontier = transcript_sets.clone();
        for _ in 0..3 {
            frontier = frontier
                .iter()
                .flat_map(|set| {
                    one_call.iter().map(move |call| {
                        let mut set = set.clone();
                        set.push(call.clone());
                        set
                    })
                })
                .collect();
            transcript_sets.extend(frontier.iter().cloned());
        }
        let recorded_args = [Some(json!({"P": "1"})), Some(json!({"P": "3"})), None];
        let mut recorded_one = Vec::new();
        for tool in ["x", "y", "z"] {
            for args in &recorded_args {
                for step_index in 1..=3 {
                    recorded_one.push((step_index, tool, args.clone()));
                }
            }
        }
        let mut recorded_sets = vec![Vec::new()];
        for first in &recorded_one {
            recorded_sets.push(vec![first.clone()]);
            for second in &recorded_one {
                recorded_sets.push(vec![first.clone(), second.clone()]);
            }
        }
        let mut checked = 0_u64;
        for transcript in &transcript_sets {
            let calls: Vec<&Value> = transcript.iter().collect();
            let in_order: Vec<u64> = (1..=calls.len() as u64).collect();
            let reversed: Vec<u64> = in_order.iter().rev().copied().collect();
            for recorded in &recorded_sets {
                let recorded: Vec<RecordedCall<'_>> = recorded
                    .iter()
                    .map(|(step_index, name, args)| RecordedCall {
                        step_index: *step_index,
                        name,
                        args: args.as_ref(),
                    })
                    .collect();
                for executors in [None, Some(in_order.as_slice()), Some(reversed.as_slice())] {
                    let matched = match_recorded_calls(&calls, &recorded, executors);
                    for tool in tools {
                        let of_tool = |call: &Value| call["name"] == tool;
                        let t = calls.iter().filter(|call| of_tool(call)).count();
                        let r = recorded.iter().filter(|call| call.name == tool).count();
                        let regained = calls
                            .iter()
                            .zip(&matched)
                            .filter(|(call, matched)| of_tool(call) && !**matched)
                            .count();
                        assert_eq!(
                            regained,
                            t.saturating_sub(r),
                            "calls {calls:?}, recorded {recorded:?}, executors {executors:?}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 100_000, "the space was enumerated ({checked})");
    }

    /// A store step answering a call that another store planner step
    /// announces (a background command an earlier step started) records
    /// that call, not one of the cleared planner step's, which is regained.
    #[test]
    #[serial_test::parallel(env)]
    fn a_call_another_planner_step_announces_accounts_for_no_cleared_call() {
        let transcript = overlay(&[json!({
            "step_index": 1, "type": "PLANNER_RESPONSE",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"b\""}}]
        })]);
        let store = vec![
            record(
                0,
                json!({"step_index": 0, "type": "PLANNER_RESPONSE",
                       "tool_calls": [{"id": "bg", "name": "run_command",
                                       "args": {"CommandLine": "\"a\""}}]}),
            ),
            record(1, json!({"step_index": 1, "type": "PLANNER_RESPONSE"})),
            record(
                2,
                json!({"step_index": 2, "type": "RUN_COMMAND",
                       "tool_call": {"id": "bg", "name": "run_command",
                                     "args": {"CommandLine": "\"a\""}}}),
            ),
        ];
        let (records, _) = transcript.apply(store, 0, false);
        let out = values(&records);
        assert_eq!(
            out[1]["tool_calls"],
            json!([{"name": "run_command", "args": {"CommandLine": "\"b\""}, "id": "agy:1:0"}])
        );
    }

    /// `agy`'s cut is recognized by its exact shape: a text's first and
    /// last 2 KiB (each on a character boundary) around
    /// `\n<truncated N bytes>\n`, an argument's first 2 KiB before
    /// `\n<truncated N bytes>`. Anything else is not a cut.
    #[test]
    #[serial_test::parallel(env)]
    fn agys_cut_is_recognized_by_its_exact_shape() {
        let ascii = "a".repeat(2048);
        let cut = cut_text(&ascii, 5000, &ascii);
        assert!(is_cut_text(&cut));
        // A cut that fell back to a character boundary: 2,046 bytes kept.
        let wide = format!("{}é", "a".repeat(2044));
        assert_eq!(wide.len(), 2046);
        assert!(is_cut_text(&cut_text(&wide, 10, &ascii)));
        for not_cut in [
            ascii.clone(),
            cut_text(&ascii[..1000], 5000, &ascii),
            cut_text(&ascii, 5000, &ascii[..1000]),
            cut_text(&ascii, 0, &ascii),
            format!("{ascii}\n<truncated many bytes>\n{ascii}"),
        ] {
            assert!(!is_cut_text(&not_cut));
        }
        assert!(!is_cut_argument(&cut));
        assert!(is_cut_argument(&format!("{ascii}\n<truncated 12 bytes>")));
        assert!(!is_cut_argument(&format!(
            "{ascii}\n<truncated 12 bytes>\n"
        )));
        assert!(!is_cut_argument(&format!(
            "{}\n<truncated 12 bytes>",
            &ascii[..100]
        )));
    }

    /// FSA2m residual (failed before the fix: an older `agy` cut fields
    /// without listing them, and the filled records carried
    /// `transcript_fill` but no `truncated_fields`): a field carrying
    /// `agy`'s cut is listed in `truncated_fields`, whether filled into a
    /// store step, regained as a call, attached to the step that ran it, or
    /// added from the transcript; a field the transcript lists stays listed.
    #[test]
    #[serial_test::parallel(env)]
    fn fields_an_older_agy_cut_silently_are_listed_as_truncated() {
        let ascii = "a".repeat(2048);
        let cut = cut_text(&ascii, 5000, &ascii);
        let argument = format!("{ascii}\n<truncated 12 bytes>");
        let transcript = overlay(&[
            json!({"step_index": 0, "type": "PLANNER_RESPONSE", "content": cut.clone(),
                   "tool_calls": [{"name": "write_to_file", "args": {"CodeContent": argument}}]}),
            json!({"step_index": 1, "type": "CODE_ACTION", "source": "MODEL", "content": "ok"}),
            json!({"step_index": 2, "type": "USER_INPUT", "content": "next"}),
            json!({"step_index": 3, "type": "VIEW_FILE", "content": cut.clone()}),
            json!({"step_index": 4, "type": "VIEW_FILE", "content": cut.clone(),
                   "truncated_fields": ["content"]}),
        ]);
        let store = vec![
            record(0, json!({"step_index": 0, "type": "PLANNER_RESPONSE"})),
            record(
                1,
                json!({"step_index": 1, "type": "CODE_ACTION", "content": "ok"}),
            ),
        ];
        let (records, _) = transcript.apply(store, 0, true);
        let out = values(&records);
        assert_eq!(out[0]["truncated_fields"], json!(["content", "tool_calls"]));
        assert_eq!(out[1]["tool_call"]["id"], "agy:0:0");
        assert_eq!(out[1]["truncated_fields"], json!(["tool_call"]));
        assert!(out[2].get("truncated_fields").is_none());
        assert_eq!(out[3]["truncated_fields"], json!(["content"]));
        assert_eq!(out[3]["record_origin"], TRANSCRIPT_RECORD_ORIGIN);
        assert_eq!(out[4]["truncated_fields"], json!(["content"]));

        // `transcript_full.jsonl` is never cut, so the same characters
        // there are the step's own text and nothing is listed.
        let lines = [
            json!({"step_index": 0, "type": "VIEW_FILE", "content": cut.clone()}),
            json!({"step_index": 1, "type": "VIEW_FILE", "content": cut}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        let full = TranscriptOverlay::from_reader(TRANSCRIPT_FULL_FILE_NAME, lines.as_bytes());
        let (records, _) = full.apply(
            vec![record(0, json!({"step_index": 0, "type": "VIEW_FILE"}))],
            0,
            true,
        );
        let out = values(&records);
        assert_eq!(out[0][TRANSCRIPT_FILL_FIELD]["fields"], json!(["content"]));
        assert!(out[0].get("truncated_fields").is_none());
        assert!(out[1].get("truncated_fields").is_none());
    }
}
