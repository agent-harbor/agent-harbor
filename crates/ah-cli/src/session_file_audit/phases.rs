// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The import's provenance and index-text phases, run dry.
//!
//! `specs/Fleet-Session-Archive.md` §6: the audit dry-runs the import —
//! parse, provenance, AHR conversion and index-text extraction — and counts
//! the failures of each phase. Parsing and conversion are the converters'
//! own (`session_audit`); this module holds the other two:
//!
//! - **Provenance** (§3): what the import registers a session with. Its key
//!   is `(origin_node, agent, native_session_id)`, so a session without a
//!   native session id cannot be imported: that is this phase's failure.
//!   The rest — working directory, agent version, original timestamps, git
//!   branch and repository (`VcsInfo`), and the parent of a sub-agent
//!   transcript — is counted where it is present, so FSA3 can see which
//!   formats lack what.
//! - **Index text** (§4): the text the server's index would receive. The
//!   turns are built from the AHR timeline as §4 lists them, and their
//!   distinct words are counted with the chat-history search tokenizer
//!   (`ah_local_db::chat_history::tokenize_words`, which verifies and ranks
//!   search hits). A session with text to index that yields no word is this
//!   phase's failure.
//!
//! Only counts and flags leave this module, never text.

use ah_core::{ObservedEventKind, ObservedEventTimeline};
use std::collections::BTreeSet;

use ah_local_db::chat_history::{ChatRole, ChatTurn, tokenize_words};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::session_file_cmd::SessionFileAgent;

/// The most of one tool call's output the index text keeps (§4 "tool
/// output truncated per call"). FSA5 owns the server's final bound; the
/// dry run only needs a bound so a huge output cannot dominate it.
pub(crate) const TOOL_OUTPUT_INDEX_BYTES: usize = 4096;

/// How a format encodes a time it records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeEncoding {
    /// An RFC 3339 string (<https://www.rfc-editor.org/rfc/rfc3339>) only: a
    /// number there has no unit the format names.
    Rfc3339,
    /// Seconds since the Unix epoch, possibly fractional, or an RFC 3339
    /// string.
    EpochSeconds,
    /// Milliseconds since the Unix epoch, or an RFC 3339 string.
    EpochMillis,
}

/// Where the formats record an event's original time, and how:
///
/// - Claude Code, Codex, Qwen Code, Copilot and Gemini CLI records carry an
///   RFC 3339 `timestamp`, as do the records the audit renders from a Cursor
///   store (`ah_agents::cursor_session`);
/// - Gemini CLI's metadata line `startTime`/`lastUpdated`, Copilot's
///   `session.start` `data.startTime`;
/// - every AntiGravity step `created_at` (the transcript's, and a trajectory
///   store's rendering); Grok's `summary.json` `created_at`/`updated_at`
///   (its transcript records no time; see `session_audit`);
/// - Goose's legacy JSONL lines `created`, in epoch seconds
///   (`docs/research/Goose-Session-File-Format.md`);
/// - OpenCode's session and message documents `time.created` /
///   `time.updated`, in epoch milliseconds
///   (`ah_agents::session_watchers::opencode`).
///
/// A SQLite store's rows keep their times in columns, which discovery hands
/// over with the job ([`RecordProvenance::observe_epoch_millis`]). Cursor's
/// agent transcripts record no time at all
/// (`docs/research/Cursor-Session-File-Format.md`).
const TIMESTAMP_POINTERS: &[(&str, TimeEncoding)] = &[
    ("/timestamp", TimeEncoding::Rfc3339),
    ("/startTime", TimeEncoding::Rfc3339),
    ("/lastUpdated", TimeEncoding::Rfc3339),
    ("/data/startTime", TimeEncoding::Rfc3339),
    ("/created_at", TimeEncoding::Rfc3339),
    ("/updated_at", TimeEncoding::Rfc3339),
    ("/created", TimeEncoding::EpochSeconds),
    ("/time/created", TimeEncoding::EpochMillis),
    ("/time/updated", TimeEncoding::EpochMillis),
];

/// The time `value` records in `encoding`; `None` for anything else, and for
/// a time at or before the Unix epoch, which no session was written at (a
/// zero is an unset field).
fn recorded_time(value: &Value, encoding: TimeEncoding) -> Option<chrono::DateTime<chrono::Utc>> {
    let millis = match (value, encoding) {
        (Value::String(text), _) => {
            return chrono::DateTime::parse_from_rfc3339(text.trim())
                .ok()
                .map(|time| time.with_timezone(&chrono::Utc))
                .filter(|time| time.timestamp_millis() > 0);
        }
        (Value::Number(number), TimeEncoding::EpochMillis) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|millis| millis.is_finite())
                .map(|millis| millis.round() as i64)
        })?,
        (Value::Number(number), TimeEncoding::EpochSeconds) => number
            .as_f64()
            .filter(|seconds| seconds.is_finite())
            .map(|seconds| (seconds * 1000.0).round() as i64)?,
        _ => return None,
    };
    epoch_millis_time(millis)
}

/// `millis` since the Unix epoch, when after it and representable.
fn epoch_millis_time(millis: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    (millis > 0).then(|| chrono::DateTime::from_timestamp_millis(millis)).flatten()
}

/// Where the formats record the git branch: Claude Code `gitBranch`, Codex
/// `session_meta.payload.git.branch`, and `git.branch` of the untyped header
/// line of a pre-0.32 Codex rollout.
const BRANCH_POINTERS: &[&str] = &["/gitBranch", "/payload/git/branch", "/git/branch"];

/// Where the formats record the repository: Codex
/// `session_meta.payload.git.repository_url`, or `git.repository_url` in a
/// pre-0.32 rollout's header.
const REPOSITORY_POINTERS: &[&str] = &["/payload/git/repository_url", "/git/repository_url"];

/// Provenance facts gathered from a session's records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RecordProvenance {
    pub(crate) first_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    pub(crate) last_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    pub(crate) has_branch: bool,
    pub(crate) has_repository: bool,
}

impl RecordProvenance {
    /// Take what one native record says.
    pub(crate) fn observe_record(&mut self, record: &Value) {
        for (pointer, encoding) in TIMESTAMP_POINTERS {
            if let Some(time) =
                record.pointer(pointer).and_then(|value| recorded_time(value, *encoding))
            {
                self.observe_time(time);
            }
        }
        let present = |pointers: &[&str]| {
            pointers.iter().any(|pointer| {
                record
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty())
            })
        };
        self.has_branch |= present(BRANCH_POINTERS);
        self.has_repository |= present(REPOSITORY_POINTERS);
    }

    /// Take a time a SQLite store's row records for the session, in
    /// milliseconds since the Unix epoch (`AuditJob::store_times_ms`).
    pub(crate) fn observe_epoch_millis(&mut self, millis: i64) {
        if let Some(time) = epoch_millis_time(millis) {
            self.observe_time(time);
        }
    }

    fn observe_time(&mut self, time: chrono::DateTime<chrono::Utc>) {
        self.first_timestamp = Some(self.first_timestamp.map_or(time, |first| first.min(time)));
        self.last_timestamp = Some(self.last_timestamp.map_or(time, |last| last.max(time)));
    }
}

/// What the import would register a session with: flags only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProvenanceSummary {
    pub(crate) native_session_id: bool,
    pub(crate) cwd: bool,
    pub(crate) agent_version: bool,
    pub(crate) timestamps: bool,
    pub(crate) git_branch: bool,
    pub(crate) git_repository: bool,
    /// A sub-agent transcript whose parent session is known.
    pub(crate) parent_session: bool,
}

/// The native session id the import keys a session by when the converter's
/// own source identity (`ah_agents::session_identity`, which decides what a
/// converted session is called) names none: the row id of a session in a
/// SQLite store, or Grok's session directory
/// (`~/.grok/sessions/<cwd>/<session-uuid>/chat_history.jsonl`), which the
/// identity rules deliberately do not read as a conversion target's id.
pub(crate) fn store_session_id(
    agent: SessionFileAgent,
    path: &std::path::Path,
    sqlite_session_id: Option<&str>,
) -> Option<String> {
    if let Some(id) = sqlite_session_id {
        return Some(id.to_string());
    }
    let directory = || {
        path.parent()
            .and_then(|dir| dir.file_name())
            .and_then(|name| name.to_str())
            .filter(|name| uuid::Uuid::parse_str(name).is_ok())
            .map(str::to_string)
    };
    match agent {
        // `<session-uuid>/chat_history.jsonl`, `<session-uuid>/session.jsonl`.
        SessionFileAgent::Grok | SessionFileAgent::Muse => directory(),
        _ => None,
    }
}

/// Whether `path` is a sub-agent transcript whose parent session the path
/// names: Claude Code writes them as `<session-id>/subagents/agent-*.jsonl`
/// next to `<session-id>.jsonl`, Cursor as
/// `agent-transcripts/<parent>/subagents/<id>.jsonl`.
pub(crate) fn has_path_parent(agent: SessionFileAgent, path: &std::path::Path) -> bool {
    // Cursor writes a sub-agent's transcript as
    // `agent-transcripts/<parent>/subagents/<id>.jsonl`.
    if agent == SessionFileAgent::Cursor {
        return ah_agents::cursor_session::paths::transcript_parent_conversation(path).is_some();
    }
    agent == SessionFileAgent::ClaudeCode
        && path
            .parent()
            .filter(|dir| dir.file_name().is_some_and(|name| name == "subagents"))
            .and_then(|dir| dir.parent())
            .and_then(|session_dir| session_dir.file_name())
            .is_some()
}

/// The index text of one session, measured.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IndexSummary {
    pub(crate) turns: u64,
    pub(crate) text_bytes: u64,
    /// Distinct words of the title and turns, as the search tokenizer yields
    /// them.
    pub(crate) distinct_words: u64,
    /// URLs found anywhere in the text.
    pub(crate) urls: u64,
}

/// The §4 turns of a timeline, and the metadata line that titles them.
pub(crate) fn index_turns(
    agent: SessionFileAgent,
    version: &str,
    timeline: &ObservedEventTimeline,
) -> (String, Vec<ChatTurn>) {
    let mut turns = Vec::new();
    let mut push = |role: ChatRole, content: String| {
        if content.trim().is_empty() {
            return;
        }
        turns.push(ChatTurn {
            turn_index: turns.len() as u32,
            role,
            content,
            created_at: None,
            model: None,
            citations: Vec::new(),
        });
    };
    for event in &timeline.events {
        match &event.kind {
            ObservedEventKind::UserMessage { content } => push(ChatRole::User, content.clone()),
            ObservedEventKind::AgentMessage { content, .. } => {
                push(ChatRole::Assistant, content.clone())
            }
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                ..
            } => push(
                ChatRole::Tool,
                format!(
                    "{tool_name} {args}\n{}",
                    truncate_at_char(&result.content, TOOL_OUTPUT_INDEX_BYTES)
                ),
            ),
            ObservedEventKind::TerminalCommand { command, args, .. } => {
                push(ChatRole::Tool, format!("{command} {}", args.join(" ")))
            }
            // Session metadata (§4): the pull request the session is linked
            // to. For a Claude Code session it is often the only place the
            // PR URL appears, and finding the session behind a PR is what
            // the index is for (Goal 2).
            kind @ ObservedEventKind::SessionInfo { .. } => {
                if let Some(url) = kind.linked_pull_request_url() {
                    push(ChatRole::System, url.to_string());
                }
            }
            _ => {}
        }
    }
    let session = &timeline.session;
    let title = [
        agent.as_str().to_string(),
        version.to_string(),
        session.model.clone().unwrap_or_default(),
        session.git_branch.clone().unwrap_or_default(),
        session.cwd.to_string_lossy().into_owned(),
    ]
    .join(" ");
    (title, turns)
}

/// Measure the session's §4 text: its turns, bytes, distinct words and URLs.
pub(crate) fn measure_index(title: &str, turns: &[ChatTurn]) -> IndexSummary {
    let words: BTreeSet<String> = std::iter::once(title)
        .chain(turns.iter().map(|turn| turn.content.as_str()))
        .flat_map(tokenize_words)
        .collect();
    IndexSummary {
        turns: turns.len() as u64,
        text_bytes: turns.iter().map(|turn| turn.content.len() as u64).sum(),
        distinct_words: words.len() as u64,
        urls: turns.iter().map(|turn| count_urls(&turn.content)).sum(),
    }
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn truncate_at_char(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// How many `http://` or `https://` URLs `text` contains.
fn count_urls(text: &str) -> u64 {
    text.match_indices("http")
        .filter(|(index, _)| {
            let rest = &text[*index..];
            let after_scheme =
                rest.strip_prefix("https://").or_else(|| rest.strip_prefix("http://"));
            let starts_word = text[..*index]
                .chars()
                .next_back()
                .is_none_or(|before| !before.is_ascii_alphanumeric());
            starts_word
                && after_scheme
                    .and_then(|host| host.chars().next())
                    .is_some_and(|first| first.is_ascii_alphanumeric())
        })
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{AgentType, ObservedEvent, SessionMetadata, ToolResult};
    use serde_json::json;
    use std::path::{Path, PathBuf};

    #[test]
    #[serial_test::parallel(env)]
    fn record_provenance_takes_the_time_span_and_vcs_flags() {
        let mut provenance = RecordProvenance::default();
        provenance
            .observe_record(&json!({"timestamp": "2026-10-01T00:00:05Z", "gitBranch": "main"}));
        provenance.observe_record(&json!({"timestamp": "2026-10-01T00:00:01Z"}));
        provenance.observe_record(&json!({"timestamp": "not a time"}));
        provenance.observe_record(&json!({"payload": {"git": {"repository_url": "x"}}}));
        assert_eq!(
            provenance.first_timestamp.map(|time| time.to_rfc3339()),
            Some("2026-10-01T00:00:01+00:00".to_string())
        );
        assert_eq!(
            provenance.last_timestamp.map(|time| time.to_rfc3339()),
            Some("2026-10-01T00:00:05+00:00".to_string())
        );
        assert!(provenance.has_branch && provenance.has_repository);
    }

    /// Every format's records say when they were written, each in its own
    /// field and encoding; the audit reads them all. The eli-pc audit found
    /// 241 of 242 OpenCode sessions "without timestamps": OpenCode records
    /// `time.created` / `time.updated` in epoch milliseconds, and Goose's
    /// legacy JSONL `created` in epoch seconds, which only RFC 3339 strings
    /// were read as.
    #[test]
    #[serial_test::parallel(env)]
    fn every_formats_recorded_times_are_read() {
        let time = |text: &str| Some(text.parse::<chrono::DateTime<chrono::Utc>>().unwrap());
        for (format, record, first, last) in [
            (
                "Claude Code, Qwen Code",
                json!({"type": "user", "timestamp": "2026-10-01T00:00:01.000Z"}),
                "2026-10-01T00:00:01Z",
                "2026-10-01T00:00:01Z",
            ),
            (
                "Codex",
                json!({"timestamp": "2026-10-01T00:00:02Z", "type": "session_meta",
                       "payload": {"timestamp": "2026-10-01T00:00:01Z"}}),
                "2026-10-01T00:00:02Z",
                "2026-10-01T00:00:02Z",
            ),
            (
                "Copilot",
                json!({"type": "session.start", "timestamp": "2026-10-01T00:00:03Z",
                       "data": {"startTime": "2026-10-01T00:00:01Z"}}),
                "2026-10-01T00:00:01Z",
                "2026-10-01T00:00:03Z",
            ),
            (
                "Gemini CLI",
                json!({"sessionId": "s", "startTime": "2026-10-01T00:00:00Z",
                       "lastUpdated": "2026-10-01T00:01:00Z"}),
                "2026-10-01T00:00:00Z",
                "2026-10-01T00:01:00Z",
            ),
            (
                "AntiGravity",
                json!({"type": "USER_INPUT", "created_at": "2026-10-01T00:00:04Z"}),
                "2026-10-01T00:00:04Z",
                "2026-10-01T00:00:04Z",
            ),
            (
                "Grok summary.json",
                json!({"created_at": "2026-06-29T13:42:28.471164872Z",
                       "updated_at": "2026-06-29T13:42:38.962052050Z"}),
                "2026-06-29T13:42:28.471164872Z",
                "2026-06-29T13:42:38.962052050Z",
            ),
            (
                "Cursor rendered store record",
                json!({"type": "session", "timestamp": "2026-01-01T00:00:00.000Z"}),
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
            ),
            (
                "Goose legacy JSONL (epoch seconds)",
                json!({"role": "user", "created": 1_740_823_000}),
                "2025-03-01T09:56:40Z",
                "2025-03-01T09:56:40Z",
            ),
            (
                "Goose legacy JSONL header (fractional epoch seconds)",
                json!({"working_dir": "/w", "created": 1_719_324_750.123}),
                "2024-06-25T14:12:30.123Z",
                "2024-06-25T14:12:30.123Z",
            ),
            (
                "OpenCode session or message (epoch milliseconds)",
                json!({"id": "ses_a", "time": {"created": 1_770_034_882_037_i64,
                                               "updated": 1_770_034_882_126_i64}}),
                "2026-02-02T12:21:22.037Z",
                "2026-02-02T12:21:22.126Z",
            ),
        ] {
            let mut provenance = RecordProvenance::default();
            provenance.observe_record(&record);
            assert_eq!(provenance.first_timestamp, time(first), "{format} first");
            assert_eq!(provenance.last_timestamp, time(last), "{format} last");
        }
        // A number whose unit the format does not say, and a time at or
        // before the epoch, are not times.
        for record in [
            json!({"timestamp": 1_770_034_882_037_i64}),
            json!({"created": 0}),
            json!({"time": {"created": -5}}),
            json!({"time": {"created": "soon"}}),
            json!({"created_at": ""}),
        ] {
            let mut provenance = RecordProvenance::default();
            provenance.observe_record(&record);
            assert_eq!(provenance.first_timestamp, None, "{record}");
        }
    }

    /// A SQLite store's records are rows, whose times are columns the audit
    /// is handed with the job: OpenCode's `time_created` / `time_updated` and
    /// Goose's message `created_timestamp` span (milliseconds since the
    /// epoch, as `SqliteStoreSession::recorded_times_ms` gives them).
    #[test]
    #[serial_test::parallel(env)]
    fn store_row_times_are_timestamps() {
        let mut provenance = RecordProvenance::default();
        provenance.observe_epoch_millis(1_770_034_882_126);
        provenance.observe_epoch_millis(1_770_034_882_037);
        provenance.observe_epoch_millis(0);
        assert_eq!(
            provenance.first_timestamp.map(|time| time.timestamp_millis()),
            Some(1_770_034_882_037)
        );
        assert_eq!(
            provenance.last_timestamp.map(|time| time.timestamp_millis()),
            Some(1_770_034_882_126)
        );
    }

    /// A pre-0.32 Codex rollout records its git state at the top level of
    /// its untyped header line (FSA2m class M1).
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_codex_header_names_branch_and_repository() {
        let mut provenance = RecordProvenance::default();
        provenance.observe_record(&json!({
            "id": "0b0e2f8e-1111-4111-8111-00000000c0de",
            "timestamp": "2025-07-01T10:00:00.000Z",
            "git": {"branch": "main", "repository_url": "https://example.invalid/r.git"}
        }));
        assert!(provenance.has_branch, "branch from git.branch");
        assert!(
            provenance.has_repository,
            "repository from git.repository_url"
        );
        assert!(provenance.first_timestamp.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_subagent_transcripts_name_their_parent_by_path() {
        let sub = Path::new("/h/.claude/projects/-w/abc/subagents/agent-1.jsonl");
        assert!(has_path_parent(SessionFileAgent::ClaudeCode, sub));
        assert!(!has_path_parent(
            SessionFileAgent::ClaudeCode,
            Path::new("/h/.claude/projects/-w/abc.jsonl")
        ));
        assert!(!has_path_parent(SessionFileAgent::Codex, sub));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn index_text_covers_messages_tools_and_urls_with_bounded_output() {
        let mut timeline = ObservedEventTimeline::new(
            AgentType::Codex,
            SessionMetadata::new("s".to_string(), PathBuf::from("/work/proj")),
        );
        let event =
            |kind| ObservedEvent::with_timestamps("e".into(), kind, chrono::Utc::now(), None, 0);
        timeline.push_event(event(ObservedEventKind::UserMessage {
            content: "open a pull request".into(),
        }));
        timeline.push_event(event(ObservedEventKind::ToolExecution {
            tool_name: "shell".into(),
            args: json!({"command": "gh pr create"}),
            result: ToolResult::success(format!(
                "https://github.com/o/r/pull/1 {}",
                "é".repeat(TOOL_OUTPUT_INDEX_BYTES)
            )),
            duration_ms: 0,
        }));
        timeline.push_event(event(ObservedEventKind::AgentMessage {
            content: "Opened http://example.com/x and https://a.b".into(),
            is_thinking: false,
        }));
        let (title, turns) = index_turns(SessionFileAgent::Codex, "0.1.0", &timeline);
        assert!(title.starts_with("codex 0.1.0"));
        assert_eq!(turns.len(), 3);
        assert!(turns[1].content.len() <= "shell ".len() + 40 + TOOL_OUTPUT_INDEX_BYTES);
        let summary = measure_index(&title, &turns);
        assert_eq!(summary.turns, 3);
        assert_eq!(summary.urls, 3);
        assert!(summary.distinct_words > 0);
    }

    /// FSA2 round E review: the PR a session is linked to (a metadata-only
    /// `SessionInfo`, from a Claude Code `pr-link` record) is in the index
    /// text, and every word of its URL is among the session's words, so a
    /// search for the PR URL finds the session even when no message, call
    /// or output names it. A `SessionInfo` without a PR adds no turn.
    #[test]
    #[serial_test::parallel(env)]
    fn index_text_holds_the_linked_pull_request() {
        const URL: &str = "https://example.invalid/demo/pull/7";
        let mut timeline = ObservedEventTimeline::new(
            AgentType::ClaudeCode,
            SessionMetadata::new("s".to_string(), PathBuf::from("/work/proj")),
        );
        let event =
            |kind| ObservedEvent::with_timestamps("e".into(), kind, chrono::Utc::now(), None, 0);
        timeline.push_event(event(ObservedEventKind::SessionInfo {
            session_id: "s".into(),
            cwd: "/work/proj".into(),
            metadata: json!({"model": "m"}),
        }));
        timeline.push_event(event(ObservedEventKind::UserMessage {
            content: "ship it".into(),
        }));
        timeline.push_event(event(ObservedEventKind::SessionInfo {
            session_id: String::new(),
            cwd: String::new(),
            metadata: json!({
                (ah_core::SESSION_INFO_PR_URL): URL,
                (ah_core::SESSION_INFO_PR_NUMBER): 7,
                (ah_core::SESSION_INFO_PR_REPOSITORY): "demo/demo",
            }),
        }));
        let (title, turns) = index_turns(SessionFileAgent::ClaudeCode, "2.1.300", &timeline);
        assert_eq!(turns.len(), 2, "{turns:?}");
        assert_eq!(turns[1].role, ChatRole::System);
        assert_eq!(turns[1].content, URL);
        let summary = measure_index(&title, &turns);
        assert_eq!(summary.urls, 1);

        let session_words: BTreeSet<String> = std::iter::once(title.as_str())
            .chain(turns.iter().map(|turn| turn.content.as_str()))
            .flat_map(tokenize_words)
            .collect();
        assert_eq!(summary.distinct_words, session_words.len() as u64);
        let words = tokenize_words(URL);
        assert!(words.contains(&"pull".to_string()), "{words:?}");
        for word in words {
            assert!(
                session_words.contains(&word),
                "the URL word {word} is among the session's words"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn store_session_ids_come_from_the_row_or_grok_session_directory() {
        let grok = Path::new(
            "/h/.grok/sessions/%2Fw/0b0e2f8e-5555-4555-8555-000000000005/chat_history.jsonl",
        );
        assert_eq!(
            store_session_id(SessionFileAgent::Grok, grok, None).as_deref(),
            Some("0b0e2f8e-5555-4555-8555-000000000005")
        );
        let not_a_uuid = Path::new("/h/.grok/sessions/%2Fw/notes/chat_history.jsonl");
        assert_eq!(
            store_session_id(SessionFileAgent::Grok, not_a_uuid, None),
            None
        );
        assert_eq!(
            store_session_id(SessionFileAgent::ClaudeCode, grok, None),
            None
        );
        assert_eq!(
            store_session_id(
                SessionFileAgent::Goose,
                Path::new("/s/sessions.db"),
                Some("20260801_1")
            )
            .as_deref(),
            Some("20260801_1")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn url_counting_needs_a_scheme_and_a_host() {
        assert_eq!(count_urls("see https://x.y and http://z"), 2);
        assert_eq!(count_urls("https:// nothing, shttp://a, http"), 0);
    }
}
