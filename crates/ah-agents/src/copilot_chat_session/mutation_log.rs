// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Replay VS Code's chat session log (`chatSessions/<id>.jsonl`).
//!
//! VS Code 1.109 and later persist a chat session as an append log
//! (`ObjectMutationLog`,
//! <https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/model/objectMutationLog.ts>,
//! driven by `ChatSessionOperationLog` in `chatSessionOperationLog.ts`
//! beside it). Each line is one JSON entry:
//!
//! | `kind` | entry | effect |
//! |-|-|-|
//! | `0` | `{kind, v}` | the whole state (`ISerializableChatData`); only the first line, or a compaction that rewrites the file |
//! | `1` | `{kind, k, v}` | set the property at path `k` (keys and array indexes) to `v` |
//! | `2` | `{kind, k, v?, i?}` | the array at `k`: truncate to `i` when set, then append `v` |
//! | `3` | `{kind, k}` | delete the property at `k` |
//!
//! [`replay`] applies them in order, as `ObjectMutationLog.read` does, and
//! returns the state the last line leaves: the same document a flat
//! `<id>.json` holds. Entries that cannot apply (a path through a missing
//! object, an unknown kind) are counted rather than fatal, so that a log cut
//! short by a crash still yields everything before the cut.

use serde_json::Value;

use crate::session_watchers::{JsonlFramingLimits, json_parse_cost};

/// How far past an array's end a `set` may assign: the holes it leaves
/// read back as null. VS Code assigns at or just past the end; a log that
/// assigns further is damaged or hostile, and the entry is rejected.
const MAX_ARRAY_GAP: usize = 1024;

/// What [`replay`] made of a log.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayedLog {
    /// The state after the last entry.
    pub state: Value,
    /// Non-empty lines read.
    pub entries: u64,
    /// Lines that were not JSON or did not apply to the state.
    pub rejected: u64,
}

/// Why a log yields no state at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    /// The file holds no entry.
    #[error("the chat session log is empty")]
    Empty,
    /// No line is a `kind: 0` entry, so there is no state to apply the
    /// others to (`ObjectMutationLog.read`: "Log file is missing an initial
    /// entry").
    #[error("the chat session log has no initial (kind 0) entry")]
    NoInitialEntry,
}

/// Replay the log `bytes` (see the module docs).
///
/// # Errors
///
/// [`ReplayError`] when the log holds no entry or no initial state.
pub fn replay(bytes: &[u8]) -> Result<ReplayedLog, ReplayError> {
    let mut state: Option<Value> = None;
    let mut entries = 0u64;
    let mut rejected = 0u64;
    // The replay is bounded as a session watcher's read is (SEC-681): a line
    // longer than a record, or costlier to parse than a line may be, is
    // rejected unparsed, and the lines applied may cost at most one line's
    // parse budget in all ([`json_parse_cost`]), since the state they build
    // is held whole; the lines past it are rejected. The elements a `set`
    // adds to an array to reach an index past its end are charged to the
    // same budget, one `Value` each (SEC-681): a line of a few bytes may
    // add up to `MAX_ARRAY_GAP` of them, which its parse cost does not
    // count, so without the charge small lines could build a state many
    // times the budget.
    let limits = JsonlFramingLimits::SESSION_WATCHERS;
    let mut parsed = 0_u64;
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        entries += 1;
        if line.len() > limits.max_line_bytes {
            rejected += 1;
            continue;
        }
        let cost = json_parse_cost(line, limits.max_parse_bytes);
        if parsed.saturating_add(cost) > limits.max_parse_bytes {
            rejected += 1;
            continue;
        }
        parsed += cost;
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            rejected += 1;
            continue;
        };
        let kind = entry.get("kind").and_then(Value::as_u64);
        if kind == Some(0) {
            state = Some(entry.get("v").cloned().unwrap_or(Value::Null));
            continue;
        }
        let Some(current) = state.as_mut() else {
            rejected += 1;
            continue;
        };
        let path = entry.get("k").and_then(Value::as_array);
        let mut growth = GrowthBudget {
            remaining: limits.max_parse_bytes.saturating_sub(parsed),
        };
        let applied = match (kind, path) {
            (Some(1), Some(path)) => set(
                current,
                path,
                Some(entry.get("v").cloned().unwrap_or(Value::Null)),
                &mut growth,
            ),
            (Some(3), Some(path)) => set(current, path, None, &mut growth),
            (Some(2), Some(path)) => push(
                current,
                path,
                entry.get("v").and_then(Value::as_array),
                entry.get("i").and_then(Value::as_u64),
            ),
            _ => false,
        };
        parsed = limits.max_parse_bytes.saturating_sub(growth.remaining);
        if !applied {
            rejected += 1;
        }
    }
    if entries == 0 {
        return Err(ReplayError::Empty);
    }
    let state = state.ok_or(ReplayError::NoInitialEntry)?;
    Ok(ReplayedLog {
        state,
        entries,
        rejected,
    })
}

/// The container `path` (all but its last segment) leads to.
fn container<'a>(state: &'a mut Value, path: &[Value]) -> Option<&'a mut Value> {
    let mut current = state;
    for segment in path {
        current = child(current, segment)?;
    }
    Some(current)
}

fn child<'a>(value: &'a mut Value, segment: &Value) -> Option<&'a mut Value> {
    match (value, segment) {
        (Value::Object(map), Value::String(key)) => map.get_mut(key),
        (Value::Array(items), Value::Number(index)) => {
            items.get_mut(usize::try_from(index.as_u64()?).ok()?)
        }
        // VS Code paths are keys of objects and indexes of arrays; a key
        // spelled as a number, or an index as a string, still names the
        // member the writer meant.
        (Value::Object(map), Value::Number(index)) => map.get_mut(&index.to_string()),
        (Value::Array(items), Value::String(index)) => items.get_mut(index.parse::<usize>().ok()?),
        _ => None,
    }
}

/// What is left of the replay's parse budget for the elements a `set` adds
/// to an array past its end (SEC-681).
struct GrowthBudget {
    remaining: u64,
}

impl GrowthBudget {
    /// Take the cost of `added` new array elements from the budget: `false`,
    /// taking nothing, when they cost more than is left.
    fn take_elements(&mut self, added: usize) -> bool {
        let element = std::mem::size_of::<Value>() as u64;
        let cost = (added as u64).saturating_mul(element);
        if cost > self.remaining {
            return false;
        }
        self.remaining -= cost;
        true
    }
}

/// Set (`Some`) or delete (`None`) the member at `path`. An empty path
/// replaces nothing (`_applySet` leaves the root to the initial entry).
/// The elements an assignment past an array's end adds come out of
/// `growth`; one it cannot pay for is rejected.
fn set(state: &mut Value, path: &[Value], value: Option<Value>, growth: &mut GrowthBudget) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return true;
    };
    let Some(parent) = container(state, parents) else {
        return false;
    };
    match (parent, last, value) {
        (Value::Object(map), Value::String(key), Some(value)) => {
            map.insert(key.clone(), value);
            true
        }
        (Value::Object(map), Value::String(key), None) => {
            map.remove(key);
            true
        }
        (Value::Object(map), Value::Number(key), value) => {
            let key = key.to_string();
            match value {
                Some(value) => map.insert(key, value),
                None => map.remove(&key),
            };
            true
        }
        (Value::Array(items), Value::Number(index), value) => {
            let Some(index) = index.as_u64().and_then(|index| usize::try_from(index).ok()) else {
                return false;
            };
            // JavaScript assigns past the end by growing the array; a
            // deleted element reads back as `undefined`, kept here as null.
            // An index far past the end (which the log, not VS Code, would
            // hold) is rejected rather than grown to (SEC-681).
            if index > items.len().saturating_add(MAX_ARRAY_GAP) {
                return false;
            }
            if index >= items.len() {
                if !growth.take_elements(index + 1 - items.len()) {
                    return false;
                }
                items.resize(index + 1, Value::Null);
            }
            items[index] = value.unwrap_or(Value::Null);
            true
        }
        _ => false,
    }
}

/// Truncate the array at `path` to `truncate` (when set), then append
/// `values` (`_applyPush`; a missing array is created).
fn push(
    state: &mut Value,
    path: &[Value],
    values: Option<&Vec<Value>>,
    truncate: Option<u64>,
) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let Some(parent) = container(state, parents) else {
        return false;
    };
    let slot = match (parent, last) {
        (Value::Object(map), Value::String(key)) => {
            map.entry(key.clone()).or_insert_with(|| Value::Array(Vec::new()))
        }
        (parent @ Value::Array(_), segment) => match child(parent, segment) {
            Some(slot) => slot,
            None => return false,
        },
        _ => return false,
    };
    if !slot.is_array() {
        *slot = Value::Array(Vec::new());
    }
    let Value::Array(items) = slot else {
        return false;
    };
    if let Some(length) = truncate.and_then(|length| usize::try_from(length).ok()) {
        items.truncate(length);
    }
    if let Some(values) = values {
        items.extend(values.iter().cloned());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn log(lines: &[Value]) -> Vec<u8> {
        lines.iter().map(|line| format!("{line}\n")).collect::<String>().into_bytes()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn replay_applies_set_push_and_delete_in_order() {
        let bytes = log(&[
            json!({"kind": 0, "v": {"version": 3, "sessionId": "s", "requests": [], "inputState": {"x": 1}}}),
            json!({"kind": 1, "k": ["customTitle"], "v": "T"}),
            json!({"kind": 2, "k": ["requests"], "v": [{"requestId": "r1", "response": []}]}),
            json!({"kind": 2, "k": ["requests", 0, "response"], "v": [{"value": "a"}, {"value": "b"}]}),
            // Truncate to one part, then append another.
            json!({"kind": 2, "k": ["requests", 0, "response"], "v": [{"value": "c"}], "i": 1}),
            json!({"kind": 1, "k": ["requests", 0, "response", 0, "value"], "v": "A"}),
            json!({"kind": 3, "k": ["inputState"]}),
            // Truncate only.
            json!({"kind": 2, "k": ["requests"], "i": 1}),
        ]);
        let replayed = replay(&bytes).expect("replay");
        assert_eq!(replayed.rejected, 0);
        assert_eq!(replayed.entries, 8);
        assert_eq!(
            replayed.state,
            json!({
                "version": 3,
                "sessionId": "s",
                "customTitle": "T",
                "requests": [{"requestId": "r1", "response": [{"value": "A"}, {"value": "c"}]}]
            })
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_later_initial_entry_replaces_the_state_and_bad_lines_are_counted() {
        let mut bytes = log(&[
            json!({"kind": 0, "v": {"requests": [1]}}),
            json!({"kind": 1, "k": ["missing", "deep"], "v": 1}),
            json!({"kind": 9, "k": []}),
        ]);
        bytes.extend_from_slice(b"{not json\n\n");
        bytes.extend(log(&[json!({"kind": 0, "v": {"requests": []}})]));
        let replayed = replay(&bytes).expect("replay");
        assert_eq!(replayed.state, json!({"requests": []}));
        assert_eq!(replayed.entries, 5);
        assert_eq!(replayed.rejected, 3);
    }

    /// A `set` far past an array's end (an index the log, not VS Code,
    /// holds) is rejected, not grown to: growing an array to an index of a
    /// trillion would ask for terabytes (SEC-681). An assignment just past the
    /// end still grows the array.
    #[test]
    #[serial_test::parallel(env)]
    fn a_set_far_past_an_arrays_end_is_rejected() {
        let bytes = log(&[
            json!({"kind": 0, "v": {"requests": [1]}}),
            json!({"kind": 1, "k": ["requests", 1_000_000_000_000_u64], "v": 2}),
            json!({"kind": 1, "k": ["requests", u64::MAX], "v": 2}),
            json!({"kind": 1, "k": ["requests", 3], "v": 4}),
        ]);
        let replayed = replay(&bytes).expect("replay");
        assert_eq!(replayed.state, json!({"requests": [1, null, null, 4]}));
        assert_eq!(replayed.rejected, 2);
    }

    /// A log line costlier to parse than a session watcher allows a line is
    /// rejected unparsed (SEC-681), and the lines around it apply.
    #[test]
    #[serial_test::parallel(env)]
    fn a_costly_log_line_is_rejected_unparsed() {
        let mut bytes = log(&[json!({"kind": 0, "v": {"requests": []}})]);
        // About 1 GiB to parse, by the parse-cost estimate: rejected.
        let dense = format!(
            "{{\"kind\":1,\"k\":[\"x\"],\"v\":[{}0]}}\n",
            "0,".repeat(8_000_000)
        );
        bytes.extend_from_slice(dense.as_bytes());
        bytes.extend(log(&[json!({"kind": 1, "k": ["customTitle"], "v": "T"})]));
        let replayed = replay(&bytes).expect("replay");
        assert_eq!(replayed.state, json!({"requests": [], "customTitle": "T"}));
        assert_eq!(replayed.rejected, 1);
    }

    /// Small lines that each assign far past an array's end cannot build a
    /// state larger than the replay's parse budget (SEC-681): the elements
    /// a `set` adds are charged to it, and the assignments past it are
    /// rejected, as every line past the budget is. Uncharged, these 20,000
    /// lines of 40-odd bytes (under 1 MB) would grow the array to 20.5
    /// million elements, 656 MB of state: some 700 times the log.
    #[test]
    #[serial_test::parallel(env)]
    fn array_growth_from_small_lines_is_charged_to_the_budget() {
        let lines = 20_000_usize;
        let gap = 1024_usize;
        let mut bytes = log(&[
            json!({"kind": 0, "v": {"requests": []}}),
            json!({"kind": 1, "k": ["customTitle"], "v": "T"}),
        ]);
        for step in 0..lines {
            let index = step * (gap + 1) + gap;
            bytes.extend_from_slice(
                format!("{{\"kind\":1,\"k\":[\"requests\",{index}],\"v\":1}}\n").as_bytes(),
            );
        }
        let replayed = replay(&bytes).expect("replay");
        let held = replayed.state["requests"].as_array().map_or(0, Vec::len);
        let budget = JsonlFramingLimits::SESSION_WATCHERS.max_parse_bytes;
        let element = std::mem::size_of::<Value>() as u64;
        assert!(
            (held as u64) * element <= budget,
            "the replay held {held} array elements, over the {budget}-byte budget"
        );
        assert!(replayed.rejected > 0, "no assignment was refused");
        assert!(
            held > 0,
            "the assignments within the budget were not applied"
        );
        assert_eq!(
            replayed.state["customTitle"],
            json!("T"),
            "the lines before were lost"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_log_without_an_initial_entry_has_no_state() {
        assert_eq!(replay(b"\n \n"), Err(ReplayError::Empty));
        let bytes = log(&[json!({"kind": 1, "k": ["a"], "v": 1})]);
        assert_eq!(replay(&bytes), Err(ReplayError::NoInitialEntry));
    }
}
