// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZCode session store watcher (ZCode campaign M8).
//!
//! ZCode (`zcode`, [github.com/zai-org/ZCode](https://github.com/zai-org/ZCode))
//! keeps every CLI session of a home in one SQLite database,
//! `<data root>/.zcode/cli/db/db.sqlite`, in WAL mode. Its conversation tables
//! are OpenCode's: a `session` row, `message` rows and `part` rows whose JSON
//! `data` is a `text`, `tool`, `step-start` or `step-finish` part, and a tool
//! part's `callID` is the provider's `tool_use` id
//! (`docs/research/ZCode-Session-File-Format.md`).
//!
//! So the watcher is the OpenCode SQLite watcher reading this store under
//! [`ZCODE_SQLITE`]: the same read-only, WAL-aware open
//! (`ah_foreign_sqlite`), the same tool-lifecycle tracking (a call first seen
//! completed still yields its `ToolUse` before the `ToolResult`) and the same
//! part projection, so every tool event carries the call's own id for event
//! fusion. What differs is in the dialect: the events are ZCode's, rows are
//! ordered by ZCode's `sequence` column, and the reminder messages ZCode
//! sends only to the model (`metadata.visibility: "model-only"`: environment,
//! date, skill and agent listings) are not part of the transcript.

use super::opencode::{OpenCodeSessionWatcher, SqliteStoreDialect};
use ah_core::observed_events::AgentType;
use std::path::PathBuf;

/// The path of ZCode's session store below its data root.
pub const ZCODE_SESSION_STORE_RELATIVE: &str = ".zcode/cli/db/db.sqlite";

/// ZCode's session store. `sequence` is ZCode's own per-session (message) and
/// per-message (part) order, filled by an insert trigger; creation time and
/// id break ties for a row read before its trigger ran.
pub(crate) static ZCODE_SQLITE: SqliteStoreDialect = SqliteStoreDialect {
    agent_type: AgentType::Zcode,
    event_prefix: "zcode",
    message_order: "ORDER BY sequence, time_created, id",
    part_order: "ORDER BY sequence, time_created, id",
    skip_model_only_messages: true,
};

/// Whether `path` is a ZCode session store (`…/.zcode/cli/db/db.sqlite`).
pub fn is_zcode_session_store(path: &str) -> bool {
    path.replace('\\', "/").ends_with(&format!("/{ZCODE_SESSION_STORE_RELATIVE}"))
}

/// A watcher of the ZCode store at `db_path` that follows its most recently
/// updated session.
pub fn zcode_session_watcher(db_path: PathBuf) -> OpenCodeSessionWatcher {
    OpenCodeSessionWatcher::sqlite_store(db_path, None, &ZCODE_SQLITE)
}

/// A watcher of the ZCode store at `db_path` pinned to `session_id`
/// (`sess_<uuid>`). The store holds every session of its home, so a caller
/// that knows the launch's session pins it and never follows another one
/// written concurrently.
pub fn zcode_session_watcher_pinned(
    db_path: PathBuf,
    session_id: String,
) -> OpenCodeSessionWatcher {
    OpenCodeSessionWatcher::sqlite_store(db_path, Some(session_id), &ZCODE_SQLITE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_watchers::{
        SessionEntryType, SessionFileEvent, SessionFileWatcher, infer_agent_type_from_path,
        read_complete_session_file,
    };
    use rusqlite::Connection;
    use std::path::Path;
    use tempfile::TempDir;

    /// The session id of the fixture store.
    const SESSION_ID: &str = "sess_da86e8fc-ddd3-4c58-83c1-240baecead78";
    /// The provider's `tool_use` id the fixture's `Read` call carries.
    const CALL_ID: &str = "toolu_capture_read_1";

    /// A per-test log file under `target/test-logs/`.
    fn test_log(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-agents");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        dir.join(format!("{name}-{}.log", std::process::id()))
    }

    /// A ZCode store, WAL mode, holding one session in ZCode 0.18.0's shape
    /// (and ZCode's `json_extract` index on `dwf_event`):
    /// the user prompt, a model-only reminder, a step that called `Read`
    /// (completed) and a step that replied. The rows are the measured ones
    /// (`docs/research/ZCode-Session-File-Format.md`), trimmed to the
    /// columns and fields the watcher reads; the schema is ZCode's own for
    /// those columns. Rows are inserted out of `sequence` order so the test
    /// proves the watcher orders by it.
    fn zcode_store(dir: &TempDir) -> PathBuf {
        let db_path = dir.path().join(ZCODE_SESSION_STORE_RELATIVE);
        std::fs::create_dir_all(db_path.parent().expect("store directory")).expect("mkdir");
        let conn = Connection::open(&db_path).expect("create the store");
        // ZCode's store runs in WAL mode (the pragma answers with a row, so
        // it is not part of the batch).
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .expect("WAL mode");
        assert_eq!(mode, "wal");
        conn.execute_batch(
            r#"
            CREATE TABLE session (
                id text primary key, project_id text not null, parent_id text,
                slug text not null, directory text not null, title text not null,
                version text not null, time_created integer not null,
                time_updated integer not null);
            CREATE TABLE message (
                id text primary key, session_id text not null,
                time_created integer not null, time_updated integer not null,
                data text not null, sequence integer);
            CREATE TABLE part (
                id text primary key, message_id text not null, session_id text not null,
                time_created integer not null, time_updated integer not null,
                data text not null, sequence integer);
            -- ZCode's workflow-event index uses json_extract, which the
            -- hardened open's engine (SQLCipher 4.5.3, SQLite 3.39.4) refused
            -- under trusted_schema = OFF until ah-foreign-sqlite's json_compat.
            CREATE TABLE dwf_event (
                id integer primary key, run_id text not null,
                payload_json text not null, sequence integer not null);
            CREATE INDEX dwf_event_artifact_idx
                on dwf_event(run_id, json_extract(payload_json, '$.artifactId'), sequence);
            INSERT INTO dwf_event (run_id, payload_json, sequence)
                VALUES ('run', '{"artifactId":"a1"}', 0);
            "#,
        )
        .expect("create the schema");
        conn.execute(
            "INSERT INTO session VALUES (?1, 'project', NULL, ?1, '/workspace', 'say ok', \
             '0.18.0', 1000, 2000)",
            [SESSION_ID],
        )
        .expect("insert the session");
        let messages = [
            // (id, sequence, created, data)
            (
                "msg_c",
                2,
                1003,
                r#"{"role":"assistant","parentID":"msg_a","modelId":"glm-5.3"}"#,
            ),
            (
                "msg_a",
                0,
                1003,
                r#"{"role":"user","semantics":{"kind":"user_prompt"}}"#,
            ),
            (
                "msg_b",
                1,
                1003,
                r#"{"role":"user","metadata":{"source":"date","visibility":"model-only"},"semantics":{"kind":"system_reminder"}}"#,
            ),
            (
                "msg_d",
                3,
                1003,
                r#"{"role":"assistant","parentID":"msg_a","modelId":"glm-5.3"}"#,
            ),
        ];
        for (id, sequence, created, data) in messages {
            conn.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
                rusqlite::params![id, SESSION_ID, created, data, sequence],
            )
            .expect("insert a message");
        }
        let tool = serde_json::json!({
            "type": "tool", "callID": CALL_ID, "blockIndex": 0, "tool": "Read", "metadata": {},
            "state": {"status": "completed", "input": {"file_path": "/workspace/notes.txt"},
                      "output": "1\tThe code word is marigold.\n2\t", "title": "Read"}
        })
        .to_string();
        let parts = [
            // (id, message, sequence, data)
            (
                "prt_a0",
                "msg_a",
                0,
                r#"{"type":"text","text":"say ok","time":{"start":1,"end":1}}"#.to_string(),
            ),
            (
                "prt_b0",
                "msg_b",
                0,
                r#"{"type":"text","text":"<system-reminder>today's date</system-reminder>","time":{"start":1,"end":1}}"#
                    .to_string(),
            ),
            ("prt_c2", "msg_c", 2, r#"{"type":"step-finish","reason":"tool-calls"}"#.to_string()),
            ("prt_c0", "msg_c", 0, r#"{"type":"step-start"}"#.to_string()),
            ("prt_c1", "msg_c", 1, tool),
            ("prt_d0", "msg_d", 0, r#"{"type":"step-start"}"#.to_string()),
            (
                "prt_d1",
                "msg_d",
                1,
                r#"{"type":"text","text":"The code word is marigold.","blockIndex":0,"time":{"start":2,"end":3}}"#
                    .to_string(),
            ),
            ("prt_d2", "msg_d", 2, r#"{"type":"step-finish","reason":"stop"}"#.to_string()),
        ];
        for (id, message, sequence, data) in parts {
            conn.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, 1003, 1003, ?4, ?5)",
                rusqlite::params![id, message, SESSION_ID, data, sequence],
            )
            .expect("insert a part");
        }
        db_path
    }

    /// A compact view of an event for assertions and the log.
    fn summary(event: &SessionFileEvent) -> String {
        match &event.entry_type {
            SessionEntryType::SessionHeader {
                session_id, cwd, ..
            } => format!("header {session_id} {cwd}"),
            SessionEntryType::UserMessage { content } => format!("user {content}"),
            SessionEntryType::AgentMessage { content, .. } => format!("agent {content}"),
            SessionEntryType::ToolUse {
                tool_name, tool_id, ..
            } => format!("use {tool_name} {}", tool_id.as_deref().unwrap_or("-")),
            SessionEntryType::ToolResult {
                tool_id, is_error, ..
            } => format!("result {tool_id} error={is_error}"),
            other => format!("{other:?}"),
        }
    }

    /// The ZCode M8 verification test `test_zcode_session_watcher_emits_tool_ids`.
    ///
    /// A complete read of a ZCode store yields, in ZCode's `sequence` order,
    /// the session header (id and working directory), the user prompt, the
    /// `Read` call and its result both carrying the provider's `tool_use` id
    /// (`callID`), and the reply; the model-only reminder and the step
    /// markers are not events; every event is ZCode's.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_zcode_session_watcher_emits_tool_ids() {
        let log = test_log("test_zcode_session_watcher_emits_tool_ids");
        let dir = TempDir::new().expect("tempdir");
        let db_path = zcode_store(&dir);

        let mut watcher = zcode_session_watcher_pinned(db_path, SESSION_ID.to_string());
        assert_eq!(watcher.agent_type(), AgentType::Zcode);
        let events = read_complete_session_file(&mut watcher).await.expect("read the store");
        let summaries: Vec<String> = events.iter().map(summary).collect();
        std::fs::write(&log, format!("{summaries:#?}\n{events:#?}\n")).expect("write test log");

        assert_eq!(
            summaries,
            [
                format!("header {SESSION_ID} /workspace"),
                "user say ok".to_string(),
                format!("use Read {CALL_ID}"),
                format!("result {CALL_ID} error=false"),
                "agent The code word is marigold.".to_string(),
            ],
            "log: {}",
            log.display()
        );
        assert!(
            events.iter().all(|event| event.agent_type == AgentType::Zcode
                && event.event_id.starts_with("zcode-")),
            "every event is ZCode's; log: {}",
            log.display()
        );
        let SessionEntryType::ToolUse { args, .. } = &events[2].entry_type else {
            unreachable!("checked above");
        };
        assert_eq!(args["file_path"], "/workspace/notes.txt");
    }

    /// An unpinned watcher follows the store's most recently updated session,
    /// as OpenCode's does.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_zcode_session_watcher_follows_the_latest_session() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = zcode_store(&dir);
        let mut watcher = zcode_session_watcher(db_path);
        let events = read_complete_session_file(&mut watcher).await.expect("read the store");
        assert!(
            matches!(&events[0].entry_type,
                SessionEntryType::SessionHeader { session_id, .. } if session_id == SESSION_ID),
            "{events:#?}"
        );
    }

    /// A ZCode store path is recognised as ZCode's, on either separator, and
    /// OpenCode's store is not mistaken for it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_zcode_session_store_path_is_inferred() {
        for path in [
            "/home/user/.zcode/cli/db/db.sqlite",
            "/ah-home/agents/zcode/.zcode/cli/db/db.sqlite",
            r"C:\Users\user\.zcode\cli\db\db.sqlite",
        ] {
            assert!(is_zcode_session_store(path), "{path}");
            assert_eq!(
                infer_agent_type_from_path(Path::new(path)),
                AgentType::Zcode,
                "{path}"
            );
        }
        for path in [
            "/home/user/.local/share/opencode/opencode.db",
            "/home/user/.zcode/cli/db/db.sqlite-wal",
            "/home/user/other/cli/db/db.sqlite",
        ] {
            assert!(!is_zcode_session_store(path), "{path}");
        }
    }
}
