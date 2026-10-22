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
//!   written before that, so it still holds the content, cut at about
//!   4 KiB when the transcript is the lossy one.
//! - **Steps the store does not hold yet**, when a store lags its mirror.
//!
//! So neither copy is a superset of the other, and the reader merges them,
//! step by step (`steps.idx` equals the transcript's `step_index`): the
//! store's record is kept, and a text field it lacks (`content`, `thinking`,
//! `error`) is taken from the transcript record of the same step and type.
//! A cleared planner step's `tool_calls` are taken too, except those a
//! later store step already names in its own `tool_call` (with the call's
//! real ID), so no call is announced twice. A filled record says so in
//! `transcript_fill` (`{"file": …, "fields": […]}`), and lists in
//! `truncated_fields` the filled fields the transcript elided. In a
//! complete read, a transcript step the store does not hold is added with
//! `record_origin` `transcript`. A step whose type differs between the two
//! copies is never filled: the indices do not describe the same step.
//!
//! See `docs/research/AntiGravity-Session-File-Format.md`, "Reading a
//! conversation: which source".

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::BufRead;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::source::transcript_beside_store;
use super::trajectory::{AgyStoreError, AgyStoreRead, AgyStoreRecord, read_store};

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
        let file = std::fs::File::open(&transcript)
            .map_err(|error| {
                tracing::warn!(
                    "AntiGravity: cannot read {} to fill the store {}: {error}",
                    transcript.display(),
                    store.display()
                );
            })
            .ok()?;
        let file_name = transcript.file_name()?.to_string_lossy().into_owned();
        Some(Self::from_reader(&file_name, std::io::BufReader::new(file)))
    }

    /// Fold a transcript read from `reader`. A step written more than once
    /// (`RUNNING`, then `DONE`) keeps every field a later line sets, and a
    /// field a later line leaves blank keeps its earlier value: a later line
    /// of a step that was cleared does not erase what an earlier one held.
    /// Lines that are not objects with a `step_index` are skipped; the store
    /// is what is read, and the transcript only fills it.
    pub fn from_reader(file_name: &str, reader: impl BufRead) -> Self {
        let mut steps: BTreeMap<u64, Map<String, Value>> = BTreeMap::new();
        for line in reader.lines() {
            let Ok(line) = line else {
                break;
            };
            let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let Some(step_index) = record.get("step_index").and_then(Value::as_u64) else {
                continue;
            };
            let folded = steps.entry(step_index).or_default();
            for (key, value) in record {
                if is_blank(&value) && folded.get(&key).is_some_and(|kept| !is_blank(kept)) {
                    continue;
                }
                folded.insert(key, value);
            }
        }
        Self {
            file_name: file_name.to_string(),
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
        let recorded_calls = recorded_calls_per_planner(&parsed);
        let held: BTreeSet<u64> = parsed.iter().map(|(index, _)| *index).collect();

        for (position, (step_index, record)) in parsed.iter_mut().enumerate() {
            let (Ok(record), Some(transcript)) = (record, self.steps.get(step_index)) else {
                continue;
            };
            if record.get("type") != transcript.get("type") {
                stats.mismatched_steps += 1;
                continue;
            }
            let filled = fill_record(
                record,
                transcript,
                recorded_calls.get(&position).map(Vec::as_slice).unwrap_or_default(),
            );
            if filled.is_empty() {
                continue;
            }
            let elided: Vec<&str> = transcript
                .get("truncated_fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|field| filled.contains(field))
                .collect();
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
}

/// Fill `record`'s blank text fields, and a planner step's missing calls,
/// from the transcript record of the same step; the names of the fields
/// filled. `recorded` names the calls later store steps already record for
/// this planner step.
fn fill_record(
    record: &mut Map<String, Value>,
    transcript: &Map<String, Value>,
    recorded: &[String],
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
    let is_planner = record.get("type").and_then(Value::as_str) == Some("PLANNER_RESPONSE");
    if is_planner && record.get("tool_calls").is_none_or(is_blank) {
        let calls = unrecorded_calls(transcript, recorded);
        if !calls.is_empty() {
            record.insert("tool_calls".into(), Value::Array(calls));
            filled.push("tool_calls");
        }
    }
    filled
}

/// The transcript calls of a planner step that no later store step records:
/// each recorded call name takes one transcript call of that name, in order.
fn unrecorded_calls(transcript: &Map<String, Value>, recorded: &[String]) -> Vec<Value> {
    let mut remaining: HashMap<&str, usize> = HashMap::new();
    for name in recorded {
        *remaining.entry(name.as_str()).or_default() += 1;
    }
    transcript
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|call| {
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
            match remaining.get_mut(name) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    false
                }
                _ => true,
            }
        })
        .cloned()
        .collect()
}

/// For each planner record (by position), the names of the calls that the
/// store records on the steps answering it: the steps after it up to the
/// next planner or user step, by their `tool_call`.
fn recorded_calls_per_planner(records: &[ParsedRecord]) -> HashMap<usize, Vec<String>> {
    let kind = |position: usize| {
        records[position]
            .1
            .as_ref()
            .ok()
            .and_then(|record| record.get("type"))
            .and_then(Value::as_str)
    };
    let mut calls = HashMap::new();
    for position in 0..records.len() {
        if kind(position) != Some("PLANNER_RESPONSE") {
            continue;
        }
        let names = (position + 1..records.len())
            .take_while(|&later| !matches!(kind(later), Some("PLANNER_RESPONSE" | "USER_INPUT")))
            .filter_map(|later| {
                let record = records[later].1.as_ref().ok()?;
                let name = record.get("tool_call")?.get("name")?.as_str()?;
                (!name.trim().is_empty()).then(|| name.to_string())
            })
            .collect();
        calls.insert(position, names);
    }
    calls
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
            json!([{"name": "run_command", "args": {}}])
        );
    }

    /// Transcript steps the store does not hold are added in a complete
    /// read, in index order, and only from `from_index` on.
    #[test]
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
}
