// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: the daemon's goose and opencode session writers parse foreign SQLite
//! databases only in the helper process (`ah session-file writer-helper`),
//! never in the daemon process
//! (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
//! the history database (SDS2, SDS3)", "Foreign opens leave the daemon").
//!
//! This test process stands in for the daemon: it installs the helper the
//! way the daemon does at startup (`install_for_process`, with this build's
//! real `ah` binary), builds the production writer set the way every daemon
//! forker does (`register_production_session_writers`), and drives the goose
//! and opencode writers through it. It then checks the process-wide
//! `ah_foreign_sqlite::isolation` record: no foreign database was opened in
//! this process. Only after that does it run the same operations with the
//! in-process writers and compare the results (and errors), which opens
//! foreign databases here, so the check comes first.
//!
//! The SQLite files are invented fixtures in temporary directories; no
//! agent's real store is read. The snapshot provider is the crate's stub:
//! the writers never call it, it only satisfies the forker's constructor.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_agents::goose::GooseSessionWriter;
use ah_agents::opencode_session::OpenCodeSessionWriter;
use ah_agents::session_writer_helper::{SessionWriterHelper, install_for_process};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionFileContent, SessionForker, SessionMetadata, ToolResult,
};
use ah_foreign_sqlite::isolation::has_opened_foreign_database;
use serde_json::Value;

const INJECTED: &str = "fixture-injected-turn-5c2e: continue with the tests";

/// The session's metadata, fixed (its start time included) so that two
/// writes of it produce the same history. The ID fits both agents (opencode
/// replaces one without the `ses_` prefix with a fresh one).
fn metadata() -> SessionMetadata {
    let mut metadata = SessionMetadata::new(
        "ses_fixture1".to_string(),
        PathBuf::from("/fixture/project"),
    )
    .with_model("fixture-model")
    .with_provider("anthropic");
    metadata.started_at = chrono::DateTime::from_timestamp(1_767_225_600, 0).expect("a time");
    metadata
}

fn timeline(agent: AgentType) -> ObservedEventTimeline {
    let mut timeline = ObservedEventTimeline::new(agent, metadata());
    timeline.push_event(ObservedEvent::new(
        "event-000".to_string(),
        ObservedEventKind::UserMessage {
            content: "List the fixture files".to_string(),
        },
        0,
    ));
    timeline.push_event(ObservedEvent::new(
        "event-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Listing them.".to_string(),
            is_thinking: false,
        },
        50,
    ));
    timeline.push_event(ObservedEvent::new(
        "event-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({ "command": "ls" }),
            result: ToolResult::success("a.txt\nb.txt"),
            duration_ms: 15,
        },
        100,
    ));
    timeline.push_event(ObservedEvent::new(
        "event-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Two files.".to_string(),
            is_thinking: false,
        },
        200,
    ));
    timeline
}

/// What one agent's writer produced through one route.
struct Outputs {
    injected: SessionFileContent,
    trimmed: SessionFileContent,
    garbage_error: String,
}

/// Generate a session, inject a turn, trim a stored copy of the result, and
/// inject into a file that is not a database, with `writer`.
fn exercise(writer: &dyn AgentSessionWriter, agent: AgentType, store_dir: &Path) -> Outputs {
    let timeline = timeline(agent.clone());
    let mut injected = writer
        .generate_session_file(&timeline, timeline.len(), &metadata())
        .expect("generate");
    let generated_id = injected.native_session_id.clone();
    writer.inject_message(&mut injected, INJECTED).expect("inject");
    assert_eq!(
        injected.native_session_id, generated_id,
        "{agent:?}: injecting keeps the session id"
    );
    let store = store_dir.join(format!("{agent:?}.db"));
    std::fs::write(&store, &injected.bytes).expect("store the fixture");
    let trimmed = writer.trim_session_file(&store, 2, &timeline).expect("trim");
    let mut garbage =
        SessionFileContent::with_auto_checksum(b"not a database".to_vec(), "application/x-sqlite3");
    let garbage_error = writer
        .inject_message(&mut garbage, INJECTED)
        .expect_err("a file that is not a database")
        .to_string();
    Outputs {
        injected,
        trimmed,
        garbage_error,
    }
}

/// Every row of `sql` over the database `bytes`, as JSON values with the
/// generated row identifiers removed (opencode mints time-ordered random IDs,
/// goose a UUID per message), so two writes of the same history compare
/// equal.
fn rows(bytes: &[u8], sql: &str) -> Vec<Vec<Value>> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("read.db");
    std::fs::write(&path, bytes).expect("stage");
    let conn = rusqlite::Connection::open(&path).expect("open the fixture");
    let mut statement = conn.prepare(sql).expect("prepare");
    let columns = statement.column_count();
    let mapped = statement
        .query_map([], |row| {
            (0..columns)
                .map(|index| {
                    let value: rusqlite::types::Value = row.get(index)?;
                    Ok(match value {
                        rusqlite::types::Value::Null => Value::Null,
                        rusqlite::types::Value::Integer(i) => Value::from(i),
                        rusqlite::types::Value::Real(f) => Value::from(f),
                        rusqlite::types::Value::Text(text) => serde_json::from_str::<Value>(&text)
                            .map(strip_ids)
                            .unwrap_or(Value::String(text)),
                        rusqlite::types::Value::Blob(blob) => Value::from(blob),
                    })
                })
                .collect::<rusqlite::Result<Vec<Value>>>()
        })
        .expect("query");
    mapped.map(|row| row.expect("row")).collect()
}

fn strip_ids(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, _)| key != "id" && !key.ends_with("ID"))
                .map(|(key, value)| (key, strip_ids(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(strip_ids).collect()),
        other => other,
    }
}

/// The history a session file holds, independent of generated identifiers.
fn history(agent: &AgentType, content: &SessionFileContent) -> Vec<Vec<Vec<Value>>> {
    match agent {
        AgentType::Goose => vec![
            rows(&content.bytes, "SELECT id, name, working_dir FROM sessions"),
            rows(
                &content.bytes,
                "SELECT role, content_json, created_timestamp, metadata_json FROM messages \
                 ORDER BY created_timestamp, id",
            ),
        ],
        AgentType::OpenCode => vec![
            rows(
                &content.bytes,
                "SELECT id, directory, title, version FROM session",
            ),
            rows(&content.bytes, "SELECT data FROM message ORDER BY id"),
            rows(&content.bytes, "SELECT data FROM part ORDER BY id"),
        ],
        other => panic!("no SQLite writer for {other:?}"),
    }
}

/// `message` with the name of every temporary directory (`.tmpXXXXXX`, a
/// fresh one per call in the writers, in-process as well) replaced, so two
/// reports of the same error compare equal.
fn without_temp_names(message: &str) -> String {
    // Both `/` and `\`: the two tempdirs this test compares are real
    // `tempfile::tempdir()` paths, which use `\` on Windows, so splitting on
    // `/` alone left the whole path as one segment there and never matched
    // `.tmp*`.
    message
        .split(['/', '\\'])
        .map(|segment| {
            if segment.starts_with(".tmp") {
                ".tmp*"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn the_daemon_writers_parse_foreign_sqlite_only_in_the_helper() {
    let ah = assert_cmd::cargo::cargo_bin("ah");
    assert!(
        install_for_process(SessionWriterHelper::with_program(&ah)),
        "the helper is installed once"
    );
    let mut forker = SessionForker::new(Arc::new(ah_starting_point::StubFsSnapshotProvider::new()));
    ah_agents::register_production_session_writers(&mut forker);

    let store_dir = tempfile::tempdir().expect("tempdir");
    let agents = [AgentType::Goose, AgentType::OpenCode];
    let through_helper: Vec<Outputs> = agents
        .iter()
        .map(|agent| {
            let writer = forker.get_writer(agent).expect("a production writer");
            exercise(writer.as_ref(), agent.clone(), store_dir.path())
        })
        .collect();

    // The daemon's property: nothing above parsed a foreign database here.
    assert!(
        !has_opened_foreign_database(),
        "a daemon writer opened a foreign SQLite database in the daemon process"
    );

    // The same operations in-process (this opens foreign databases here)
    // give the same history, session IDs and errors.
    let local_dir = tempfile::tempdir().expect("tempdir");
    for (agent, helper) in agents.iter().zip(&through_helper) {
        let in_process: Box<dyn AgentSessionWriter> = match agent {
            AgentType::Goose => Box::new(GooseSessionWriter::new()),
            _ => Box::new(OpenCodeSessionWriter::new()),
        };
        let local = exercise(in_process.as_ref(), agent.clone(), local_dir.path());
        assert_eq!(
            history(agent, &helper.injected),
            history(agent, &local.injected),
            "{agent:?}: the injected session"
        );
        assert_eq!(
            history(agent, &helper.trimmed),
            history(agent, &local.trimmed),
            "{agent:?}: the trimmed session"
        );
        assert_eq!(
            helper.injected.native_session_id, local.injected.native_session_id,
            "{agent:?}: the native session id"
        );
        assert_eq!(helper.injected.mime_type, local.injected.mime_type);
        assert_eq!(
            helper.injected.checksum,
            SessionFileContent::compute_checksum(&helper.injected.bytes),
            "{agent:?}: the checksum describes the bytes"
        );
        assert!(
            history(agent, &helper.injected)
                .concat()
                .iter()
                .flatten()
                .any(|value| value.to_string().contains("fixture-injected-turn-5c2e")),
            "{agent:?}: the injected turn is in the session"
        );
        assert_eq!(
            without_temp_names(&helper.garbage_error),
            without_temp_names(&local.garbage_error),
            "{agent:?}: a writer error reads the same through the helper"
        );
    }
}

/// A helper that is not there fails the operation with a reason; the writer
/// does not fall back to parsing in the calling process.
#[test]
fn a_missing_helper_fails_without_a_local_parse() {
    let helper = SessionWriterHelper::with_program("/nonexistent/ah-for-sds3-test");
    let writer = ah_agents::session_writer_helper::HelperProcessSessionWriter::new(
        Arc::new(GooseSessionWriter::new()),
        helper,
    );
    let timeline = timeline(AgentType::Goose);
    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &metadata())
        .expect("generate");
    let error = writer.inject_message(&mut content, INJECTED).expect_err("no helper");
    assert!(
        error.to_string().contains("session writer helper did not start"),
        "{error}"
    );
}
