// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Observing compactions: what the agent reports, paired into records.
//!
//! An agent reports a compaction through:
//!
//! - **hooks** ([`super::launch`]): the observer hook appends each payload, with
//!   the time the hook ran, to the observer log, which [`HookLogTailer`] reads
//!   into [`CompactionSignal`]s ([`signal_from_hook_payload`]). Claude Code and
//!   Codex report the start (`PreCompact`, with `trigger`, and for Claude Code
//!   `custom_instructions`) and the end (`PostCompact`). Gemini CLI reports
//!   only a start (`PreCompress`, with `trigger`) — and fires it before every
//!   automatic compression CHECK, most of which compress nothing;
//! - **the screen**, for Gemini CLI's end: its TUI prints "Chat history
//!   compressed from X to Y tokens." after a `/compress` and "Context
//!   compressed from X% to Y%." after an automatic compression
//!   (`packages/cli/src/ui/components/messages/CompressionMessage.tsx` and
//!   `packages/cli/src/ui/hooks/useGeminiStream.ts` in the Gemini CLI source).
//!   [`ScreenSignalScanner`] finds them in the session's terminal output.
//!
//! [`CompactionObserver`] pairs each end with the start before it. A start
//! with no end before the next start is dropped: it is a compression check
//! that found nothing to do. Each pair becomes a [`CompactionRecord`] with the
//! trigger, the instructions the compaction carried, and its start and end;
//! [`attach_context_tokens`] adds the context tokens before and after from the
//! typed usage of the session's provider requests (EP14).

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use ah_domain_types::TokenUsage;
use ah_domain_types::compaction::{CompactionRecord, CompactionTrigger};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;

use super::capability::{CompactionCapability, CompactionProvider};

/// One thing an agent reported about a compaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactionSignal {
    /// A compaction is starting (or, for Gemini CLI's `auto`, being checked
    /// for).
    Started {
        /// When the agent reported it.
        at: DateTime<Utc>,
        /// Who started it.
        trigger: CompactionTrigger,
        /// The instructions the agent says it was given (Claude Code's
        /// `custom_instructions`).
        instructions: Option<String>,
    },
    /// A compaction completed.
    Ended {
        /// When the agent reported it.
        at: DateTime<Utc>,
        /// Who started it, when the end says.
        trigger: Option<CompactionTrigger>,
        /// The summary, when the end carries it (Claude Code's
        /// `compact_summary`).
        summary: Option<String>,
    },
}

impl CompactionSignal {
    /// When it was reported.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Self::Started { at, .. } | Self::Ended { at, .. } => *at,
        }
    }
}

/// The signal a hook payload carries, if it is a compaction hook.
///
/// `observed_at` is used unless the payload says when it ran (Gemini CLI's
/// `timestamp`).
pub fn signal_from_hook_payload(
    payload: &Value,
    observed_at: DateTime<Utc>,
) -> Option<CompactionSignal> {
    let at = payload
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|ts| ts.with_timezone(&Utc))
        .unwrap_or(observed_at);
    let trigger = payload
        .get("trigger")
        .and_then(Value::as_str)
        .and_then(CompactionTrigger::parse);
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    match payload.get("hook_event_name").and_then(Value::as_str)? {
        "PreCompact" | "PreCompress" => Some(CompactionSignal::Started {
            at,
            trigger: trigger?,
            instructions: text("custom_instructions"),
        }),
        "PostCompact" => Some(CompactionSignal::Ended {
            at,
            trigger,
            summary: text("compact_summary"),
        }),
        _ => None,
    }
}

/// Parse one observer-log line: `<RFC 3339 time>\t<hook payload JSON>`, as
/// [`super::launch::hook_command`] writes it. A time the shell's `date` could
/// not produce (a `date` without `%N`) falls back to `observed_at`.
pub fn signal_from_hook_line(line: &str, observed_at: DateTime<Utc>) -> Option<CompactionSignal> {
    let (stamp, json) = match line.split_once('\t') {
        Some((stamp, json)) => (Some(stamp), json),
        None => (None, line),
    };
    let at = stamp
        .and_then(|stamp| DateTime::parse_from_rfc3339(stamp.trim()).ok())
        .map(|stamp| stamp.with_timezone(&Utc))
        .unwrap_or(observed_at);
    let payload: Value = serde_json::from_str(json.trim()).ok()?;
    signal_from_hook_payload(&payload, at)
}

/// Reads the observer log as hooks append to it.
#[derive(Debug)]
pub struct HookLogTailer {
    path: PathBuf,
    offset: u64,
    partial: String,
}

impl HookLogTailer {
    /// Tail `path` from its start. A log that does not exist yet reads as
    /// empty until it does.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            offset: 0,
            partial: String::new(),
        }
    }

    /// The log.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The compaction signals in the lines appended since the last poll. A
    /// line still being written is kept for the next poll; a line that is not
    /// a compaction hook payload is skipped.
    pub fn poll(&mut self) -> std::io::Result<Vec<CompactionSignal>> {
        let mut file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&bytes));
        let observed_at = Utc::now();
        let mut signals = Vec::new();
        while let Some(newline) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=newline).collect();
            if let Some(signal) = signal_from_hook_line(&line, observed_at) {
                signals.push(signal);
            }
        }
        Ok(signals)
    }
}

static ANSI_SEQUENCE: LazyLock<Regex> = LazyLock::new(|| {
    // CSI, OSC (BEL- or ST-terminated) and two-byte escapes.
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]")
        .expect("valid ANSI regex")
});

static GEMINI_COMPRESSION_NOTICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?P<manual>Chat history compressed from \d+ to \d+ tokens\.)|(?P<auto>Context compressed from \d+% to \d+%\.)",
    )
    .expect("valid notice regex")
});

/// How much already-scanned text is kept, so a notice split across two
/// chunks of output is still found.
const SCREEN_CARRY_CHARS: usize = 256;

/// Finds Gemini CLI's compression notices in its terminal output.
///
/// Fed the raw output incrementally ([`Self::feed`]); escape sequences are
/// removed and whitespace runs collapsed, so colour codes and wrapping do not
/// split a notice. Each notice is reported once. Gemini CLI prints these as
/// static history items, which its renderer writes exactly once.
#[derive(Debug, Default)]
pub struct ScreenSignalScanner {
    carry: String,
}

impl ScreenSignalScanner {
    /// A scanner that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// The compaction ends in `bytes`, the next chunk of terminal output.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<CompactionSignal> {
        let text = String::from_utf8_lossy(bytes);
        let text = ANSI_SEQUENCE.replace_all(&text, " ");
        let mut cleaned = String::with_capacity(text.len());
        for c in text.chars() {
            let c = if c.is_control() { ' ' } else { c };
            if c == ' ' && cleaned.ends_with(' ') {
                continue;
            }
            cleaned.push(c);
        }
        if self.carry.ends_with(' ') && cleaned.starts_with(' ') {
            cleaned.remove(0);
        }
        self.carry.push_str(&cleaned);

        let at = Utc::now();
        let mut signals = Vec::new();
        let mut consumed = 0;
        for capture in GEMINI_COMPRESSION_NOTICE.captures_iter(&self.carry) {
            let trigger = if capture.name("manual").is_some() {
                CompactionTrigger::Manual
            } else {
                CompactionTrigger::Auto
            };
            signals.push(CompactionSignal::Ended {
                at,
                trigger: Some(trigger),
                summary: None,
            });
            consumed = capture.get(0).map(|m| m.end()).unwrap_or(consumed);
        }
        // Drop what a notice consumed, and keep only a bounded tail.
        let mut keep_from = consumed;
        let tail_start = self.carry.len().saturating_sub(SCREEN_CARRY_CHARS);
        keep_from = keep_from.max(tail_start);
        while !self.carry.is_char_boundary(keep_from) {
            keep_from += 1;
        }
        self.carry.drain(..keep_from);
        signals
    }
}

/// Pairs an agent's compaction signals into records.
#[derive(Debug, Clone)]
pub struct CompactionObserver {
    agent: String,
    launch_instructions: Option<String>,
    remote: bool,
    pending: Option<(DateTime<Utc>, CompactionTrigger, Option<String>)>,
}

impl CompactionObserver {
    /// An observer for a session with `capability`, launched with
    /// `launch_instructions` (kept only where the capability carries
    /// instructions at launch: Codex's `compact_prompt` on a local-compaction
    /// provider, which applies to every compaction, manual or automatic).
    pub fn new(capability: &CompactionCapability, launch_instructions: Option<String>) -> Self {
        Self {
            agent: capability.agent.clone(),
            launch_instructions: launch_instructions
                .filter(|_| capability.instructions_at_launch()),
            remote: capability.provider == CompactionProvider::ResponsesRemoteCompaction,
            pending: None,
        }
    }

    /// Take one signal; returns the record it completes, if any.
    pub fn observe(&mut self, signal: CompactionSignal) -> Option<CompactionRecord> {
        match signal {
            CompactionSignal::Started {
                at,
                trigger,
                instructions,
            } => {
                // A start not followed by an end is a check that compacted
                // nothing; the newer start replaces it.
                self.pending = Some((at, trigger, instructions));
                None
            }
            CompactionSignal::Ended { at, trigger, .. } => {
                let (started_at, start_trigger, reported) = match self.pending.take() {
                    Some((started_at, start_trigger, reported)) => {
                        (started_at, Some(start_trigger), reported)
                    }
                    None => (at, None, None),
                };
                // The start's trigger is the hook's word for it; an end
                // without a start (an observer attached mid-compaction) uses
                // its own, and an end that says nothing is a requested one.
                let trigger = start_trigger.or(trigger).unwrap_or(CompactionTrigger::Manual);
                Some(CompactionRecord {
                    agent: self.agent.clone(),
                    trigger,
                    instructions: reported.or_else(|| self.launch_instructions.clone()),
                    started_at,
                    ended_at: at,
                    context_tokens_before: None,
                    context_tokens_after: None,
                    remote: self.remote,
                })
            }
        }
    }

    /// Take signals in the order they happened; returns the records they
    /// complete.
    pub fn observe_all(&mut self, mut signals: Vec<CompactionSignal>) -> Vec<CompactionRecord> {
        signals.sort_by_key(CompactionSignal::at);
        signals.into_iter().filter_map(|signal| self.observe(signal)).collect()
    }
}

/// A provider request the session made, with the typed usage the proxy
/// recorded for it (EP14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedRequest {
    /// When the request was sent.
    pub started_at: DateTime<Utc>,
    /// Its usage.
    pub usage: TokenUsage,
    /// The request is one of a compaction's own (its summarisation, Gemini
    /// CLI's verification pass, a remote compaction), by
    /// [`is_compaction_request`].
    pub compaction: bool,
}

/// Claude Code's summarisation prompt, the last user message of its
/// compaction request (Claude Code 2.1.272; no source clone, read off its
/// requests).
const CLAUDE_SUMMARY_PROMPT: &str =
    "Your task is to create a detailed summary of the conversation so far";
/// Codex's default `compact_prompt` (`codex-rs/prompts/templates/compact/prompt.md`).
const CODEX_SUMMARY_PROMPT: &str = "You are performing a CONTEXT CHECKPOINT COMPACTION";
/// Gemini CLI's compression system prompt
/// (`packages/core/src/prompts/snippets.ts`, `getCompressionPrompt`).
const GEMINI_COMPRESSION_PROMPT: &str =
    "responsible for distilling chat history into a structured XML <state_snapshot>";

/// Every text of the request's system prompt, whatever its dialect:
/// Anthropic `system`, Gemini `systemInstruction`, Responses `instructions`,
/// Chat `system`-role messages.
fn system_texts(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut texts = |value: &Value| collect_texts(value, &mut out);
    if let Some(system) = body.get("system") {
        texts(system);
    }
    if let Some(system) = body.get("systemInstruction").or_else(|| body.get("system_instruction")) {
        texts(system);
    }
    if let Some(instructions) = body.get("instructions") {
        texts(instructions);
    }
    for message in body.get("messages").and_then(Value::as_array).into_iter().flatten() {
        if message.get("role").and_then(Value::as_str) == Some("system") {
            if let Some(content) = message.get("content") {
                texts(content);
            }
        }
    }
    out
}

/// The texts of the request's last user message (Anthropic/Chat `messages`,
/// Responses `input`, Gemini `contents`).
fn last_user_texts(body: &Value) -> Vec<String> {
    let items = body
        .get("messages")
        .or_else(|| body.get("input"))
        .or_else(|| body.get("contents"))
        .and_then(Value::as_array);
    let last_user = items.into_iter().flatten().rev().find(|item| {
        item.get("role").and_then(Value::as_str) == Some("user")
            && item.get("type").and_then(Value::as_str).is_none_or(|kind| kind == "message")
    });
    let mut out = Vec::new();
    if let Some(item) = last_user {
        if let Some(content) = item.get("content").or_else(|| item.get("parts")) {
            collect_texts(content, &mut out);
        }
    }
    out
}

fn collect_texts(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| collect_texts(item, out)),
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                out.push(text.clone());
            } else if let Some(parts) = map.get("parts") {
                collect_texts(parts, out);
            }
        }
        _ => {}
    }
}

/// Whether a provider request is one of a compaction's own rather than a
/// turn: what [`attach_context_tokens`] leaves out on both sides.
///
/// Recognised by the agents' own summarisation prompts — Claude Code's in
/// its last user message, Gemini CLI's compression system prompt, Codex's
/// default `compact_prompt` or the one it was launched with
/// (`launch_instructions`) as its last user message — and, for Codex, a
/// remote compaction (a `compaction_trigger` input item, or the
/// `/responses/compact` endpoint `path` names).
pub fn is_compaction_request(
    agent: &ah_core::AgentType,
    path: Option<&str>,
    body: &Value,
    launch_instructions: Option<&str>,
) -> bool {
    use ah_core::AgentType;
    match agent {
        AgentType::ClaudeCode => {
            last_user_texts(body).iter().any(|text| text.contains(CLAUDE_SUMMARY_PROMPT))
        }
        AgentType::Gemini | AgentType::Qwen => {
            system_texts(body).iter().any(|text| text.contains(GEMINI_COMPRESSION_PROMPT))
        }
        AgentType::Codex => {
            let remote = path.is_some_and(|path| {
                path.split('?')
                    .next()
                    .unwrap_or(path)
                    .trim_end_matches('/')
                    .ends_with("/responses/compact")
            }) || body.get("input").and_then(Value::as_array).is_some_and(|items| {
                items.iter().any(|item| {
                    item.get("type").and_then(Value::as_str) == Some("compaction_trigger")
                })
            });
            remote
                || last_user_texts(body).iter().any(|text| {
                    let text = text.trim();
                    text.starts_with(CODEX_SUMMARY_PROMPT)
                        || launch_instructions.is_some_and(|prompt| text == prompt.trim())
                })
        }
        _ => false,
    }
}

/// The context a request carried: every prompt token, uncached, read from
/// the cache or written to it (`ah_llm_cost::UsageBreakdown::prompt`).
pub fn context_tokens(usage: &TokenUsage) -> u64 {
    ah_llm_cost::UsageBreakdown::from_usage(usage).prompt()
}

/// Fill `record`'s context tokens from the session's requests: before is the
/// last turn request sent before the compaction started, after is the first
/// turn request sent after it started. The compaction's own requests
/// ([`ObservedRequest::compaction`]) count as neither.
///
/// "After it started", not "after it ended": every surveyed agent holds its
/// conversation while it compacts, so the first turn request once a
/// compaction began carries its result — and an end reported off the screen
/// (Gemini CLI's notice) is drawn after that request is already on its way.
/// Left `None` where there is no such request — the agent has not made its
/// next request yet, or the requests were not observed.
pub fn attach_context_tokens(record: &mut CompactionRecord, requests: &[ObservedRequest]) {
    let turns = || requests.iter().filter(|request| !request.compaction);
    record.context_tokens_before = turns()
        .filter(|request| request.started_at < record.started_at)
        .max_by_key(|request| request.started_at)
        .map(|request| context_tokens(&request.usage));
    record.context_tokens_after = turns()
        .filter(|request| request.started_at > record.started_at)
        .min_by_key(|request| request.started_at)
        .map(|request| context_tokens(&request.usage));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_compaction::capability::compaction_capability;
    use ah_core::AgentType;
    use chrono::TimeZone;
    use serde_json::json;

    fn t(seconds: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 13, 1, 0, seconds).unwrap()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_hooks_pair_into_a_manual_record_with_instructions() {
        let capability =
            compaction_capability(&AgentType::ClaudeCode, CompactionProvider::Anthropic);
        let mut observer = CompactionObserver::new(&capability, None);
        let start = signal_from_hook_payload(
            &json!({"hook_event_name":"PreCompact","trigger":"manual","custom_instructions":"keep refs"}),
            t(1),
        )
        .unwrap();
        let end = signal_from_hook_payload(
            &json!({"hook_event_name":"PostCompact","trigger":"manual","compact_summary":"S"}),
            t(3),
        )
        .unwrap();
        assert_eq!(observer.observe(start), None);
        let record = observer.observe(end).unwrap();
        assert_eq!(record.agent, "claude_code");
        assert_eq!(record.trigger, CompactionTrigger::Manual);
        assert_eq!(record.instructions.as_deref(), Some("keep refs"));
        assert_eq!((record.started_at, record.ended_at), (t(1), t(3)));
        assert!(!record.remote);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_records_carry_launch_instructions_only_when_local() {
        let local = compaction_capability(
            &AgentType::Codex,
            CompactionProvider::ResponsesLocalCompaction,
        );
        let remote = compaction_capability(
            &AgentType::Codex,
            CompactionProvider::ResponsesRemoteCompaction,
        );
        for (capability, expected, remote_flag) in
            [(local, Some("P".to_string()), false), (remote, None, true)]
        {
            let mut observer = CompactionObserver::new(&capability, Some("P".to_string()));
            let records = observer.observe_all(vec![
                CompactionSignal::Ended {
                    at: t(2),
                    trigger: Some(CompactionTrigger::Auto),
                    summary: None,
                },
                CompactionSignal::Started {
                    at: t(1),
                    trigger: CompactionTrigger::Auto,
                    instructions: None,
                },
            ]);
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].trigger, CompactionTrigger::Auto);
            assert_eq!(records[0].instructions, expected);
            assert_eq!(records[0].remote, remote_flag);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_auto_checks_without_an_end_are_dropped() {
        let capability = compaction_capability(&AgentType::Gemini, CompactionProvider::Gemini);
        let mut observer = CompactionObserver::new(&capability, Some("ignored".to_string()));
        let records = observer.observe_all(vec![
            CompactionSignal::Started {
                at: t(1),
                trigger: CompactionTrigger::Auto,
                instructions: None,
            },
            CompactionSignal::Started {
                at: t(5),
                trigger: CompactionTrigger::Auto,
                instructions: None,
            },
            CompactionSignal::Started {
                at: t(9),
                trigger: CompactionTrigger::Auto,
                instructions: None,
            },
            CompactionSignal::Ended {
                at: t(10),
                trigger: Some(CompactionTrigger::Auto),
                summary: None,
            },
        ]);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].started_at, t(9));
        assert_eq!(records[0].instructions, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn hook_lines_take_the_hooks_own_time() {
        let line = "2026-10-13T01:00:07.250000000Z\t{\"hook_event_name\":\"PreCompact\",\"trigger\":\"auto\",\"custom_instructions\":null}\n";
        let signal = signal_from_hook_line(line, t(30)).unwrap();
        assert_eq!(
            signal,
            CompactionSignal::Started {
                at: Utc.with_ymd_and_hms(2026, 10, 13, 1, 0, 7).unwrap()
                    + chrono::Duration::milliseconds(250),
                trigger: CompactionTrigger::Auto,
                instructions: None
            }
        );
        // BSD `date` has no %N: the stamp does not parse, the read time is used.
        let line =
            "2026-10-13T01:00:07.NZ\t{\"hook_event_name\":\"PostCompact\",\"trigger\":\"auto\"}";
        assert_eq!(signal_from_hook_line(line, t(30)).unwrap().at(), t(30));
        assert_eq!(
            signal_from_hook_line("{\"hook_event_name\":\"Stop\"}", t(0)),
            None
        );
        assert_eq!(signal_from_hook_line("not json", t(0)), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tailer_reads_appended_lines_and_keeps_a_partial_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.log");
        let mut tailer = HookLogTailer::new(&path);
        assert!(
            tailer.poll().unwrap().is_empty(),
            "a missing log reads as empty"
        );
        std::fs::write(&path, "\t{\"hook_event_name\":\"PreCompact\",\"trigger\":\"manual\"}\n\t{\"hook_event_name\":\"PostC").unwrap();
        assert_eq!(tailer.poll().unwrap().len(), 1);
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"ompact\",\"trigger\":\"manual\"}\n").unwrap();
        let signals = tailer.poll().unwrap();
        assert!(matches!(
            signals.as_slice(),
            [CompactionSignal::Ended { .. }]
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn screen_scanner_finds_each_notice_once_across_chunks() {
        let mut scanner = ScreenSignalScanner::new();
        assert!(scanner.feed(b"\x1b[38;2;1;2;3m\xe2\x9c\xa6 Chat history comp").is_empty());
        let signals = scanner.feed(b"ressed from 60000\r\n to 188 tokens.\x1b[0m");
        assert!(matches!(
            signals.as_slice(),
            [CompactionSignal::Ended {
                trigger: Some(CompactionTrigger::Manual),
                ..
            }]
        ));
        assert!(scanner.feed(b" more output").is_empty(), "reported once");
        let signals =
            scanner.feed(b"\xe2\x84\xb9 Context compressed from 6% to 0%. Change threshold");
        assert!(matches!(
            signals.as_slice(),
            [CompactionSignal::Ended {
                trigger: Some(CompactionTrigger::Auto),
                ..
            }]
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn context_tokens_come_from_the_requests_around_the_compaction() {
        let usage = |input: u64, cached: Option<u64>| TokenUsage {
            input_tokens: Some(input),
            output_tokens: Some(10),
            cache_read_input_tokens: cached,
            ..TokenUsage::default()
        };
        let request = |at, usage, compaction| ObservedRequest {
            started_at: t(at),
            usage,
            compaction,
        };
        let requests = vec![
            request(1, usage(1_000, None), false),
            request(2, usage(50_000, Some(140_000)), false),
            // The compaction's own summarisation and verification requests.
            request(4, usage(190_500, None), true),
            request(5, usage(190_600, None), true),
            // The next turn, sent before the end was reported (Gemini CLI).
            request(5, usage(4_000, None), false),
            request(9, usage(4_100, None), false),
        ];
        let mut record = CompactionRecord {
            agent: "claude_code".into(),
            trigger: CompactionTrigger::Manual,
            instructions: None,
            started_at: t(3),
            ended_at: t(6),
            context_tokens_before: None,
            context_tokens_after: None,
            remote: false,
        };
        attach_context_tokens(&mut record, &requests);
        assert_eq!(
            record.context_tokens_before,
            Some(190_000),
            "Anthropic reads count as context"
        );
        assert_eq!(record.context_tokens_after, Some(4_000));
        attach_context_tokens(&mut record, &requests[..4]);
        assert_eq!(
            record.context_tokens_after, None,
            "no turn request after it yet"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn compaction_requests_are_recognised_per_agent() {
        let claude = json!({"messages": [
            {"role": "user", "content": "TURN-1"},
            {"role": "assistant", "content": "A"},
            {"role": "user", "content": [{"type": "text", "text": "x"},
                {"type": "text", "text": "Your task is to create a detailed summary of the conversation so far, ..."}]},
            {"role": "system", "content": "env"}
        ]});
        assert!(is_compaction_request(
            &AgentType::ClaudeCode,
            None,
            &claude,
            None
        ));
        // The turn after it quotes the command arguments, not the prompt.
        let after = json!({"messages": [{"role": "user", "content": "<command-args>keep refs</command-args> TURN-2"}]});
        assert!(!is_compaction_request(
            &AgentType::ClaudeCode,
            None,
            &after,
            None
        ));

        let codex = |text: &str| {
            json!({"input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "TURN-1"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}
            ]})
        };
        assert!(is_compaction_request(
            &AgentType::Codex,
            None,
            &codex("keep refs"),
            Some("keep refs")
        ));
        assert!(!is_compaction_request(
            &AgentType::Codex,
            None,
            &codex("keep refs"),
            None
        ));
        assert!(is_compaction_request(
            &AgentType::Codex,
            None,
            &codex("You are performing a CONTEXT CHECKPOINT COMPACTION. Create a handoff"),
            None
        ));
        assert!(is_compaction_request(
            &AgentType::Codex,
            None,
            &json!({"input": [{"type": "compaction_trigger"}]}),
            None
        ));
        assert!(is_compaction_request(
            &AgentType::Codex,
            Some("/v1/responses/compact"),
            &json!({"input": []}),
            None
        ));
        assert!(!is_compaction_request(
            &AgentType::Codex,
            Some("/v1/responses"),
            &codex("TURN-2"),
            Some("keep refs")
        ));

        let gemini = json!({"systemInstruction": {"parts": [{"text":
            "You are a specialized system component responsible for distilling chat history into a structured XML <state_snapshot>."}]},
            "contents": [{"role": "user", "parts": [{"text": "Generate"}]}]});
        assert!(is_compaction_request(
            &AgentType::Gemini,
            None,
            &gemini,
            None
        ));
        let gemini_chat = json!({"messages": [{"role": "system", "content":
            "You are a specialized system component responsible for distilling chat history into a structured XML <state_snapshot>."}]});
        assert!(is_compaction_request(
            &AgentType::Gemini,
            None,
            &gemini_chat,
            None
        ));
        assert!(!is_compaction_request(
            &AgentType::Gemini,
            None,
            &json!({"messages": [{"role": "system", "content": "You are an interactive CLI agent"}]}),
            None
        ));
    }
}
