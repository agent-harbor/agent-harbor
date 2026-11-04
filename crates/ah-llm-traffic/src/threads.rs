// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Threads and lanes (`specs/LLM-Traffic-Visualizer.md` § "Threads and
//! lanes").
//!
//! Each inference exchange belongs to a conversation thread, keyed by its API,
//! its system prompt and its first user message: every turn of a conversation
//! resends the same prefix, and a sub-agent starts from a different one. This
//! is the grouping claude-trace uses
//! (<https://github.com/badlogic/lemmy/tree/main/apps/claude-trace>). Threads
//! are then laid out in lanes the way a git graph lays out branches: lane 0 is
//! the main thread, and every other thread takes the lowest lane that is free
//! over its span, from its fork to its join.

use std::collections::HashMap;

use crate::model::{ApiKind, ThreadKind, TrafficThread};

/// Id of the thread that holds every non-inference exchange.
pub const OTHER_THREAD_ID: &str = "other";
/// Id of the thread of body-less, session-tied `LlmRequest`s.
pub const SESSION_THREAD_ID: &str = "t-session";
/// Id of the thread of body-less auxiliary `LlmRequest`s.
pub const AUXILIARY_THREAD_ID: &str = "t-auxiliary";

/// What an exchange's thread is decided by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThreadKey {
    /// Not an inference call.
    #[default]
    Other,
    /// No body, and its `LlmRequest` says it is part of the main conversation.
    SessionTied,
    /// No body, and its `LlmRequest` says it is an auxiliary call.
    Auxiliary,
    /// The hash of its API, system prompt and first user message.
    Keyed(u64),
}

/// What the layout needs from one exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadInput {
    /// The exchange id.
    pub id: String,
    /// Its order of appearance.
    pub seq: u32,
    /// Start, Unix milliseconds.
    pub start_ms: u64,
    /// End, Unix milliseconds (the start when unknown).
    pub end_ms: u64,
    /// Its thread key.
    pub key: ThreadKey,
    /// Its first user message, [normalized](normalize_text).
    pub first_user_text: String,
    /// Tool calls its response made that can launch a sub-agent: the call id
    /// and the normalized texts of its prompt-like inputs.
    pub launches: Vec<(String, Vec<String>)>,
    /// Call ids of the tool results its request carried.
    pub result_ids: Vec<String>,
    /// The provider response id.
    pub response_id: Option<String>,
    /// OpenAI Responses `previous_response_id`.
    pub previous_response_id: Option<String>,
    /// Whether its response called a tool.
    pub has_tool_calls: bool,
}

/// FNV-1a, 64 bit (<http://www.isthe.com/chongo/tech/comp/fnv/>): stable
/// across processes and platforms, so a thread id in a bookmarked URL means
/// the same thread tomorrow.
fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// A stable 64-bit hash of `bytes` (FNV-1a).
pub fn stable_hash(bytes: &[u8]) -> u64 {
    fnv1a(bytes, FNV_OFFSET)
}

/// Remove the spans that change between turns of one conversation
/// (`<system-reminder>` blocks, ISO timestamps) and collapse whitespace.
pub fn normalize_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        match rest[start..].find(CLOSE) {
            Some(end) => rest = &rest[start + end + CLOSE.len()..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    let masked = mask_timestamps(&out);
    masked.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Replace every `YYYY-MM-DDTHH:MM` (and what follows of an ISO 8601 time)
/// with a placeholder.
fn mask_timestamps(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    let digits = |range: std::ops::Range<usize>| -> bool {
        range.end <= bytes.len() && bytes[range].iter().all(u8::is_ascii_digit)
    };
    while index < bytes.len() {
        let is_stamp = digits(index..index + 4)
            && bytes.get(index + 4) == Some(&b'-')
            && digits(index + 5..index + 7)
            && bytes.get(index + 7) == Some(&b'-')
            && digits(index + 8..index + 10)
            && matches!(bytes.get(index + 10), Some(b'T' | b' '))
            && digits(index + 11..index + 13)
            && bytes.get(index + 13) == Some(&b':');
        if is_stamp {
            let mut end = index + 14;
            while end < bytes.len()
                && (bytes[end].is_ascii_digit()
                    || matches!(bytes[end], b':' | b'.' | b'Z' | b'+' | b'-'))
            {
                end += 1;
            }
            out.push_str("<time>");
            index = end;
        } else {
            let ch = text[index..].chars().next().expect("index is on a char boundary");
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    out
}

/// The thread key of a request.
pub fn thread_key(api: ApiKind, system_text: &str, first_user_text: &str) -> u64 {
    let mut hash = fnv1a(api.as_str().as_bytes(), FNV_OFFSET);
    hash = fnv1a(&[0], hash);
    hash = fnv1a(normalize_text(system_text).as_bytes(), hash);
    hash = fnv1a(&[0], hash);
    fnv1a(normalize_text(first_user_text).as_bytes(), hash)
}

fn key_thread_id(key: ThreadKey) -> String {
    match key {
        ThreadKey::Other => OTHER_THREAD_ID.to_string(),
        ThreadKey::SessionTied => SESSION_THREAD_ID.to_string(),
        ThreadKey::Auxiliary => AUXILIARY_THREAD_ID.to_string(),
        ThreadKey::Keyed(hash) => format!("t-{hash:016x}"),
    }
}

/// Lay out `inputs` (in order of appearance): the threads, and the thread id
/// of each input.
pub fn compute(inputs: &[ThreadInput]) -> (Vec<TrafficThread>, Vec<String>) {
    // 1. Thread of each exchange. A Responses request that continues an
    //    earlier response joins that response's thread.
    let mut ids: Vec<String> = Vec::with_capacity(inputs.len());
    let mut thread_of_response: HashMap<&str, String> = HashMap::new();
    for input in inputs {
        let id = input
            .previous_response_id
            .as_deref()
            .and_then(|previous| thread_of_response.get(previous).cloned())
            .unwrap_or_else(|| key_thread_id(input.key));
        if let Some(response) = input.response_id.as_deref() {
            thread_of_response.insert(response, id.clone());
        }
        ids.push(id);
    }

    // 2. Members of each thread, threads in order of first appearance.
    let mut order: Vec<String> = Vec::new();
    let mut members: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, id) in ids.iter().enumerate() {
        members
            .entry(id.clone())
            .or_insert_with(|| {
                order.push(id.clone());
                Vec::new()
            })
            .push(index);
    }
    // Threads ordered by their first start, then first appearance.
    let first_start = |id: &String| {
        members[id]
            .iter()
            .map(|index| (inputs[*index].start_ms, inputs[*index].seq))
            .min()
            .unwrap_or_default()
    };
    order.sort_by_key(first_start);

    // 3. The main thread: most exchanges, ties to the earliest; never the
    //    `other` thread unless nothing else exists (then no main at all).
    let main = order
        .iter()
        .filter(|id| id.as_str() != OTHER_THREAD_ID)
        .max_by(|a, b| {
            members[*a]
                .len()
                .cmp(&members[*b].len())
                .then_with(|| first_start(b).cmp(&first_start(a)))
        })
        .cloned();

    // 4. Kinds and labels.
    let mut threads: Vec<TrafficThread> = Vec::with_capacity(order.len());
    let (mut subagents, mut auxiliaries) = (0, 0);
    for id in &order {
        let indices = &members[id];
        let (kind, label) = if Some(id) == main.as_ref() {
            (ThreadKind::Main, "main".to_string())
        } else if id == OTHER_THREAD_ID {
            (ThreadKind::Other, "other".to_string())
        } else if indices.len() > 1 || indices.iter().any(|index| inputs[*index].has_tool_calls) {
            subagents += 1;
            (ThreadKind::Subagent, format!("sub-agent {subagents}"))
        } else {
            auxiliaries += 1;
            (ThreadKind::Auxiliary, format!("aux {auxiliaries}"))
        };
        let seqs = indices.iter().map(|index| inputs[*index].seq);
        threads.push(TrafficThread {
            id: id.clone(),
            label,
            kind,
            lane: 0,
            first_seq: seqs.clone().min().unwrap_or(0),
            last_seq: seqs.max().unwrap_or(0),
            exchange_count: indices.len() as u32,
            fork_from: None,
            join_at: None,
            fork_exact: false,
        });
    }

    // 5. Fork and join of every thread but the main and `other` ones.
    let main_members: Vec<usize> = main.as_ref().map(|id| members[id].clone()).unwrap_or_default();
    for thread in threads.iter_mut() {
        if matches!(thread.kind, ThreadKind::Main | ThreadKind::Other) {
            continue;
        }
        let indices = &members[&thread.id];
        let first = indices
            .iter()
            .copied()
            .min_by_key(|index| (inputs[*index].start_ms, inputs[*index].seq))
            .expect("a thread has members");
        let last_end = indices.iter().map(|index| inputs[*index].end_ms).max().unwrap_or(0);
        let last_seq = thread.last_seq;

        // Exact: a tool call whose prompt is this thread's first message.
        let wanted = &inputs[first].first_user_text;
        let launcher = (!wanted.is_empty())
            .then(|| {
                inputs
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| ids[*index] != thread.id)
                    .filter_map(|(index, input)| {
                        input
                            .launches
                            .iter()
                            .find(|(_, texts)| texts.iter().any(|text| text == wanted))
                            .map(|(call, _)| (index, call.clone()))
                    })
                    .max_by_key(|(index, _)| inputs[*index].seq)
            })
            .flatten();
        if let Some((fork, call)) = launcher {
            thread.fork_from = Some(inputs[fork].id.clone());
            thread.join_at = inputs
                .iter()
                .filter(|input| input.result_ids.contains(&call))
                .min_by_key(|input| (input.start_ms, input.seq))
                .map(|input| input.id.clone());
            thread.fork_exact = true;
            continue;
        }

        // Temporal, against the main thread.
        let start = inputs[first].start_ms;
        thread.fork_from = main_members
            .iter()
            .filter(|index| inputs[**index].end_ms <= start)
            .max_by_key(|index| (inputs[**index].end_ms, inputs[**index].seq))
            .or_else(|| {
                main_members
                    .iter()
                    .filter(|index| inputs[**index].start_ms <= start)
                    .max_by_key(|index| (inputs[**index].start_ms, inputs[**index].seq))
            })
            .map(|index| inputs[*index].id.clone());
        thread.join_at = main_members
            .iter()
            .filter(|index| inputs[**index].start_ms >= last_end && inputs[**index].seq > last_seq)
            .min_by_key(|index| (inputs[**index].start_ms, inputs[**index].seq))
            .map(|index| inputs[*index].id.clone());
    }

    // 5b. A thread a tool call launched is a sub-agent even when it made one
    //     call and no tool calls of its own; number the labels again.
    let (mut subagents, mut auxiliaries) = (0, 0);
    for thread in threads.iter_mut() {
        if thread.kind == ThreadKind::Auxiliary && thread.fork_exact {
            thread.kind = ThreadKind::Subagent;
        }
        match thread.kind {
            ThreadKind::Subagent => {
                subagents += 1;
                thread.label = format!("sub-agent {subagents}");
            }
            ThreadKind::Auxiliary => {
                auxiliaries += 1;
                thread.label = format!("aux {auxiliaries}");
            }
            ThreadKind::Main | ThreadKind::Other => {}
        }
    }

    // 6. Lanes.
    let position: HashMap<&str, usize> = inputs
        .iter()
        .enumerate()
        .map(|(index, input)| (input.id.as_str(), index))
        .collect();
    let mut lane_ends: Vec<u64> = Vec::new(); // lane_ends[i] is lane i + 1
    for thread in threads.iter_mut() {
        match thread.kind {
            ThreadKind::Main => thread.lane = 0,
            ThreadKind::Other => {}
            _ => {
                let indices = &members[&thread.id];
                let span_start = thread
                    .fork_from
                    .as_deref()
                    .and_then(|id| position.get(id))
                    .map(|index| inputs[*index].end_ms)
                    .unwrap_or_else(|| {
                        indices.iter().map(|index| inputs[*index].start_ms).min().unwrap_or(0)
                    });
                let span_end = thread
                    .join_at
                    .as_deref()
                    .and_then(|id| position.get(id))
                    .map(|index| inputs[*index].start_ms)
                    .unwrap_or_else(|| {
                        indices.iter().map(|index| inputs[*index].end_ms).max().unwrap_or(0)
                    });
                let span_start = span_start.min(span_end);
                let free = lane_ends.iter().position(|end| *end < span_start);
                let lane = match free {
                    Some(lane) => {
                        lane_ends[lane] = span_end;
                        lane
                    }
                    None => {
                        lane_ends.push(span_end);
                        lane_ends.len() - 1
                    }
                };
                thread.lane = lane as u32 + 1;
            }
        }
    }
    let other_lane = lane_ends.len() as u32 + 1;
    for thread in threads.iter_mut().filter(|thread| thread.kind == ThreadKind::Other) {
        thread.lane = other_lane;
    }
    (threads, ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(id: &str, seq: u32, start: u64, end: u64, key: u64) -> ThreadInput {
        ThreadInput {
            id: id.to_string(),
            seq,
            start_ms: start,
            end_ms: end,
            key: ThreadKey::Keyed(key),
            ..ThreadInput::default()
        }
    }

    #[test]
    fn normalization_masks_reminders_and_timestamps() {
        let a = normalize_text(
            "<system-reminder>cwd /a</system-reminder>Fix  it at 2026-11-04T10:00:01Z",
        );
        let b = normalize_text("Fix it\nat 2026-11-05T11:22:33.456+02:00");
        assert_eq!(a, b);
        assert_eq!(a, "Fix it at <time>");
        assert_eq!(
            thread_key(ApiKind::AnthropicMessages, "sys", &a),
            thread_key(
                ApiKind::AnthropicMessages,
                "sys",
                "Fix it at 2026-01-01T00:00"
            )
        );
        assert_ne!(
            thread_key(ApiKind::AnthropicMessages, "sys", "x"),
            thread_key(ApiKind::OpenaiChat, "sys", "x")
        );
    }

    #[test]
    fn temporal_fork_and_join_and_lane_reuse() {
        // main: m1 [0,10] m2 [30,40] m3 [60,70] m4 [90,100]
        // a: [12,25]  (between m1 and m2) -> lane 1
        // b: [13,20]  (concurrent with a) -> lane 2
        // c: [42,55]  (after a and b joined) -> reuses lane 1
        let inputs = vec![
            input("m1", 1, 0, 10, 1),
            input("a1", 2, 12, 18, 2),
            input("b1", 3, 13, 20, 3),
            input("a2", 4, 19, 25, 2),
            input("m2", 5, 30, 40, 1),
            input("c1", 6, 42, 55, 4),
            input("m3", 7, 60, 70, 1),
            input("m4", 8, 90, 100, 1),
        ];
        let (threads, ids) = compute(&inputs);
        assert_eq!(ids[0], ids[4]);
        let by_label: HashMap<_, _> =
            threads.iter().map(|t| (t.label.clone(), t.clone())).collect();
        let main = &by_label["main"];
        assert_eq!((main.lane, main.exchange_count), (0, 4));
        let a = &by_label["sub-agent 1"];
        assert_eq!(
            (a.lane, a.fork_from.as_deref(), a.join_at.as_deref()),
            (1, Some("m1"), Some("m2"))
        );
        assert!(!a.fork_exact);
        let b = &by_label["aux 1"];
        assert_eq!(b.lane, 2);
        let c = &by_label["aux 2"];
        assert_eq!(
            (c.lane, c.fork_from.as_deref(), c.join_at.as_deref()),
            (1, Some("m2"), Some("m3"))
        );
    }

    #[test]
    fn exact_fork_follows_the_launching_tool_call_and_its_result() {
        let mut m1 = input("m1", 1, 0, 10, 1);
        m1.launches = vec![("toolu_9".to_string(), vec!["find the bug".to_string()])];
        m1.has_tool_calls = true;
        let mut s1 = input("s1", 2, 11, 20, 2);
        s1.first_user_text = "find the bug".to_string();
        // A main-thread exchange in between that does not carry the result.
        let m2 = input("m2", 3, 12, 15, 1);
        let mut m3 = input("m3", 4, 21, 30, 1);
        m3.result_ids = vec!["toolu_9".to_string()];
        let (threads, _) = compute(&[m1, s1, m2, m3]);
        let sub = threads.iter().find(|t| t.id == format!("t-{:016x}", 2)).expect("sub thread");
        assert!(sub.fork_exact);
        assert_eq!(sub.fork_from.as_deref(), Some("m1"));
        assert_eq!(sub.join_at.as_deref(), Some("m3"));
    }

    #[test]
    fn previous_response_id_joins_the_earlier_thread_and_other_gets_the_last_lane() {
        let mut r1 = input("r1", 1, 0, 5, 1);
        r1.response_id = Some("resp_1".to_string());
        let mut r2 = input("r2", 2, 6, 9, 99);
        r2.previous_response_id = Some("resp_1".to_string());
        let mut telemetry = input("x", 3, 1, 2, 0);
        telemetry.key = ThreadKey::Other;
        let (threads, ids) = compute(&[r1, r2, telemetry]);
        assert_eq!(ids[0], ids[1]);
        assert_eq!(ids[2], OTHER_THREAD_ID);
        let other = threads.iter().find(|t| t.kind == ThreadKind::Other).expect("other");
        assert_eq!(other.lane, 1);
        assert_eq!(
            threads.iter().filter(|t| t.kind == ThreadKind::Main).count(),
            1
        );
    }
}
