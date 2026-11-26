// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The structure of a native session file, without its content.
//!
//! The audit must describe what it finds without moving content
//! (`specs/Fleet-Session-Archive.md` §6). Everything this module keeps about
//! a record is therefore structural:
//!
//! - a **record signature**: the values of the record's discriminating fields
//!   (`type`, `subtype`, `role`, `kind`) down to [`MAX_SIGNATURE_DEPTH`]
//!   object levels, such as `message.content[].type=text|tool_use type=assistant`;
//! - its **field paths**: the key paths down to [`MAX_FIELD_DEPTH`] levels;
//! - the **agent version** the format records;
//! - a hash of the line, to match it with the events the converter emitted
//!   for it (the converters keep each event's source line, trimmed, in
//!   `SessionFileEvent::raw_json`).
//!
//! Discriminating values and keys are enum-like identifiers in every format
//! Agent Harbor reads. To make sure a value that is not, such as free text a
//! tool happened to put under a `type` key, can never reach a report, every
//! string kept passes [`identifier`] or [`version`], and anything else
//! becomes [`REDACTED`]. Deeper levels are never looked at: tool arguments
//! (`message.content[].input.*`) are where arbitrary user data nests.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::io::BufRead;

use super::phases::RecordProvenance;
use ah_agents::session_pollution::PollutionFacts;
use ah_agents::session_watchers::{
    AntiGravityNoEventReason, AntiGravitySessionWatcher, ClaudeCodeSessionWatcher,
    ClaudeRecordsSeen, CodexNoEventReason, CodexSessionWatcher, CopilotChatSessionWatcher,
    CopilotSessionWatcher, CursorSessionWatcher, GeminiNoEventReason, GeminiRecordReader,
    GeminiSessionWatcher, GrokSessionWatcher, IgnoredRecordReason, MuseSessionWatcher,
    QwenSessionWatcher, ZedSessionWatcher, jsonl_record_text,
};
use serde_json::Value;

use crate::session_file_cmd::SessionFileAgent;

/// What replaces a string that is not a plain identifier.
pub(crate) const REDACTED: &str = "<redacted>";

/// The version reported for a session whose format records none.
pub(crate) const UNRECORDED_VERSION: &str = "unrecorded";

/// The keys whose values discriminate record types in the supported formats.
const DISCRIMINANT_KEYS: &[&str] = &["type", "subtype", "role", "kind"];

/// Keys whose values are tool payloads (arguments, inputs, results): data a
/// tool or a user chose, not the format's schema. Neither signatures nor
/// field paths look inside them, so a `type` key in a tool's arguments
/// (Gemini CLI `toolCalls[].args`, AntiGravity `tool_calls[].args`, Copilot
/// `data.arguments`) is never mistaken for a record type.
const PAYLOAD_KEYS: &[&str] = &[
    "args",
    "arguments",
    "input",
    "parameters",
    "params",
    "result",
    "output",
    "response",
    "toolUseResult",
];

/// How many object levels a signature looks into (`message.content[].type`
/// is three: `message`, `content`, `type`).
const MAX_SIGNATURE_DEPTH: usize = 3;

/// How many object levels field paths are listed for.
const MAX_FIELD_DEPTH: usize = 2;

/// Field paths kept per signature; a record with more is noted as such.
const MAX_FIELDS_PER_SIGNATURE: usize = 64;

/// Distinct signatures kept per file; further ones share one bucket.
const MAX_SIGNATURES_PER_FILE: usize = 512;

/// The signature of records past [`MAX_SIGNATURES_PER_FILE`].
const OVERFLOW_SIGNATURE: &str = "<too-many-signatures>";

/// A string that is an enum-like identifier: 1–64 characters, starting with
/// a letter or `_`, then letters, digits and `_ . : / -`, with at most four
/// digits, and not shaped like a generated ID (16 or more characters mixing
/// digits, upper- and lower-case letters, as `toolu_01AbCd…` tool-use IDs
/// that some formats use as object keys are). One leading `$` is allowed
/// before the first letter: Gemini CLI's bookkeeping records are keyed
/// `$set`, `$patch` and `$rewindTo` (FSA2m class M11, which the audit could
/// not name while it redacted them). A token or an ID is [`REDACTED`], as is
/// anything else.
pub(crate) fn identifier(value: &str) -> &str {
    let body = value.strip_prefix('$').unwrap_or(value);
    let mut chars = body.chars();
    let starts_well = chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_');
    let has = |test: fn(&char) -> bool| body.chars().any(|c| test(&c));
    let looks_generated = value.len() >= 16
        && has(char::is_ascii_digit)
        && has(char::is_ascii_uppercase)
        && has(char::is_ascii_lowercase);
    let well_formed = starts_well
        && value.len() <= 64
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '-'))
        && body.chars().filter(char::is_ascii_digit).count() <= 4
        && !looks_generated;
    if well_formed { value } else { REDACTED }
}

/// The words a version's pre-release or build suffix may hold besides
/// numbers and short hex hashes (`0.153.3-alpha.1`, `1.2.0-rc.2+nightly`).
const VERSION_SUFFIX_WORDS: &[&str] = &[
    "alpha", "beta", "rc", "pre", "dev", "nightly", "canary", "preview", "snapshot", "next",
    "insiders", "stable", "release", "build",
];

/// A string that is a version (`2.1.272`, `0.153.3-alpha.1`): at most 40
/// characters; a numeric core of dot-separated digits, starting with a
/// digit; then optionally a `-` or `+` suffix whose `.`/`-`/`+`-separated
/// parts are each a number, one of [`VERSION_SUFFIX_WORDS`], or a hex string
/// of at most 12 characters (a commit hash). The suffix is restricted so
/// that a version field cannot carry a word of content into a report.
/// Anything else is `None`.
pub(crate) fn version(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 40 {
        return None;
    }
    let (core, suffix) = match value.find(['-', '+']) {
        Some(split) => (&value[..split], Some(&value[split + 1..])),
        None => (value, None),
    };
    let core_ok = core.starts_with(|c: char| c.is_ascii_digit())
        && core
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let suffix_ok = suffix.is_none_or(|suffix| {
        suffix.split(['.', '-', '+']).all(|part| {
            !part.is_empty()
                && (part.chars().all(|c| c.is_ascii_digit())
                    || VERSION_SUFFIX_WORDS.contains(&part.to_ascii_lowercase().as_str())
                    || (part.len() <= 12 && part.chars().all(|c| c.is_ascii_hexdigit())))
        })
    });
    (core_ok && suffix_ok).then(|| value.to_string())
}

/// The file extensions the store census ([`super::discovery`]) names. Any
/// other extension is reported as [`OTHER_EXTENSION`]: an extension is part
/// of a file name, which the report never carries, so only extensions known
/// to say nothing about their file are kept.
const KNOWN_EXTENSIONS: &[&str] = &[
    // Session and store formats.
    "jsonl",
    "json",
    "db",
    "db-shm",
    "db-wal",
    "db-journal",
    // AntiGravity IDE trajectories (`conversations/<id>.pb`) and other
    // protobuf files under its data roots.
    "pb",
    "sqlite",
    "sqlite3",
    "sqlite-shm",
    "sqlite-wal",
    "pb",
    // Zed's LMDB thread store (`threads-db.1.mdb/data.mdb`, `lock.mdb`).
    "mdb",
    "ahr",
    "bak",
    "tmp",
    "lock",
    "log",
    "txt",
    "md",
    // What else agents keep in their stores.
    "yaml",
    "yml",
    "toml",
    "env",
    "ini",
    "conf",
    "csv",
    "html",
    "css",
    "js",
    "cjs",
    "mjs",
    "ts",
    "py",
    "rb",
    "sh",
    "zsh",
    "nix",
    "nim",
    "rs",
    "go",
    "sql",
    "patch",
    "diff",
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "svg",
    "pdf",
    "zip",
    "gz",
    "tar",
    "idx",
    "pack",
    "rev",
    "sample",
    "graph",
    "promisor",
    "worktree",
];

/// The census bucket of an extension not in [`KNOWN_EXTENSIONS`].
pub(crate) const OTHER_EXTENSION: &str = "<other>";

/// `extension` (lower-cased) when it is a known one, else [`OTHER_EXTENSION`].
pub(crate) fn file_extension(extension: &str) -> &'static str {
    let lower = extension.to_ascii_lowercase();
    KNOWN_EXTENSIONS
        .iter()
        .find(|known| **known == lower)
        .copied()
        .unwrap_or(OTHER_EXTENSION)
}

/// Where each format records the version of the agent that wrote it, as
/// JSON pointers tried on every record until one yields a version.
fn version_pointers(agent: SessionFileAgent) -> &'static [&'static str] {
    match agent {
        // Every Claude Code and Qwen Code record carries `version`.
        SessionFileAgent::ClaudeCode | SessionFileAgent::Qwen => &["/version"],
        // `session_meta.payload.cli_version`, nested under `meta` in some
        // releases.
        SessionFileAgent::Codex => &["/payload/cli_version", "/payload/meta/cli_version"],
        // `session.start.data.copilotVersion`.
        SessionFileAgent::Copilot => &["/data/copilotVersion"],
        // The session JSON's `version`.
        SessionFileAgent::Opencode => &["/version"],
        // `runtime.session.metadata`'s `record.build.semver`.
        SessionFileAgent::Muse => &["/payload/record/build/semver"],
        // Gemini CLI, Grok, Goose and AntiGravity transcripts record no
        // agent version.
        // Cursor's stores and transcripts record no agent version either,
        // nor do VS Code's chat sessions (only their format's, `version`
        // 3), Windsurf's trajectories or Zed's threads (only their
        // format's, `version` 0.3.0).
        SessionFileAgent::Gemini
        | SessionFileAgent::Grok
        | SessionFileAgent::Goose
        | SessionFileAgent::AntiGravity
        | SessionFileAgent::Cursor
        | SessionFileAgent::CopilotChat
        | SessionFileAgent::Windsurf
        | SessionFileAgent::Zed
        // ZCode keeps its version in the session row, not in a record.
        | SessionFileAgent::Zcode
        // MiniMax Code records no version in its messages.
        | SessionFileAgent::MinimaxCode => &[],
    }
}

/// The agent version `record` names, if it names one.
pub(crate) fn agent_version(agent: SessionFileAgent, record: &Value) -> Option<String> {
    version_pointers(agent)
        .iter()
        .filter_map(|pointer| record.pointer(pointer).and_then(Value::as_str))
        .find_map(version)
}

/// The signature of one record: its discriminating values, sorted by path.
pub(crate) fn record_signature(record: &Value) -> String {
    if !record.is_object() {
        return "not-an-object".to_string();
    }
    let mut discriminants: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    collect_discriminants(record, "", 0, &mut discriminants);
    if discriminants.is_empty() {
        return "<no-discriminant>".to_string();
    }
    discriminants
        .into_iter()
        .map(|(path, values)| {
            format!(
                "{path}={}",
                values.into_iter().collect::<Vec<_>>().join("|")
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn collect_discriminants(
    value: &Value,
    path: &str,
    depth: usize,
    out: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match value {
        Value::Object(map) if depth < MAX_SIGNATURE_DEPTH => {
            for (key, child) in map {
                if PAYLOAD_KEYS.contains(&key.as_str()) {
                    continue;
                }
                let child_path = join_path(path, identifier(key));
                if DISCRIMINANT_KEYS.contains(&key.as_str()) {
                    if let Some(text) = child.as_str() {
                        out.entry(child_path.clone())
                            .or_default()
                            .insert(identifier(text).to_string());
                        continue;
                    }
                }
                collect_discriminants(child, &child_path, depth + 1, out);
            }
        }
        Value::Array(items) => {
            let array_path = format!("{path}[]");
            for item in items {
                collect_discriminants(item, &array_path, depth, out);
            }
        }
        _ => {}
    }
}

/// The key paths of `record` down to [`MAX_FIELD_DEPTH`] object levels.
pub(crate) fn field_paths(record: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_fields(record, "", 0, &mut out);
    out
}

fn collect_fields(value: &Value, path: &str, depth: usize, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) if depth < MAX_FIELD_DEPTH => {
            for (key, child) in map {
                let child_path = join_path(path, identifier(key));
                out.insert(child_path.clone());
                // The payload key itself is schema; what is inside is not.
                if !PAYLOAD_KEYS.contains(&key.as_str()) {
                    collect_fields(child, &child_path, depth + 1, out);
                }
            }
        }
        Value::Array(items) => {
            let array_path = format!("{path}[]");
            for item in items {
                collect_fields(item, &array_path, depth, out);
            }
        }
        _ => {}
    }
}

fn join_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

/// The hash a line is matched to its events by: of the line as the
/// converters frame it (lossy UTF-8, trimmed; see
/// `ah_agents::session_watchers::IncrementalJsonlParser`).
pub(crate) fn line_hash(trimmed_line: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    trimmed_line.hash(&mut hasher);
    hasher.finish()
}

/// What one non-empty line of a JSONL file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    /// A JSON object, with the index of its signature in
    /// [`JsonlStructure::signatures`].
    Object { signature: usize },
    /// Not valid JSON.
    Malformed,
    /// Valid JSON, but not an object.
    NotAnObject,
}

/// One non-empty line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineRecord {
    /// Byte offset of the line's first byte, as the converters report it.
    pub(crate) offset: u64,
    pub(crate) hash: u64,
    pub(crate) kind: LineKind,
    /// The file ends inside this line (no trailing newline). The converters
    /// never read such a line: a live writer may still be appending to it.
    pub(crate) unterminated: bool,
    /// The record's place in a `parentUuid`-threaded transcript (Claude
    /// Code, Qwen Code): hashes of its `uuid` and `parentUuid`, never the
    /// values.
    pub(crate) thread: Option<ThreadLink>,
    /// Why the converter does not convert this record, when that is a
    /// documented decision ([`ignored_reason`]). A fixed name, never content.
    pub(crate) ignored_reason: Option<&'static str>,
}

/// Why `agent`'s converter deliberately does not convert `record`, as a
/// fixed kebab-case name, or `None` when it converts the record or does not
/// know it. The record either projects to no event (Codex:
/// [`CodexNoEventReason`]; AntiGravity: [`AntiGravityNoEventReason`]; Grok,
/// Copilot and Qwen Code) or is handed on only as `Unknown` events that keep its raw
/// line (Claude Code, Cursor, and Codex's turn, rollback and error markers:
/// [`IgnoredRecordReason`]). With the reason, the audit counts the record as
/// `ignored` rather than `unknown` or `no-event`, so that those two keep
/// meaning "not recognised" and "lost" (FSA2 classes 1, 6, 7 and 10, FSA2m
/// class M9).
pub(crate) fn ignored_reason(agent: SessionFileAgent, record: &Value) -> Option<&'static str> {
    match agent {
        SessionFileAgent::Codex => CodexSessionWatcher::no_event_reason(record)
            .map(CodexNoEventReason::as_str)
            .or_else(|| {
                CodexSessionWatcher::carried_reason(record).map(IgnoredRecordReason::as_str)
            }),
        // A Windsurf Cascade is an AntiGravity trajectory, rendered and
        // converted by the same code.
        SessionFileAgent::AntiGravity | SessionFileAgent::Windsurf => {
            AntiGravitySessionWatcher::no_event_reason(record).map(AntiGravityNoEventReason::as_str)
        }
        SessionFileAgent::ClaudeCode => {
            ClaudeCodeSessionWatcher::ignored_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::Grok => {
            GrokSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::Copilot => {
            CopilotSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::Cursor => {
            CursorSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::CopilotChat => {
            CopilotChatSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::Zed => {
            ZedSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::Qwen => {
            QwenSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        SessionFileAgent::Muse => {
            MuseSessionWatcher::no_event_reason(record).map(IgnoredRecordReason::as_str)
        }
        _ => None,
    }
}

/// [`ignored_reason`] for a file's records, record by record in file order.
///
/// The Gemini CLI and Claude Code converters need the records before a
/// record to name its reason, since a message Gemini CLI appended again
/// (FSA2m class M11; [`GeminiNoEventReason`]) and a record Claude Code wrote
/// again (`duplicate-record`, Native-Session-Migration.md R2) convert only
/// once. This keeps a [`GeminiRecordReader`] and a [`ClaudeRecordsSeen`]
/// across the file's records; every other agent's reason comes from the
/// record alone.
#[derive(Debug, Default)]
pub(crate) struct IgnoredReasons {
    gemini: GeminiRecordReader,
    claude: ClaudeRecordsSeen,
}

impl IgnoredReasons {
    /// The reason for the file's next record, `record`, parsed from the
    /// line `line`.
    pub(crate) fn next(
        &mut self,
        agent: SessionFileAgent,
        line: &str,
        record: &Value,
    ) -> Option<&'static str> {
        match agent {
            SessionFileAgent::Gemini => {
                GeminiSessionWatcher::no_event_reason(&mut self.gemini, record)
                    .map(GeminiNoEventReason::as_str)
            }
            SessionFileAgent::ClaudeCode => {
                ClaudeCodeSessionWatcher::ignored_reason_in_order(&mut self.claude, line, record)
                    .map(IgnoredRecordReason::as_str)
            }
            _ => ignored_reason(agent, record),
        }
    }
}

/// Hashes of a record's `uuid` and `parentUuid` ([`line_hash`] of each).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreadLink {
    pub(crate) uuid: u64,
    pub(crate) parent: Option<u64>,
}

impl ThreadLink {
    fn of(record: &Value) -> Option<Self> {
        let id = |key: &str| {
            record
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(line_hash)
        };
        Some(Self {
            uuid: id("uuid")?,
            parent: id("parentUuid"),
        })
    }
}

/// A record signature and the union of its records' field paths.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SignatureInfo {
    pub(crate) signature: String,
    pub(crate) fields: BTreeSet<String>,
    /// Some record of this signature had more fields than were kept.
    pub(crate) fields_truncated: bool,
}

/// The structure of a JSONL session file.
#[derive(Debug, Clone, Default)]
pub(crate) struct JsonlStructure {
    pub(crate) lines: Vec<LineRecord>,
    pub(crate) signatures: Vec<SignatureInfo>,
    pub(crate) version: Option<String>,
    pub(crate) pollution: PollutionFacts,
    pub(crate) provenance: RecordProvenance,
}

/// Read the structure of a JSONL file from `reader`.
pub(crate) fn scan_jsonl(
    agent: SessionFileAgent,
    mut reader: impl BufRead,
) -> std::io::Result<JsonlStructure> {
    let mut structure = JsonlStructure::default();
    let mut reasons = IgnoredReasons::default();
    let mut interned: HashMap<String, usize> = HashMap::new();
    let mut offset = 0u64;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let line_offset = offset;
        offset += read as u64;
        let unterminated = line.last() != Some(&b'\n');
        let text = String::from_utf8_lossy(&line);
        // As the converters read it: a leading BOM is not part of the first
        // record, so its hash is that of the converter's `raw_json`.
        let trimmed = jsonl_record_text(&text, line_offset);
        if trimmed.is_empty() {
            continue;
        }
        let mut thread = None;
        let mut skip_reason = None;
        let kind = match serde_json::from_str::<Value>(trimmed) {
            Ok(record) if record.is_object() => {
                thread = ThreadLink::of(&record);
                skip_reason = reasons.next(agent, trimmed, &record);
                if structure.version.is_none() {
                    structure.version = agent_version(agent, &record);
                }
                structure.pollution.observe_record(&record);
                structure.provenance.observe_record(&record);
                LineKind::Object {
                    signature: structure.intern(&mut interned, &record),
                }
            }
            Ok(_) => LineKind::NotAnObject,
            Err(_) => LineKind::Malformed,
        };
        structure.lines.push(LineRecord {
            offset: line_offset,
            hash: line_hash(trimmed),
            kind,
            unterminated,
            thread,
            ignored_reason: skip_reason,
        });
    }
    Ok(structure)
}

impl JsonlStructure {
    /// The structure of a single-document JSON session (OpenCode's
    /// `storage/session/…/ses_*.json`): no lines, only its version and the
    /// facts the pollution filter needs.
    pub(crate) fn of_json_document(agent: SessionFileAgent, document: &Value) -> Self {
        let mut structure = Self {
            version: agent_version(agent, document),
            ..Self::default()
        };
        structure.pollution.observe_record(document);
        structure.provenance.observe_record(document);
        structure
    }

    /// The index of `record`'s signature, adding it (and its fields) on
    /// first sight.
    fn intern(&mut self, interned: &mut HashMap<String, usize>, record: &Value) -> usize {
        let mut signature = record_signature(record);
        if !interned.contains_key(&signature) && interned.len() >= MAX_SIGNATURES_PER_FILE {
            signature = OVERFLOW_SIGNATURE.to_string();
        }
        let index = *interned.entry(signature.clone()).or_insert_with(|| {
            self.signatures.push(SignatureInfo {
                signature,
                ..SignatureInfo::default()
            });
            self.signatures.len() - 1
        });
        let info = &mut self.signatures[index];
        for field in field_paths(record) {
            if info.fields.len() >= MAX_FIELDS_PER_SIGNATURE && !info.fields.contains(&field) {
                info.fields_truncated = true;
                continue;
            }
            info.fields.insert(field);
        }
        index
    }
}

/// The signature and fields of a record known only as a converter event's
/// raw JSON (SQLite stores, where there are no lines to scan).
pub(crate) fn signature_of_raw(raw: Option<&str>) -> SignatureInfo {
    match raw.map(serde_json::from_str::<Value>) {
        Some(Ok(record)) => SignatureInfo {
            signature: record_signature(&record),
            fields: field_paths(&record).into_iter().take(MAX_FIELDS_PER_SIGNATURE).collect(),
            fields_truncated: false,
        },
        Some(Err(_)) => SignatureInfo {
            signature: "malformed-raw-record".to_string(),
            ..SignatureInfo::default()
        },
        None => SignatureInfo {
            signature: "<no-raw-record>".to_string(),
            ..SignatureInfo::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[serial_test::parallel(env)]
    fn identifiers_pass_and_free_text_and_tokens_are_redacted() {
        for kept in [
            "assistant",
            "tool_use",
            "file-history-snapshot",
            "session.start",
            "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "v1",
            "totalAPIDurationWithoutRetries",
            "$set",
            "$rewindTo",
        ] {
            assert_eq!(identifier(kept), kept);
        }
        for redacted in [
            "",
            "two words",
            "sk-ant-api03-abcdef123456",
            "/home/user/project",
            "ghp_0123456789abcdef",
            "toolu_011BtZrJJsWjJLHoUFym",
            "0start",
            "$",
            "$$set",
            "$0",
            &"x".repeat(65),
        ] {
            assert_eq!(identifier(redacted), REDACTED, "{redacted}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn versions_are_kept_only_when_version_shaped() {
        assert_eq!(version("2.1.272").as_deref(), Some("2.1.272"));
        assert_eq!(
            version(" 0.153.3-alpha.1 ").as_deref(),
            Some("0.153.3-alpha.1")
        );
        assert_eq!(
            version("1.2.0-rc.2+1a2b3c4").as_deref(),
            Some("1.2.0-rc.2+1a2b3c4")
        );
        assert_eq!(version("latest"), None);
        assert_eq!(version("1.0 beta"), None);
        assert_eq!(version(""), None);
        // A word of content in a version field is not a version.
        assert_eq!(version("0.1.SECRETword"), None);
        assert_eq!(version("0.1.0-SECRETword"), None);
        assert_eq!(version("v1.2.3"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_known_extensions_are_named() {
        assert_eq!(file_extension("JSONL"), "jsonl");
        assert_eq!(file_extension("db-wal"), "db-wal");
        assert_eq!(file_extension("secretword"), OTHER_EXTENSION);
        assert_eq!(file_extension(""), OTHER_EXTENSION);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn signature_lists_discriminants_to_depth_three_only() {
        let record = json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "SECRET prose"},
                    {"type": "tool_use", "input": {"type": "SECRET-arg"}}
                ]
            }
        });
        let signature = record_signature(&record);
        assert_eq!(
            signature,
            "message.content[].type=text|tool_use message.role=assistant type=assistant"
        );
        assert!(!signature.contains("SECRET"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn signature_redacts_free_text_under_a_discriminant_key() {
        let record = json!({"type": "a secret sentence"});
        assert_eq!(record_signature(&record), "type=<redacted>");
        assert_eq!(record_signature(&json!({"text": "x"})), "<no-discriminant>");
        assert_eq!(record_signature(&json!([1])), "not-an-object");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn field_paths_stop_at_depth_two_and_redact_dynamic_keys() {
        let record = json!({
            "type": "file-history-snapshot",
            "snapshot": {"trackedFileBackups": {"/home/u/SECRET.rs": {"v": 1}}},
            "message": {"content": [{"type": "text"}]}
        });
        let fields = field_paths(&record);
        let expected: BTreeSet<String> = [
            "type",
            "snapshot",
            "snapshot.trackedFileBackups",
            "message",
            "message.content",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(fields, expected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_versions_come_from_each_formats_field() {
        let codex = json!({"type": "session_meta", "payload": {"cli_version": "0.153.3"}});
        assert_eq!(
            agent_version(SessionFileAgent::Codex, &codex).as_deref(),
            Some("0.153.3")
        );
        let claude = json!({"type": "user", "version": "2.1.272"});
        assert_eq!(
            agent_version(SessionFileAgent::ClaudeCode, &claude).as_deref(),
            Some("2.1.272")
        );
        assert_eq!(agent_version(SessionFileAgent::Grok, &claude), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn scan_classifies_lines_and_marks_an_unterminated_tail() {
        let input = b"{\"type\":\"user\",\"version\":\"2.1.1\",\"cwd\":\"/tmp/x\"}\n\n  not json\n[1,2]\n{\"type\":\"assist";
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, &input[..]).expect("scan");
        let kinds: Vec<_> =
            structure.lines.iter().map(|line| (line.kind, line.unterminated)).collect();
        assert_eq!(
            kinds,
            vec![
                (LineKind::Object { signature: 0 }, false),
                (LineKind::Malformed, false),
                (LineKind::NotAnObject, false),
                (LineKind::Malformed, true),
            ]
        );
        // Offsets are those of each line's first byte, the blank line included.
        let offsets: Vec<_> = structure.lines.iter().map(|line| line.offset).collect();
        assert_eq!(offsets, vec![0, 50, 61, 67]);
        assert_eq!(structure.version.as_deref(), Some("2.1.1"));
        assert_eq!(structure.pollution.cwd.as_deref(), Some("/tmp/x"));
        assert_eq!(structure.signatures[0].signature, "type=user");
        assert_eq!(
            structure.lines[0].hash,
            line_hash(r#"{"type":"user","version":"2.1.1","cwd":"/tmp/x"}"#)
        );
    }

    /// A file that starts with a UTF-8 byte order mark (Windows PowerShell
    /// 5.1 writes one) has its first record read without it, at offset 0 and
    /// with the converter's hash; a BOM later in the file is malformed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_leading_bom_is_not_part_of_the_first_record() {
        let first = r#"{"type":"user","version":"2.1.1"}"#;
        let input = format!("\u{feff}{first}\n\u{feff}{first}\n{first}\n");
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, input.as_bytes()).expect("scan");
        let kinds: Vec<_> = structure.lines.iter().map(|line| line.kind).collect();
        assert_eq!(
            kinds,
            vec![
                LineKind::Object { signature: 0 },
                LineKind::Malformed,
                LineKind::Object { signature: 0 },
            ]
        );
        let offsets: Vec<_> = structure.lines.iter().map(|line| line.offset).collect();
        let line = first.len() as u64 + 4;
        assert_eq!(offsets, vec![0, line, 2 * line]);
        assert_eq!(structure.lines[0].hash, line_hash(first));
        assert_eq!(structure.version.as_deref(), Some("2.1.1"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn signatures_overflow_into_one_bucket() {
        // Distinct by letters: a type with many digits would be redacted
        // into one signature.
        let input: String = (0..(MAX_SIGNATURES_PER_FILE + 3))
            .map(|index| format!("{{\"type\":\"t{}\"}}\n", letters(index)))
            .collect();
        let structure = scan_jsonl(SessionFileAgent::Grok, input.as_bytes()).expect("scan");
        assert_eq!(structure.signatures.len(), MAX_SIGNATURES_PER_FILE + 1);
        assert_eq!(
            structure.signatures.last().map(|info| info.signature.as_str()),
            Some(OVERFLOW_SIGNATURE)
        );
    }

    fn letters(mut index: usize) -> String {
        let mut out = String::new();
        loop {
            out.push((b'a' + (index % 26) as u8) as char);
            index /= 26;
            if index == 0 {
                return out;
            }
        }
    }
}
