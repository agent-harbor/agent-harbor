// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dry-running the import of one native session
//! (`specs/Fleet-Session-Archive.md` §6): parse it as `ah session-file
//! convert` does, register its provenance, convert it to AHR and extract its
//! index text ([`super::phases`]), accounting for every record and keeping
//! only structure.
//!
//! The read is [`read_native_session`], the same path `convert`, `inspect`
//! and `ah session migrate` take, so the audit exercises the converters as
//! they are used. Record accounting matches each native record with the
//! events the converter emitted for it (by the hash of its line, which every
//! line-oriented converter keeps as the event's `raw_json`), and puts it in
//! one [`RecordKind`]:
//!
//! | Kind                 | The record…                                                |
//! | -------------------- | ---------------------------------------------------------- |
//! | `converted`          | produced an event that reaches the AHR timeline            |
//! | `unknown`            | produced only `Unknown` events (the converter did not know it) |
//! | `no-event`           | produced no event at all                                   |
//! | `orphan-tool-result` | produced a tool result whose call no record of the file converted to; kept without its call |
//! | `result-call-outside-file` | produced such a result, but the source names the record that held its call, and the file does not hold it; kept with that provenance |
//! | `rejected`           | is JSON the converter failed to parse                      |
//! | `malformed`          | is not valid JSON                                          |
//! | `not-an-object`      | is valid JSON but not an object                            |
//! | `unterminated`       | is the file's last line, without a newline                 |
//!
//! The last four are record-level parse failures. `unknown` and `no-event`
//! are the records the AHR timeline does not account for:
//! `specs/Fleet-Session-Archive.md` §6 reports them as event-count
//! mismatches, and FSA2 either converts each class or carries it as a raw
//! AHR record with the reason documented. An `orphan-tool-result` reaches
//! the AHR as a tool result without its call
//! ([`ah_core::ObservedEventKind::tool_result_without_call`]); it is counted
//! apart because a reader must find its call in another file, and nothing
//! says where. A `result-call-outside-file` reaches the AHR the same way,
//! and says where its call is ([`ah_core::CALL_OUTSIDE_THIS_FILE`]): it is
//! explained, and counted apart from the orphans. SQLite stores
//! and JSON documents have no lines; for them each parsed entry counts as a
//! record.
//!
//! [`read_native_session`]: crate::session_file_cmd::read_native_session

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agents::agy_session::overlay as agy_overlay;
use ah_agents::agy_session::trajectory::{self as agy_trajectory, AgyStoreKind};
use ah_agents::cursor_session::CursorSourceKind;
use ah_agents::session_pollution::{PollutionFacts, PollutionRoots, TestPollution};
use ah_agents::session_watchers::store_layout::GROK_SUMMARY_FILE;
use ah_agents::session_watchers::{
    CodexNoEventReason, CopilotChatSessionWatcher, CursorSessionWatcher, IgnoredRecordReason,
    SessionEntryType, SessionFileEvent, SessionWatcherError, ZedSessionWatcher,
    is_legacy_session_document, legacy_session_document_records,
};
use ah_recorder::AhrEvent;
use serde::{Deserialize, Serialize};

use super::phases::{
    IndexSummary, ProvenanceSummary, RecordProvenance, has_path_parent, index_turns, measure_index,
    store_session_id,
};
use super::structure::{
    self, JsonlStructure, LineKind, SignatureInfo, UNRECORDED_VERSION, scan_jsonl, signature_of_raw,
};
use crate::session_file_cmd::{
    NativeReadError, NativeReadOptions, NativeSessionRead, SessionFileAgent, read_ahr_events,
    read_native_session, reads_jsonl,
};
use crate::session_import::{
    EmptySession, NoConversationEvents, convert_native_read, write_frames_to_ahr,
};

/// One session to audit: a file, or one session of a SQLite store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AuditJob {
    pub(crate) agent: SessionFileAgent,
    pub(crate) path: PathBuf,
    /// The session within a SQLite store holding many.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sqlite_session_id: Option<String>,
    /// The working directory a SQLite store's session row records, for the
    /// pollution filter even when the read fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) store_cwd: Option<String>,
    /// The OpenCode version a SQLite store's session row records (its
    /// `version` column), for the per-version census; a JSON session file
    /// carries its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) store_version: Option<String>,
    /// The times a SQLite store's session row records, in milliseconds since
    /// the Unix epoch (`SqliteStoreSession::recorded_times_ms`, OpenCode's
    /// `time_created` and `time_updated`), for the provenance phase: the
    /// rows are not records the audit scans.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) store_times_ms: Vec<i64>,
    /// How long reading and converting may take.
    pub(crate) timeout_secs: u64,
}

/// What became of one native record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RecordKind {
    Converted,
    Unknown,
    NoEvent,
    /// A record the converter knows and deliberately does not convert, for
    /// a documented reason (`reason=<name>` in its signature): it projects
    /// to no event, or only to `Unknown` events that keep its raw line.
    Ignored,
    OrphanToolResult,
    /// A tool result whose call is outside the file, in the record the
    /// source names ([`ah_core::CALL_OUTSIDE_THIS_FILE`]): kept like an
    /// orphan, but with its call's provenance.
    ResultCallOutsideFile,
    Rejected,
    Malformed,
    NotAnObject,
    Unterminated,
    /// In a session the read refused: no event could exist.
    Unread,
}

impl RecordKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Converted => "converted",
            Self::Unknown => "unknown",
            Self::NoEvent => "no-event",
            Self::Ignored => "ignored",
            Self::OrphanToolResult => "orphan-tool-result",
            Self::ResultCallOutsideFile => "result-call-outside-file",
            Self::Rejected => "rejected",
            Self::Malformed => "malformed",
            Self::NotAnObject => "not-an-object",
            Self::Unterminated => "unterminated",
            Self::Unread => "unread",
        }
    }

    /// A record-level parse failure.
    pub(crate) fn is_parse_failure(self) -> bool {
        matches!(
            self,
            Self::Rejected | Self::Malformed | Self::NotAnObject | Self::Unterminated
        )
    }

    /// A record the AHR timeline does not account for. An orphan tool result
    /// is not one: the timeline keeps it as a result without its call. Nor
    /// is an ignored record: not converting it is a documented decision.
    pub(crate) fn is_unaccounted(self) -> bool {
        matches!(self, Self::Unknown | Self::NoEvent)
    }
}

/// The records of one kind and signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecordClass {
    pub(crate) kind: RecordKind,
    pub(crate) signature: String,
    pub(crate) fields: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fields_truncated: bool,
    pub(crate) records: u64,
}

/// How reading and converting one session ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub(crate) enum SessionOutcome {
    /// Read and converted. `ahr_expected` is the number of AHR events the
    /// timeline should yield; `ahr_events` the number read back.
    Converted {
        events: u64,
        ahr_expected: u64,
        ahr_events: u64,
    },
    /// Nothing to convert, and no failure: the session holds no record at
    /// all (an empty file, or a store session without messages), or only the
    /// agent's own non-conversational records (a Claude Code transcript of
    /// `permission-mode`, `cost-state` and `file-history-snapshot` records),
    /// which are still counted.
    Empty,
    /// The read refused the input, or failed.
    ParseFailed { class: String },
    /// Writing or reading back the AHR failed.
    ConversionFailed { class: String },
    /// Reading and converting took longer than the job's timeout.
    TimedOut,
    /// The converter panicked (or, in a `panic = "abort"` build, the worker
    /// died). `locations` are source locations, never panic messages.
    Panicked { locations: Vec<String> },
}

/// A failure of the provenance or index-text phase (§6). The session still
/// converted; the import would fail at this phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PhaseFailure {
    /// `provenance` or `index`.
    pub(crate) phase: String,
    pub(crate) class: String,
}

/// The audit of one session: structure and counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionAudit {
    pub(crate) version: String,
    pub(crate) pollution: Option<TestPollution>,
    pub(crate) outcome: SessionOutcome,
    pub(crate) record_counts: BTreeMap<RecordKind, u64>,
    pub(crate) classes: Vec<RecordClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) provenance: Option<ProvenanceSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) index: Option<IndexSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) phase_failures: Vec<PhaseFailure>,
}

impl SessionAudit {
    /// An audit that ended before any record was accounted for.
    pub(crate) fn ended(
        version: String,
        pollution: Option<TestPollution>,
        outcome: SessionOutcome,
    ) -> Self {
        Self {
            version,
            pollution,
            outcome,
            record_counts: BTreeMap::new(),
            classes: Vec::new(),
            provenance: None,
            index: None,
            phase_failures: Vec::new(),
        }
    }
}

/// What the audit knows about a session before converting it.
#[derive(Debug, Clone, Default)]
pub(crate) struct ScannedSession {
    /// The line structure, for line-oriented formats.
    pub(crate) structure: Option<JsonlStructure>,
    pub(crate) version: Option<String>,
    pub(crate) pollution: PollutionFacts,
    pub(crate) provenance: RecordProvenance,
}

impl ScannedSession {
    pub(crate) fn version_or_unrecorded(&self) -> String {
        self.version.clone().unwrap_or_else(|| UNRECORDED_VERSION.to_string())
    }
}

/// Read the structure of the job's file. A failure is a parse-failure class.
pub(crate) fn scan_session(job: &AuditJob) -> Result<ScannedSession, String> {
    if job.agent == SessionFileAgent::AntiGravity && AgyStoreKind::of_path(&job.path).is_some() {
        // A conversation read from its trajectory store: its records are the
        // steps, rendered as the transcript records the converter parses and
        // filled from the transcript beside the store as the converter fills
        // them, so they are scanned like transcript lines and every step is
        // accounted for by signature.
        let (read, _) = agy_overlay::read_store_filled(&job.path)
            .map_err(|error| format!("store:{}", agy_store_error_class(&error)))?;
        return scan_rendered_records(job.agent, read.records.iter().map(|record| &record.json));
    }
    if job.agent == SessionFileAgent::Cursor
        && CursorSourceKind::of_path(&job.path)
            .is_some_and(|kind| kind != CursorSourceKind::Transcript)
    {
        // A Cursor store (the CLI's `store.db`, or one conversation of the
        // IDE's `state.vscdb`): its records are rendered as the converter
        // reads them, so each one is accounted for by signature.
        let records = CursorSessionWatcher::read_store_records(
            &job.path,
            job.sqlite_session_id.as_deref(),
            true,
        )
        .map_err(|error| format!("store:{}", error.class()))?;
        let mut scanned =
            scan_rendered_records(job.agent, records.iter().map(|record| &record.json))?;
        if let Some(cwd) = &job.store_cwd {
            scanned.pollution.add_cwd(Path::new(cwd));
        }
        observe_store_times(&mut scanned, job);
        return Ok(scanned);
    }
    if job.agent == SessionFileAgent::Windsurf {
        // A Windsurf Cascade (`cascade/<id>.pb`): its steps rendered as the
        // AntiGravity trajectory records the converter parses.
        let read = agy_trajectory::read_protobuf(&job.path)
            .map_err(|error| format!("store:{}", agy_store_error_class(&error)))?;
        return scan_rendered_records(job.agent, read.records.iter().map(|record| &record.json));
    }
    if job.agent == SessionFileAgent::CopilotChat {
        // A VS Code chat session (a flat document, or a log replayed whole):
        // its records rendered as the converter reads them.
        let records = CopilotChatSessionWatcher::read_records(&job.path)
            .map_err(|error| format!("read:{}", error.class()))?;
        return scan_rendered_records(job.agent, records.iter().map(|record| &record.json));
    }
    if job.agent == SessionFileAgent::Zed {
        // A Zed thread (one of `threads.db` or of the legacy LMDB store, or
        // a text thread): its records rendered as the converter reads them.
        let records = ZedSessionWatcher::read_records(&job.path, job.sqlite_session_id.as_deref())
            .map_err(|error| format!("store:{}", error.class()))?;
        let mut scanned =
            scan_rendered_records(job.agent, records.iter().map(|record| &record.json))?;
        if let Some(cwd) = &job.store_cwd {
            scanned.pollution.add_cwd(Path::new(cwd));
        }
        observe_store_times(&mut scanned, job);
        return Ok(scanned);
    }
    if job.agent == SessionFileAgent::Gemini && is_legacy_session_document(&job.path) {
        // A pre-0.4x Gemini CLI session document: its records are rendered as
        // the JSONL lines that replaced it, which the converter reads, so
        // every message is accounted for by signature (FSA2m class M11).
        let bytes = std::fs::read(&job.path).map_err(|error| io_class(&error))?;
        let records = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|document| legacy_session_document_records(&document));
        return match records {
            Some(records) => scan_rendered_records(job.agent, records.iter()),
            // Left for the converter, which reports it as its own failure.
            None => Ok(ScannedSession::default()),
        };
    }
    if job.sqlite_session_id.is_some() || is_sqlite_store(&job.path) {
        // A SQLite store has no lines; its records are rows the converter
        // reads. Its session row names the working directory.
        let mut scanned = ScannedSession::default();
        if let Some(cwd) = &job.store_cwd {
            scanned.pollution.add_cwd(Path::new(cwd));
        }
        scanned.version = job.store_version.as_deref().and_then(structure::version);
        observe_store_times(&mut scanned, job);
        return Ok(scanned);
    }
    let file = std::fs::File::open(&job.path).map_err(|error| io_class(&error))?;
    let structure = if reads_jsonl(job.agent, &job.path) {
        let mut structure = scan_jsonl(job.agent, std::io::BufReader::new(file))
            .map_err(|error| io_class(&error))?;
        if job.agent == SessionFileAgent::Grok {
            if let Some(summary) = grok_summary_beside(&job.path) {
                structure.provenance.observe_record(&summary);
            }
        }
        structure
    } else {
        // A single JSON document (OpenCode `storage/session/…/ses_*.json`).
        match serde_json::from_reader::<_, serde_json::Value>(std::io::BufReader::new(file)) {
            Ok(document) => {
                let structure = JsonlStructure::of_json_document(job.agent, &document);
                return Ok(ScannedSession {
                    version: structure.version,
                    pollution: structure.pollution,
                    provenance: structure.provenance,
                    structure: None,
                });
            }
            // Left for the converter, which reports it as its own failure.
            Err(_) => return Ok(ScannedSession::default()),
        }
    };
    Ok(ScannedSession {
        version: structure.version.clone(),
        pollution: structure.pollution.clone(),
        provenance: structure.provenance.clone(),
        structure: Some(structure),
    })
}

/// Take the times a store's session row records (`AuditJob::store_times_ms`)
/// into `scanned`'s provenance.
fn observe_store_times(scanned: &mut ScannedSession, job: &AuditJob) {
    for millis in &job.store_times_ms {
        scanned.provenance.observe_epoch_millis(*millis);
    }
}

/// The most of a Grok `summary.json` [`grok_summary_beside`] reads: it is a
/// few hundred bytes of metadata, so a larger file is not one.
const GROK_SUMMARY_MAX_BYTES: u64 = 1 << 20;

/// The `summary.json` Grok keeps beside a session's `chat_history.jsonl`,
/// whose records carry no time: the summary's `created_at` and `updated_at`
/// are the session's (`docs/research/Grok-Session-File-Format.md`). `None`
/// when there is none, it is not a regular file (a symlink is not followed
/// out of the session directory), or it is not a JSON object of a plausible
/// size; the provenance phase then counts the session as without
/// timestamps. Only the provenance phase reads the value, for its times and
/// git flags; nothing of it is reported.
fn grok_summary_beside(transcript: &Path) -> Option<serde_json::Value> {
    use std::io::Read as _;
    let summary = transcript.with_file_name(GROK_SUMMARY_FILE);
    let metadata = std::fs::symlink_metadata(&summary).ok()?;
    if !metadata.is_file() || metadata.len() > GROK_SUMMARY_MAX_BYTES {
        return None;
    }
    // Bounded by the read itself too, so a file that grew since its
    // metadata was read cannot make this one read more.
    let mut bytes = Vec::new();
    std::fs::File::open(&summary)
        .ok()?
        .take(GROK_SUMMARY_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > GROK_SUMMARY_MAX_BYTES {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.is_object().then_some(value)
}

/// The structure of a session whose records the audit renders as JSONL
/// lines, as its converter reads them (an AntiGravity trajectory store's
/// steps, a legacy Gemini CLI document's messages).
fn scan_rendered_records<'a>(
    agent: SessionFileAgent,
    records: impl Iterator<Item = &'a String>,
) -> Result<ScannedSession, String> {
    let mut text = String::new();
    for record in records {
        text.push_str(record);
        text.push('\n');
    }
    let structure = scan_jsonl(agent, text.as_bytes()).map_err(|error| io_class(&error))?;
    Ok(ScannedSession {
        version: structure.version.clone(),
        pollution: structure.pollution.clone(),
        provenance: structure.provenance.clone(),
        structure: Some(structure),
    })
}

fn is_sqlite_store(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "db")
}

/// A class for a trajectory store that cannot be read, without its message
/// (which names the file).
fn agy_store_error_class(error: &agy_trajectory::AgyStoreError) -> &'static str {
    use agy_trajectory::AgyStoreError;
    match error {
        AgyStoreError::NotAStore(_) => "not-a-store",
        AgyStoreError::Io { .. } => "io",
        AgyStoreError::Open { .. } => "open",
        AgyStoreError::Query { .. } => "query",
        AgyStoreError::Decrypt(_) => "undecryptable",
        AgyStoreError::Decode { .. } => "undecodable",
    }
}

/// Dry-run the import of one session (§6): parse, provenance, AHR
/// conversion, index text. `scratch` is a private directory the AHR is
/// written to and removed from.
pub(crate) async fn audit_session(
    job: &AuditJob,
    scanned: &ScannedSession,
    roots: &PollutionRoots,
    scratch: &Path,
) -> SessionAudit {
    fault_injection::inject_if_requested(&job.path);
    let version = scanned.version_or_unrecorded();
    let mut pollution = scanned.pollution.clone();
    if scanned.structure.as_ref().is_some_and(|structure| structure.lines.is_empty()) {
        // Not a converter failure: there is nothing to convert.
        return SessionAudit::ended(version, roots.classify(&pollution), SessionOutcome::Empty);
    }
    // Phase 1: parse.
    let read = tokio::time::timeout(
        Duration::from_secs(job.timeout_secs),
        read_native_session(
            &job.path,
            NativeReadOptions {
                source_agent: Some(job.agent),
                agy_data_dirs: &[],
                // AntiGravity: found next to the transcript.
                agy_database: None,
                sqlite_session_id: job.sqlite_session_id.as_deref(),
            },
        ),
    )
    .await;
    let session = match read {
        Err(_elapsed) => {
            return SessionAudit::ended(
                version,
                roots.classify(&pollution),
                SessionOutcome::TimedOut,
            );
        }
        Ok(Err(error)) => {
            // The refused file's records, by signature: what FSA2 needs to
            // reproduce the refusal.
            let (record_counts, classes) = unread_records(scanned.structure.as_ref());
            return SessionAudit {
                record_counts,
                classes,
                ..SessionAudit::ended(
                    version,
                    roots.classify(&pollution),
                    SessionOutcome::ParseFailed {
                        class: error_class(&error),
                    },
                )
            };
        }
        Ok(Ok(session)) => session,
    };
    if let Some(cwd) = session.identity.metadata_cwds.first() {
        pollution.add_cwd(cwd);
    }
    let pollution = roots.classify(&pollution);
    let (record_counts, classes) = account_records(scanned.structure.as_ref(), &session);
    if session.timeline.events.is_empty() {
        // The read found only the agent's own non-conversational records (R2
        // of Native-Session-Migration.md): nothing to convert or import, and
        // no failure. The records are still accounted for, by signature.
        return SessionAudit {
            record_counts,
            classes,
            ..SessionAudit::ended(version, pollution, SessionOutcome::Empty)
        };
    }
    let mut phase_failures = Vec::new();

    // Phase 2: provenance (§3). The import is keyed by the native id.
    let native_session_id = session
        .identity
        .metadata_session_id
        .clone()
        .or_else(|| session.identity.path_session_id.clone())
        .filter(|id| !id.trim().is_empty())
        .or_else(|| store_session_id(job.agent, &job.path, job.sqlite_session_id.as_deref()));
    let provenance = ProvenanceSummary {
        native_session_id: native_session_id.is_some(),
        cwd: !session.identity.metadata_cwds.is_empty(),
        agent_version: scanned.version.is_some(),
        timestamps: scanned.provenance.first_timestamp.is_some(),
        git_branch: scanned.provenance.has_branch,
        git_repository: scanned.provenance.has_repository,
        parent_session: has_path_parent(job.agent, &job.path),
    };
    if !provenance.native_session_id {
        phase_failures.push(PhaseFailure {
            phase: "provenance".to_string(),
            class: "no-native-session-id".to_string(),
        });
    }

    // Phase 3: AHR conversion.
    let outcome = match convert_to_ahr(&session, scratch) {
        Ok((ahr_expected, ahr_events)) => SessionOutcome::Converted {
            events: session.events.len() as u64,
            ahr_expected,
            ahr_events,
        },
        // The conversion found only the agent's own non-conversational
        // records (a Muse session's header, say, which the read passed on as
        // its session information): an empty session, as for the upload.
        Err(error) if error.downcast_ref::<EmptySession>().is_some() => SessionOutcome::Empty,
        Err(error) => SessionOutcome::ConversionFailed {
            class: error_class(&error),
        },
    };

    // Phase 4: index text (§4), from the same timeline the AHR holds.
    let (title, turns) = index_turns(job.agent, &version, &session.timeline);
    let index = measure_index(&title, &turns);
    if index.turns > 0 && index.distinct_words == 0 {
        phase_failures.push(PhaseFailure {
            phase: "index".to_string(),
            class: "text-without-words".to_string(),
        });
    }

    SessionAudit {
        version,
        pollution,
        outcome,
        record_counts,
        classes,
        provenance: Some(provenance),
        index: Some(index),
        phase_failures,
    }
}

/// Convert the session with the import pipeline
/// ([`crate::session_import::convert_native_read`], the conversion `ah
/// session import` writes), write its frames as AHR and read them back.
/// Returns the number of frames the conversion produced and the number of
/// agent events read back. The origin host is a fixed placeholder: the dry
/// run reports no provenance values.
fn convert_to_ahr(session: &NativeSessionRead, scratch: &Path) -> anyhow::Result<(u64, u64)> {
    let output = scratch.join("audit.ahr");
    // A leftover from a session that died mid-conversion.
    let _ = std::fs::remove_file(&output);
    let converted = convert_native_read(session, "audit".to_string())?;
    let expected = converted.frames.len() as u64;
    let written = write_frames_to_ahr(&converted.frames, &output);
    let read_back = written.and_then(|_| read_ahr_events(&output));
    let _ = std::fs::remove_file(&output);
    let read_back = read_back?
        .iter()
        .filter(|event| matches!(event, AhrEvent::AgentEvent { .. }))
        .count() as u64;
    Ok((expected, read_back))
}

/// What one converter event amounts to. `unpaired` is what became of it
/// when it is a tool result that completed no call: an orphan, or a result
/// whose call is outside the file.
fn event_kind(event: &SessionFileEvent, unpaired: Option<RecordKind>) -> RecordKind {
    match (&event.entry_type, unpaired) {
        (SessionEntryType::Unknown { .. }, _) => RecordKind::Unknown,
        (SessionEntryType::ToolResult { .. }, Some(kind)) => kind,
        _ => RecordKind::Converted,
    }
}

/// The kind of a record that produced events of `a` and `b`: one event that
/// reaches the timeline accounts for the record. An orphan tool result
/// reaches it too, and outranks a converted event, so that the orphans a
/// multi-block record holds (one of several results) are still counted
/// apart (FSA2 round C2). A result whose call is outside the file ranks
/// between the two: explained, but still counted apart.
fn better(a: RecordKind, b: RecordKind) -> RecordKind {
    let rank = |kind| match kind {
        RecordKind::OrphanToolResult => 0,
        RecordKind::ResultCallOutsideFile => 1,
        RecordKind::Converted => 2,
        RecordKind::Unknown => 3,
        _ => 4,
    };
    if rank(b) < rank(a) { b } else { a }
}

/// Put every record in a [`RecordKind`], grouped by signature.
pub(crate) fn account_records(
    structure: Option<&JsonlStructure>,
    session: &NativeSessionRead,
) -> (BTreeMap<RecordKind, u64>, Vec<RecordClass>) {
    // What became of each tool result that completed no call.
    let unpaired: HashMap<usize, RecordKind> = session
        .orphan_tool_results
        .iter()
        .map(|index| (*index, RecordKind::OrphanToolResult))
        .chain(
            session
                .results_with_call_outside_file
                .iter()
                .map(|index| (*index, RecordKind::ResultCallOutsideFile)),
        )
        .collect();
    let mut tally = ClassTally::default();
    match structure {
        Some(structure) => {
            let mut by_line: HashMap<u64, RecordKind> = HashMap::new();
            // Lines that produced a user prompt, to check that each Codex
            // `event_msg/user_message` follows the response item that
            // converted its prompt.
            let mut prompt_lines = std::collections::HashSet::new();
            // The call ID of each line that produced an orphan tool result,
            // and the records that produced a call.
            let mut orphan_calls: HashMap<u64, &str> = HashMap::new();
            let call_records: Vec<&str> = session
                .events
                .iter()
                .filter(|event| matches!(event.entry_type, SessionEntryType::ToolUse { .. }))
                .filter_map(|event| event.raw_json.as_deref())
                .collect();
            // The IDs of the calls the records converted to.
            let call_ids: std::collections::HashSet<&str> = session
                .events
                .iter()
                .filter_map(|event| match &event.entry_type {
                    SessionEntryType::ToolUse {
                        tool_id: Some(id), ..
                    } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            for (index, event) in session.events.iter().enumerate() {
                let Some(raw) = event.raw_json.as_deref() else {
                    continue;
                };
                let kind = event_kind(event, unpaired.get(&index).copied());
                let hash = structure::line_hash(raw);
                if matches!(event.entry_type, SessionEntryType::UserMessage { .. }) {
                    prompt_lines.insert(hash);
                }
                if let (
                    RecordKind::OrphanToolResult,
                    SessionEntryType::ToolResult { tool_id, .. },
                ) = (kind, &event.entry_type)
                {
                    orphan_calls.insert(hash, tool_id);
                }
                by_line
                    .entry(hash)
                    .and_modify(|known| *known = better(*known, kind))
                    .or_insert(kind);
            }
            let mut prompt_since_prompt_event = false;
            let rejected: std::collections::HashSet<u64> =
                session.rejected_offsets.iter().copied().collect();
            let broken = broken_threads(structure);
            // Records after the last one that produced any event: a read
            // that stopped early loses exactly this tail.
            let last_read =
                structure.lines.iter().rposition(|line| by_line.contains_key(&line.hash));
            for (index, line) in structure.lines.iter().enumerate() {
                let (kind, signature) = match line.kind {
                    LineKind::Object { signature } => {
                        let kind = match by_line.get(&line.hash) {
                            Some(kind) => *kind,
                            None if rejected.contains(&line.offset) => RecordKind::Rejected,
                            None if line.unterminated => RecordKind::Unterminated,
                            None => RecordKind::NoEvent,
                        };
                        let info = &structure.signatures[signature];
                        if prompt_lines.contains(&line.hash) {
                            prompt_since_prompt_event = true;
                        }
                        // The structural context FSA2 needs to reproduce a
                        // lost record: its `parentUuid` chain leads to a
                        // record the file does not hold, and/or it lies in
                        // the tail after the last record that was read. And
                        // the converter's reason when it skips the record by
                        // design: for a prompt's UI copy, also whether the
                        // prompt it copies converted before it.
                        let mut context = String::new();
                        if kind == RecordKind::ResultCallOutsideFile {
                            // The source names the record that held the call,
                            // and the file does not hold it (FSA2m): another
                            // transcript, or a record the agent removed.
                            if broken[index] {
                                context.push_str(" parentUuid-chain=broken");
                            }
                            context.push_str(" call=outside-file");
                        }
                        if kind == RecordKind::OrphanToolResult {
                            // Where the call is (FSA2 class 8): converted, but
                            // it already took another result with its ID (a
                            // duplicate result); in a block of a record that
                            // converted to another call (the reader skipped
                            // it); or in no record that produced a call
                            // (another file).
                            if broken[index] {
                                context.push_str(" parentUuid-chain=broken");
                            }
                            if let Some(call) = orphan_calls.get(&line.hash) {
                                let quoted = format!("\"{call}\"");
                                context.push_str(if call_ids.contains(call) {
                                    " call=already-paired"
                                } else if call_records.iter().any(|raw| raw.contains(&quoted)) {
                                    " call=unread-block"
                                } else {
                                    " call=absent"
                                });
                            }
                        }
                        let mut kind = kind;
                        if kind == RecordKind::NoEvent {
                            if broken[index] {
                                context.push_str(" parentUuid-chain=broken");
                            }
                            if last_read.is_some_and(|last| index > last) {
                                context.push_str(" position=after-last-read");
                            }
                        }
                        // A record the converter does not convert by design
                        // is `ignored`, under its reason, whatever the
                        // markers above say: had the read lost it, it would
                        // have nothing to convert anyway, and the records a
                        // loss would cost show up as `no-event` without a
                        // reason. The one exception is a prompt's UI copy
                        // that no converted prompt came before (`paired=no`):
                        // the copy is fine, but it says that a prompt was
                        // lost, so it stays `no-event`.
                        //
                        // A record the agent wrote again whole
                        // (`duplicate-record`) is `ignored` whatever its line
                        // maps to: events are matched to lines by the line's
                        // hash, and an identical copy shares its first copy's
                        // hash, so it would otherwise inherit the first
                        // copy's `converted`.
                        if let Some(reason) = line.ignored_reason.filter(|reason| {
                            matches!(kind, RecordKind::NoEvent | RecordKind::Unknown)
                                || *reason == IgnoredRecordReason::DuplicateRecord.as_str()
                        }) {
                            context.push_str(" reason=");
                            context.push_str(reason);
                            let mut unpaired = false;
                            if reason == CodexNoEventReason::UserMessageEvent.as_str() {
                                unpaired = !prompt_since_prompt_event;
                                context.push_str(if unpaired {
                                    " paired=no"
                                } else {
                                    " paired=yes"
                                });
                                prompt_since_prompt_event = false;
                            }
                            if !unpaired {
                                kind = RecordKind::Ignored;
                            }
                        }
                        if !context.is_empty() {
                            let mut info = info.clone();
                            info.signature.push_str(&context);
                            tally.add(kind, Some(&info));
                            continue;
                        }
                        (kind, Some(info))
                    }
                    _ if line.unterminated => (RecordKind::Unterminated, None),
                    LineKind::Malformed => (RecordKind::Malformed, None),
                    LineKind::NotAnObject => (RecordKind::NotAnObject, None),
                };
                tally.add(kind, signature);
            }
        }
        None => {
            for (index, event) in session.events.iter().enumerate() {
                let kind = event_kind(event, unpaired.get(&index).copied());
                if kind == RecordKind::Converted {
                    tally.add(kind, None);
                } else {
                    tally.add(kind, Some(&signature_of_raw(event.raw_json.as_deref())));
                }
            }
        }
    }
    tally.finish()
}

/// For each line, whether its `parentUuid` chain reaches a parent the file
/// does not hold (a resumed, forked or compacted Claude Code session starts
/// that way). Lines outside a threaded transcript are `false`.
fn broken_threads(structure: &JsonlStructure) -> Vec<bool> {
    let parent_of: HashMap<u64, Option<u64>> = structure
        .lines
        .iter()
        .filter_map(|line| line.thread)
        .map(|link| (link.uuid, link.parent))
        .collect();
    let mut memo: HashMap<u64, bool> = HashMap::new();
    let mut broken = |start: u64| -> bool {
        // Walk up, bounded by the number of records (a cycle ends the walk).
        let mut path = Vec::new();
        let mut current = start;
        let verdict = loop {
            if let Some(known) = memo.get(&current) {
                break *known;
            }
            if path.len() > parent_of.len() || path.contains(&current) {
                break false;
            }
            path.push(current);
            match parent_of.get(&current) {
                None => break true,
                Some(None) => break false,
                Some(Some(parent)) => current = *parent,
            }
        };
        for uuid in path {
            memo.insert(uuid, verdict);
        }
        verdict
    };
    structure
        .lines
        .iter()
        .map(|line| line.thread.and_then(|link| link.parent).is_some_and(&mut broken))
        .collect()
}

/// The classes of a session the read refused: every record, `unread`, by
/// signature, so the refused file's structure can be reproduced.
pub(crate) fn unread_records(
    structure: Option<&JsonlStructure>,
) -> (BTreeMap<RecordKind, u64>, Vec<RecordClass>) {
    let mut tally = ClassTally::default();
    for line in structure.map(|structure| structure.lines.as_slice()).unwrap_or_default() {
        match line.kind {
            LineKind::Object { signature } => {
                let structure = structure.expect("lines come from a structure");
                tally.add(RecordKind::Unread, Some(&structure.signatures[signature]));
            }
            _ if line.unterminated => tally.add(RecordKind::Unterminated, None),
            LineKind::Malformed => tally.add(RecordKind::Malformed, None),
            LineKind::NotAnObject => tally.add(RecordKind::NotAnObject, None),
        }
    }
    tally.finish()
}

#[derive(Default)]
struct ClassTally {
    counts: BTreeMap<RecordKind, u64>,
    classes: BTreeMap<(RecordKind, String), RecordClass>,
}

impl ClassTally {
    fn add(&mut self, kind: RecordKind, signature: Option<&SignatureInfo>) {
        *self.counts.entry(kind).or_default() += 1;
        if kind == RecordKind::Converted {
            return;
        }
        let name = match (kind, signature) {
            (_, Some(info)) => info.signature.clone(),
            (RecordKind::Malformed, None) => "malformed-json".to_string(),
            (RecordKind::NotAnObject, None) => "not-an-object".to_string(),
            (_, None) => "<unparseable>".to_string(),
        };
        let class = self.classes.entry((kind, name.clone())).or_insert_with(|| RecordClass {
            kind,
            signature: name,
            fields: Vec::new(),
            fields_truncated: false,
            records: 0,
        });
        class.records += 1;
        if let Some(info) = signature {
            if class.fields.is_empty() {
                class.fields = info.fields.iter().cloned().collect();
                class.fields_truncated = info.fields_truncated;
            }
        }
    }

    fn finish(self) -> (BTreeMap<RecordKind, u64>, Vec<RecordClass>) {
        (self.counts, self.classes.into_values().collect())
    }
}

/// A failure class from an error chain: never its message, which names
/// paths and may quote a record.
pub(crate) fn error_class(error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(read) = cause.downcast_ref::<NativeReadError>() {
            return format!("read:{}", read.failure.as_str());
        }
        // The conversion's R2 refusal (FSA2m, m1-mini: it was `other`, which
        // told nothing about the 228 sessions it refused).
        if let Some(refusal) = cause.downcast_ref::<NoConversationEvents>() {
            return format!("convert:{}", refusal.class());
        }
    }
    for cause in error.chain() {
        if let Some(watcher) = cause.downcast_ref::<SessionWatcherError>() {
            let variant = match watcher {
                SessionWatcherError::FileNotFound(_) => "file-not-found",
                SessionWatcherError::Io(_) => "io",
                SessionWatcherError::JsonParse { .. } => "json-parse",
                SessionWatcherError::UnsupportedAgent(_) => "unsupported-agent",
                SessionWatcherError::Stopped => "stopped",
                SessionWatcherError::ChannelClosed => "channel-closed",
                SessionWatcherError::Timeout => "timeout",
            };
            return format!("watcher:{variant}");
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return io_class(io);
        }
    }
    "other".to_string()
}

fn io_class(error: &std::io::Error) -> String {
    format!("io:{:?}", error.kind())
}

/// A test-only way to make the audit of one file panic, abort or crash,
/// compiled into every build and inert unless `AH_SESSION_AUDIT_FAULT` is
/// set.
///
/// `ah session-file audit` promises that a panicking converter costs one
/// file, not the run. No input is known that makes a converter panic (each
/// one found is fixed, FSA2), so the integration test
/// `crates/ah-cli/tests/session_file_audit.rs` plants one: it sets
/// `AH_SESSION_AUDIT_FAULT` to `<mode>:<marker>`, and the audit of a file
/// containing `<marker>` fails the way a converter bug would:
///
/// - `panic`: panics. The panic message deliberately quotes the record, as a
///   real slicing panic would, so the test also proves that panic messages
///   never reach a report.
/// - `abort`: aborts the worker process (a fail-fast on Windows), as an
///   allocation failure or a panic while panicking does.
/// - `segfault`: writes through an invalid pointer, as a fault in C code
///   (SQLite, SQLCipher) would: `SIGSEGV`, or an access violation on
///   Windows.
/// - `stack-overflow`: recurses until the stack overflows.
/// - `unguarded-segfault`: first takes away the worker's own guards against
///   Windows Error Reporting (its error mode and exception filter, see
///   `crash_dumps`), then faults, to show that the parent's job object
///   alone keeps WER away; elsewhere it is `segfault`.
///
/// Every crash mode is reported as a dead worker, and none may leave a core
/// dump or a WER dump of the worker's memory.
///
/// Two more modes crash the *parent* instead, while it plans the audit
/// ([`inject_while_planning_if_requested`], called by discovery for each
/// session file it plans, so with the stores it listed in memory):
///
/// - `planning-segfault`: writes through an invalid pointer, as a fault in
///   the SQLite code that lists a store's sessions would.
/// - `planning-abort`: aborts the parent (a fail-fast on Windows).
///
/// The parent has no worker to report it, so the audit ends with the crash;
/// it must still leave no core dump or WER dump of the parent's memory. The
/// worker ignores these two modes, and the parent ignores the others.
pub(crate) mod fault_injection {
    use std::path::Path;

    /// `<mode>:<marker>`, several separated by `;`.
    pub(crate) const FAULT_ENV: &str = "AH_SESSION_AUDIT_FAULT";

    /// Worker side: run each worker mode whose marker `path` contains.
    pub(crate) fn inject_if_requested(path: &Path) {
        for_each_requested(path, |mode, line| match mode {
            "panic" => panic!("injected session-file audit fault on record {line}"),
            "abort" => std::process::abort(),
            "segfault" => write_through_an_invalid_pointer(),
            "stack-overflow" => {
                std::hint::black_box(overflow_the_stack(0));
            }
            "unguarded-segfault" => {
                #[cfg(windows)]
                super::super::crash_dumps::drop_in_process_guards();
                write_through_an_invalid_pointer();
            }
            _ => {}
        });
    }

    /// Parent side, during discovery: run each `planning-*` mode whose
    /// marker `path` contains.
    pub(crate) fn inject_while_planning_if_requested(path: &Path) {
        for_each_requested(path, |mode, _line| match mode {
            "planning-segfault" => write_through_an_invalid_pointer(),
            "planning-abort" => std::process::abort(),
            _ => {}
        });
    }

    /// Call `fault(mode, line)` for each `<mode>:<marker>` directive of
    /// [`FAULT_ENV`] whose marker is on a line of `path`, with the first
    /// such line. Does nothing (reads no file) unless the variable is set.
    fn for_each_requested(path: &Path, mut fault: impl FnMut(&str, &str)) {
        let Ok(spec) = std::env::var(FAULT_ENV) else {
            return;
        };
        let Ok(content) = std::fs::read(path) else {
            return;
        };
        let content = String::from_utf8_lossy(&content);
        for directive in spec.split(';') {
            let Some((mode, marker)) = directive.split_once(':') else {
                continue;
            };
            if marker.is_empty() {
                continue;
            }
            if let Some(line) = content.lines().find(|line| line.contains(marker)) {
                fault(mode, line);
            }
        }
    }

    /// Fault the way invalid memory access in C code does.
    fn write_through_an_invalid_pointer() {
        // Not null: the standard library's debug assertions would catch a
        // null pointer and abort before the write. Address 16 is in the
        // first page, which no platform maps.
        let invalid = std::ptr::without_provenance_mut::<u8>(16);
        // SAFETY: none; this is undefined behaviour on purpose, and the
        // process dies of it (SIGSEGV, or an access violation), which is
        // what the test checks. Reached only when the test sets
        // `AH_SESSION_AUDIT_FAULT`.
        unsafe { std::ptr::write_volatile(invalid, 0) };
    }

    /// Recurse with a frame the optimiser cannot drop until the stack
    /// overflows. `black_box(true)` keeps the recursion conditional to the
    /// compiler, so it is neither a loop nor `unconditional_recursion`.
    #[inline(never)]
    fn overflow_the_stack(depth: u64) -> u64 {
        let frame = std::hint::black_box([depth; 64]);
        if std::hint::black_box(true) {
            overflow_the_stack(depth + 1).wrapping_add(frame[(depth % 64) as usize])
        } else {
            frame[0]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_agents::session_identity::SourceIdentity;
    use ah_core::{AgentType, ObservedEventTimeline, SessionMetadata};

    fn event(entry_type: SessionEntryType, raw: &str) -> SessionFileEvent {
        let mut event = SessionFileEvent::new("e".into(), entry_type, 0, AgentType::Grok);
        event.raw_json = Some(raw.to_string());
        event
    }

    fn session(
        events: Vec<SessionFileEvent>,
        orphans: Vec<usize>,
        rejected: Vec<u64>,
    ) -> NativeSessionRead {
        NativeSessionRead::for_audit_test(
            SessionFileAgent::Grok,
            events,
            ObservedEventTimeline::new(
                AgentType::Grok,
                SessionMetadata::new(String::new(), PathBuf::new()),
            ),
            orphans,
            rejected,
            SourceIdentity::default(),
        )
    }

    fn job(agent: SessionFileAgent, path: &Path) -> AuditJob {
        AuditJob {
            agent,
            path: path.to_path_buf(),
            sqlite_session_id: None,
            store_cwd: None,
            store_version: None,
            store_times_ms: Vec::new(),
            timeout_secs: 60,
        }
    }

    /// Grok's transcript records no time; the `summary.json` beside it does,
    /// and a session without one has none.
    #[test]
    #[serial_test::parallel(env)]
    fn grok_sessions_take_their_times_from_the_summary_beside_them() {
        let dir = tempfile::tempdir().expect("temp dir");
        let transcript = dir.path().join("chat_history.jsonl");
        std::fs::write(&transcript, "{\"type\":\"user\",\"content\":\"hi\"}\n").expect("write");
        let scanned = scan_session(&job(SessionFileAgent::Grok, &transcript)).expect("scan");
        assert_eq!(scanned.provenance.first_timestamp, None);

        std::fs::write(
            dir.path().join(GROK_SUMMARY_FILE),
            r#"{"info": {"id": "s"}, "created_at": "2026-06-29T13:42:28Z",
                "updated_at": "2026-06-29T13:42:38Z", "num_messages": 1, "num_chat_messages": 1}"#,
        )
        .expect("write summary");
        let scanned = scan_session(&job(SessionFileAgent::Grok, &transcript)).expect("scan");
        assert_eq!(
            scanned.provenance.first_timestamp.map(|time| time.to_rfc3339()),
            Some("2026-06-29T13:42:28+00:00".to_string())
        );
        assert_eq!(
            scanned.provenance.last_timestamp.map(|time| time.to_rfc3339()),
            Some("2026-06-29T13:42:38+00:00".to_string())
        );
        // Another agent's transcript does not read a Grok summary.
        let scanned = scan_session(&job(SessionFileAgent::Copilot, &transcript)).expect("scan");
        assert_eq!(scanned.provenance.first_timestamp, None);

        // A summary too large to be one is not read.
        let padding = " ".repeat(GROK_SUMMARY_MAX_BYTES as usize);
        std::fs::write(
            dir.path().join(GROK_SUMMARY_FILE),
            format!(r#"{{"created_at": "2026-06-29T13:42:28Z"{padding}}}"#),
        )
        .expect("write an oversized summary");
        let scanned = scan_session(&job(SessionFileAgent::Grok, &transcript)).expect("scan");
        assert_eq!(scanned.provenance.first_timestamp, None);
    }

    /// A `summary.json` that is a symlink is not followed: it could point
    /// anywhere outside the session directory.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_symlinked_grok_summary_is_not_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let transcript = dir.path().join("chat_history.jsonl");
        std::fs::write(&transcript, "{\"type\":\"user\",\"content\":\"hi\"}\n").expect("write");
        let elsewhere = dir.path().join("elsewhere.json");
        std::fs::write(&elsewhere, r#"{"created_at": "2026-06-29T13:42:28Z"}"#).expect("write");
        std::os::unix::fs::symlink(&elsewhere, dir.path().join(GROK_SUMMARY_FILE))
            .expect("symlink the summary");
        let scanned = scan_session(&job(SessionFileAgent::Grok, &transcript)).expect("scan");
        assert_eq!(scanned.provenance.first_timestamp, None);
    }

    /// A SQLite store session's times come with its job, from its row.
    #[test]
    #[serial_test::parallel(env)]
    fn store_sessions_take_their_times_from_the_job() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = dir.path().join("sessions.db");
        std::fs::write(&store, b"SQLite format 3\0").expect("write");
        let mut store_job = job(SessionFileAgent::Goose, &store);
        store_job.sqlite_session_id = Some("s".to_string());
        assert_eq!(
            scan_session(&store_job).expect("scan").provenance.first_timestamp,
            None
        );
        store_job.store_times_ms = vec![1_740_823_000_000, 1_740_823_005_000];
        let provenance = scan_session(&store_job).expect("scan").provenance;
        assert_eq!(
            provenance.first_timestamp.map(|time| time.timestamp_millis()),
            Some(1_740_823_000_000)
        );
        assert_eq!(
            provenance.last_timestamp.map(|time| time.timestamp_millis()),
            Some(1_740_823_005_000)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_line_lands_in_exactly_one_kind() {
        let user = r#"{"type":"user","content":"a"}"#;
        let lost = r#"{"type":"lost_kind","content":"s"}"#;
        let odd = r#"{"type":"odd"}"#;
        let result = r#"{"type":"tool_result","tool_call_id":"x"}"#;
        let system = r#"{"type":"system","content":"s"}"#;
        let rejected = r#"{"type":"assistant","tool_calls":5}"#;
        let input = format!(
            "{user}\n{lost}\n{system}\n{odd}\n{result}\n{rejected}\nnot json\n[1]\n{{\"type\":\"user\""
        );
        let structure =
            scan_jsonl(SessionFileAgent::Grok, input.as_bytes()).expect("scan synthetic input");
        let rejected_offset = structure.lines[5].offset;
        let session = session(
            vec![
                event(
                    SessionEntryType::UserMessage {
                        content: "a".into(),
                    },
                    user,
                ),
                event(
                    SessionEntryType::Unknown {
                        description: "odd".into(),
                    },
                    odd,
                ),
                event(
                    SessionEntryType::ToolResult {
                        tool_id: "x".into(),
                        content: String::new(),
                        is_error: false,
                    },
                    result,
                ),
            ],
            vec![2],
            vec![rejected_offset],
        );
        let (counts, classes) = account_records(Some(&structure), &session);
        let expected: BTreeMap<RecordKind, u64> = [
            (RecordKind::Converted, 1),
            (RecordKind::NoEvent, 1),
            (RecordKind::Unknown, 1),
            (RecordKind::Ignored, 1),
            (RecordKind::OrphanToolResult, 1),
            (RecordKind::Rejected, 1),
            (RecordKind::Malformed, 1),
            (RecordKind::NotAnObject, 1),
            (RecordKind::Unterminated, 1),
        ]
        .into_iter()
        .collect();
        assert_eq!(counts, expected);
        let no_event = classes
            .iter()
            .find(|class| class.kind == RecordKind::NoEvent)
            .expect("no-event class");
        assert_eq!(no_event.signature, "type=lost_kind");
        assert_eq!(
            no_event.fields,
            vec!["content".to_string(), "type".to_string()]
        );
        let ignored = classes
            .iter()
            .find(|class| class.kind == RecordKind::Ignored)
            .expect("ignored class");
        assert_eq!(ignored.signature, "type=system reason=instructions");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_line_with_any_converted_event_is_converted() {
        let line = r#"{"type":"assistant","content":"a","tool_calls":[]}"#;
        let structure = scan_jsonl(SessionFileAgent::Grok, format!("{line}\n").as_bytes())
            .expect("scan synthetic input");
        let session = session(
            vec![
                event(
                    SessionEntryType::Unknown {
                        description: "x".into(),
                    },
                    line,
                ),
                event(
                    SessionEntryType::AgentMessage {
                        content: "a".into(),
                        is_thinking: false,
                    },
                    line,
                ),
            ],
            vec![],
            vec![],
        );
        let (counts, classes) = account_records(Some(&structure), &session);
        assert_eq!(counts.get(&RecordKind::Converted), Some(&1));
        assert!(classes.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn without_lines_each_event_is_a_record() {
        let session = session(
            vec![
                event(
                    SessionEntryType::UserMessage {
                        content: "a".into(),
                    },
                    "{}",
                ),
                event(
                    SessionEntryType::Unknown {
                        description: "x".into(),
                    },
                    r#"{"type":"compaction","text":"SECRET"}"#,
                ),
            ],
            vec![],
            vec![],
        );
        let (counts, classes) = account_records(None, &session);
        assert_eq!(counts.get(&RecordKind::Converted), Some(&1));
        assert_eq!(classes.len(), 1);
        assert_eq!(classes[0].signature, "type=compaction");
        assert_eq!(
            classes[0].fields,
            vec!["text".to_string(), "type".to_string()]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn lost_records_under_a_missing_parent_are_marked_broken() {
        let lines = [
            r#"{"type":"user","uuid":"a","parentUuid":null}"#,
            r#"{"type":"assistant","uuid":"b","parentUuid":"a"}"#,
            r#"{"type":"user","uuid":"c","parentUuid":"not-in-file"}"#,
            r#"{"type":"assistant","uuid":"d","parentUuid":"c"}"#,
            r#"{"type":"user","uuid":"e","parentUuid":"a"}"#,
        ];
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, input.as_bytes())
            .expect("scan synthetic input");
        assert_eq!(
            broken_threads(&structure),
            vec![false, false, true, true, false]
        );
        // `a` and `e` produced events; `b` is lost with an intact chain, `c`
        // and `d` under a missing parent. None is after the last read record.
        let user = |line: &str| {
            event(
                SessionEntryType::UserMessage {
                    content: "x".into(),
                },
                line,
            )
        };
        let session = session(vec![user(lines[0]), user(lines[4])], vec![], vec![]);
        let (_, classes) = account_records(Some(&structure), &session);
        let signatures: Vec<(&str, u64)> =
            classes.iter().map(|class| (class.signature.as_str(), class.records)).collect();
        assert_eq!(
            signatures,
            vec![
                ("type=assistant", 1),
                ("type=assistant parentUuid-chain=broken", 1),
                ("type=user parentUuid-chain=broken", 1),
            ]
        );
    }

    /// FSA2 class 8: an orphan tool result says where its call is, so a
    /// rerun on the fleet tells a call in another file from one the reader
    /// skipped inside a record that converted to another call, and both from
    /// a duplicate result whose call converted and took the first one.
    #[test]
    #[serial_test::parallel(env)]
    fn orphan_tool_results_say_where_their_call_is() {
        let lines = [
            r#"{"type":"user","uuid":"r1","parentUuid":"in-the-parent-file","id":"toolu_gone"}"#,
            r#"{"type":"assistant","uuid":"a1","parentUuid":null,"ids":["toolu_seen","toolu_skipped"]}"#,
            r#"{"type":"user","uuid":"r2","parentUuid":"a1","id":"toolu_skipped"}"#,
            r#"{"type":"user","uuid":"r3","parentUuid":"a1","id":"toolu_seen"}"#,
            r#"{"type":"user","uuid":"r4","parentUuid":"r3","id":"toolu_seen","copy":true}"#,
        ];
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, input.as_bytes())
            .expect("scan synthetic input");
        let result = |id: &str, line: &str| {
            event(
                SessionEntryType::ToolResult {
                    tool_id: id.into(),
                    content: String::new(),
                    is_error: false,
                },
                line,
            )
        };
        let session = session(
            vec![
                result("toolu_gone", lines[0]),
                event(
                    SessionEntryType::ToolUse {
                        tool_name: "Bash".into(),
                        tool_id: Some("toolu_seen".into()),
                        args: serde_json::Value::Null,
                    },
                    lines[1],
                ),
                result("toolu_skipped", lines[2]),
                result("toolu_seen", lines[3]),
                result("toolu_seen", lines[4]),
            ],
            vec![0, 2, 4],
            vec![],
        );
        let (counts, classes) = account_records(Some(&structure), &session);
        assert_eq!(counts.get(&RecordKind::OrphanToolResult), Some(&3));
        let signatures: Vec<(&str, u64)> =
            classes.iter().map(|class| (class.signature.as_str(), class.records)).collect();
        assert_eq!(
            signatures,
            vec![
                ("type=user call=already-paired", 1),
                ("type=user call=unread-block", 1),
                ("type=user parentUuid-chain=broken call=absent", 1),
            ]
        );
        assert!(
            !RecordKind::OrphanToolResult.is_unaccounted(),
            "the AHR keeps an orphan result"
        );
    }

    /// FSA2 round C2: a record with several results, of which one pairs with
    /// its call and one with nothing, still counts as an orphan tool result.
    /// The paired result accounts for the record in the AHR, but so does the
    /// orphan, and the audit counts orphans apart; ranking the record as
    /// converted would hide the orphan.
    #[test]
    #[serial_test::parallel(env)]
    fn a_record_with_a_paired_and_an_orphan_result_counts_as_an_orphan() {
        let lines = [
            r#"{"type":"assistant","uuid":"a1","parentUuid":null,"ids":["toolu_seen"]}"#,
            r#"{"type":"user","uuid":"r1","parentUuid":"a1","ids":["toolu_seen","toolu_gone"]}"#,
        ];
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, input.as_bytes())
            .expect("scan synthetic input");
        let result = |id: &str| {
            event(
                SessionEntryType::ToolResult {
                    tool_id: id.into(),
                    content: String::new(),
                    is_error: false,
                },
                lines[1],
            )
        };
        let session = session(
            vec![
                event(
                    SessionEntryType::ToolUse {
                        tool_name: "Bash".into(),
                        tool_id: Some("toolu_seen".into()),
                        args: serde_json::Value::Null,
                    },
                    lines[0],
                ),
                result("toolu_seen"),
                result("toolu_gone"),
            ],
            vec![2],
            vec![],
        );
        let (counts, classes) = account_records(Some(&structure), &session);
        assert_eq!(counts.get(&RecordKind::OrphanToolResult), Some(&1));
        assert_eq!(counts.get(&RecordKind::Converted), Some(&1));
        let signatures: Vec<&str> = classes.iter().map(|class| class.signature.as_str()).collect();
        assert_eq!(signatures, vec!["type=user call=absent"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn records_lost_after_the_last_read_one_are_marked_as_the_tail() {
        let lines = [
            r#"{"type":"user","content":"a"}"#,
            r#"{"type":"assistant","content":"b"}"#,
            r#"{"type":"assistant","content":"c"}"#,
        ];
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let structure =
            scan_jsonl(SessionFileAgent::Grok, input.as_bytes()).expect("scan synthetic input");
        let session = session(
            vec![event(
                SessionEntryType::UserMessage {
                    content: "a".into(),
                },
                lines[0],
            )],
            vec![],
            vec![],
        );
        let (_, classes) = account_records(Some(&structure), &session);
        assert_eq!(classes.len(), 1);
        assert_eq!(
            classes[0].signature,
            "type=assistant position=after-last-read"
        );
        assert_eq!(classes[0].records, 2);
    }

    /// FSA2 classes 1, 6 and 7: a Codex record the converter skips by design
    /// is reported with the converter's reason, and a prompt's UI copy
    /// (`event_msg/user_message`) says whether the response item before it
    /// converted the prompt. `paired=no` would be a lost prompt.
    #[test]
    #[serial_test::parallel(env)]
    fn codex_records_skipped_by_design_carry_the_converters_reason() {
        let prompt = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"a"}]}}"#;
        let copied = r#"{"type":"event_msg","payload":{"type":"user_message","message":"a"}}"#;
        let uncopied = r#"{"type":"event_msg","payload":{"type":"user_message","message":"b"}}"#;
        let metadata =
            r#"{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}"#;
        let context = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context><cwd>/w</cwd></environment_context>"}]}}"#;
        let answer = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"c"}]}}"#;
        let input: String = [prompt, copied, uncopied, metadata, context, answer]
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        let structure =
            scan_jsonl(SessionFileAgent::Codex, input.as_bytes()).expect("scan synthetic input");
        let session = session(
            vec![
                event(
                    SessionEntryType::UserMessage {
                        content: "a".into(),
                    },
                    prompt,
                ),
                event(
                    SessionEntryType::AgentMessage {
                        content: "c".into(),
                        is_thinking: false,
                    },
                    answer,
                ),
            ],
            vec![],
            vec![],
        );
        let (counts, classes) = account_records(Some(&structure), &session);
        assert_eq!(counts.get(&RecordKind::Converted), Some(&2));
        // Skipped by design: `ignored`. The prompt copy that no converted
        // prompt came before may be a lost prompt, and stays `no-event`.
        assert_eq!(counts.get(&RecordKind::Ignored), Some(&3));
        assert_eq!(counts.get(&RecordKind::NoEvent), Some(&1));
        let mut signatures: Vec<(&str, &str)> = classes
            .iter()
            .map(|class| (class.kind.as_str(), class.signature.as_str()))
            .collect();
        signatures.sort_unstable();
        assert_eq!(
            signatures,
            vec![
                (
                    "ignored",
                    "payload.content[].type=input_text payload.role=user payload.type=message \
                     type=response_item reason=environment-context"
                ),
                (
                    "ignored",
                    "payload.type=user_message type=event_msg reason=user-message-event paired=yes"
                ),
                (
                    "ignored",
                    "type=inter_agent_communication_metadata reason=inter-agent-metadata"
                ),
                (
                    "no-event",
                    "payload.type=user_message type=event_msg reason=user-message-event paired=no"
                ),
            ]
        );
    }

    /// FSA2 round E, FSA1 class 10: a Claude Code record the reader knows and
    /// does not convert (handed on as an `Unknown` event that keeps its raw
    /// line) is `ignored` under the reader's reason; a record type, a system
    /// subtype or an attachment kind the reader does not know stays
    /// `unknown`. A Codex turn marker carried as `Unknown` is `ignored` too.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_records_not_converted_by_design_are_ignored_not_unknown() {
        let unknown = |raw: &str| {
            event(
                SessionEntryType::Unknown {
                    description: "x".into(),
                },
                raw,
            )
        };
        let claude = [
            r#"{"type":"ai-title","aiTitle":"t","sessionId":"s"}"#,
            r#"{"type":"queue-operation","operation":"enqueue","content":"c"}"#,
            r#"{"type":"system","subtype":"turn_duration","durationMs":1,"uuid":"s"}"#,
            r#"{"type":"attachment","attachment":{"type":"total_tokens_reminder"},"uuid":"t"}"#,
            r#"{"type":"future-record"}"#,
            r#"{"type":"system","subtype":"future_subtype","uuid":"f"}"#,
            r#"{"type":"attachment","attachment":{"type":"future_kind"},"uuid":"k"}"#,
        ];
        let input: String = claude.iter().map(|line| format!("{line}\n")).collect();
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, input.as_bytes())
            .expect("scan synthetic input");
        let claude_session = session(
            claude.iter().map(|raw| unknown(raw)).collect(),
            vec![],
            vec![],
        );
        let (counts, classes) = account_records(Some(&structure), &claude_session);
        assert_eq!(counts.get(&RecordKind::Ignored), Some(&4), "{classes:?}");
        assert_eq!(counts.get(&RecordKind::Unknown), Some(&3), "{classes:?}");
        let mut ignored: Vec<&str> = classes
            .iter()
            .filter(|class| class.kind == RecordKind::Ignored)
            .map(|class| class.signature.as_str())
            .collect();
        ignored.sort_unstable();
        assert_eq!(
            ignored,
            vec![
                "attachment.type=total_tokens_reminder type=attachment reason=runtime-state",
                "subtype=turn_duration type=system reason=ui-notice",
                "type=ai-title reason=session-metadata",
                "type=queue-operation reason=queue-log",
            ]
        );

        let codex =
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"x"}}"#;
        let structure = scan_jsonl(SessionFileAgent::Codex, format!("{codex}\n").as_bytes())
            .expect("scan synthetic input");
        let session = session(vec![unknown(codex)], vec![], vec![]);
        let (counts, classes) = account_records(Some(&structure), &session);
        assert_eq!(counts.get(&RecordKind::Ignored), Some(&1), "{classes:?}");
        assert_eq!(
            classes[0].signature,
            "payload.type=task_complete type=event_msg reason=turn-boundary"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_refused_session_reports_its_records_as_unread() {
        let input = "{\"type\":\"summary\"}\nnot json\n";
        let structure = scan_jsonl(SessionFileAgent::ClaudeCode, input.as_bytes()).expect("scan");
        let (counts, classes) = unread_records(Some(&structure));
        assert_eq!(counts.get(&RecordKind::Unread), Some(&1));
        assert_eq!(counts.get(&RecordKind::Malformed), Some(&1));
        assert!(
            classes
                .iter()
                .any(|class| class.kind == RecordKind::Unread && class.signature == "type=summary")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn error_classes_never_carry_messages() {
        let error = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "/home/u/SECRET",
        ))
        .context("reading /home/u/SECRET");
        assert_eq!(error_class(&error), "io:PermissionDenied");
        assert_eq!(error_class(&anyhow::anyhow!("SECRET")), "other");
        // The conversion's refusal of a session without conversation events
        // is classed by structure, never by its message, which names the
        // path.
        let refusal = |unrecognized_records| {
            anyhow::Error::new(NoConversationEvents {
                agent: SessionFileAgent::Grok,
                path: PathBuf::from("/home/u/SECRET/chat_history.jsonl"),
                native_records: 2,
                unrecognized_records,
            })
        };
        assert_eq!(
            error_class(&refusal(1)),
            "convert:no-conversation-events:unrecognized-records"
        );
        assert_eq!(
            error_class(&refusal(0).context("converting /home/u/SECRET")),
            "convert:no-conversation-events:all-known-records"
        );
    }

    /// Muse campaign M5: the dry-run import of the real-binary Muse fixtures
    /// (`crates/ah-agents/tests/fixtures/muse/1.4.8/`, invented content)
    /// converts every session without a failure: the version comes from the
    /// log, the session id and working directory from its header, every
    /// line (transaction frames included) is converted or ignored for a
    /// documented reason, none is unknown or lost, and the AHR read back
    /// holds every event the timeline should yield.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn muse_fixture_sessions_audit_clean() {
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../ah-agents/tests/fixtures/muse/1.4.8");
        let roots = PollutionRoots::with_extra_temporary_roots(Vec::new());
        for name in ["echo", "tools"] {
            let job = job(
                SessionFileAgent::Muse,
                &fixtures.join(name).join("session.jsonl"),
            );
            let scanned = scan_session(&job).expect("scan the Muse fixture");
            assert_eq!(scanned.version.as_deref(), Some("1.4.8"), "{name}");
            let scratch = tempfile::tempdir().expect("scratch");
            let audit = audit_session(&job, &scanned, &roots, scratch.path()).await;
            assert!(
                matches!(
                    audit.outcome,
                    SessionOutcome::Converted { ahr_expected, ahr_events, .. }
                        if ahr_expected == ahr_events && ahr_events > 0
                ),
                "{name}: {:?}",
                audit.outcome
            );
            assert!(
                audit.phase_failures.is_empty(),
                "{name}: {:?}",
                audit.phase_failures
            );
            let provenance = audit.provenance.expect("provenance");
            assert!(provenance.native_session_id && provenance.cwd && provenance.agent_version);
            for kind in [
                RecordKind::Unknown,
                RecordKind::NoEvent,
                RecordKind::OrphanToolResult,
            ] {
                assert_eq!(
                    audit.record_counts.get(&kind).copied().unwrap_or(0),
                    0,
                    "{name}: {kind:?} records: {:?}",
                    audit.record_counts
                );
            }
            assert!(audit.record_counts.get(&RecordKind::Converted).copied().unwrap_or(0) > 0);
        }
    }
}
