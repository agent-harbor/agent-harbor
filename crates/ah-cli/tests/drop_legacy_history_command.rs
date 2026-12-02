// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FHA-M2 (`milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`):
//! `ah server maintenance drop-legacy-history`, the operator-run step that
//! drops the legacy chat-history tables of a stopped server's `daemon.sqlite`
//! (`specs/Encrypted-Chat-History-Database.md` § "The cutover (SDS3 step 3)",
//! items 4 and 5). It deletes data, so the path the operator runs is tested
//! end to end: the real `ah` binary, over a real `daemon.sqlite` and a real
//! page-encrypted `history.sqlite`, with the master key passed as
//! `--key-file`.
//!
//! # Mocks
//!
//! None. The fixture is written through the real stores of `ah-local-db`
//! (the SDS8 legacy store and the SDS3 copy), as a daemon and its migration
//! write them. It is small: two chat sessions and no adapter history. Every
//! identity is invented. `HOME`, `AH_HOME` and the XDG directories point into
//! the test's temporary directory, so no real database or keyring is touched.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSurface, ChatTurn,
    EncryptedChatHistoryStore, UpsertChatSessionRequest,
};
use ah_local_db::history::migration::{LEGACY_HISTORY_TABLES, copy_conversations};
use ah_local_db::history::{
    EncryptedHistoryStore, Fts5HistoryStore, history_database_key, history_database_path_beside,
};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const MASTER_KEY: [u8; 32] = [0x3C; 32];

/// A WebUI chat of the `local` provider (no account needed), as a daemon
/// writes it.
fn chat_session(session_id: &str, title: &str) -> UpsertChatSessionRequest {
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: "local".to_string(),
        profile_name: "default".to_string(),
        provider_conversation_id: None,
        origin: ChatOrigin::Human {
            surface: ChatSurface::Webui,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-10-20T08:00:00Z".to_string(),
        updated_at: "2026-10-20T09:00:00Z".to_string(),
        payload: ChatConversationPayload {
            title: title.to_string(),
            provider_url: None,
            model: Some("fixture-model".to_string()),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: format!("a question about {title}"),
                created_at: Some("2026-10-20T08:00:00+00:00".to_string()),
                model: None,
                citations: Vec::new(),
            }],
            extra_metadata: std::collections::BTreeMap::new(),
        },
        source: None,
        account: None,
    }
}

/// Write `sessions` to the legacy store of `daemon`, then, when `copy` is
/// set, run the SDS3 copy into the `history.sqlite` beside it. Every pool is
/// closed on return, so the command finds the files unused.
async fn write_legacy(daemon: &Path, sessions: &[(&str, &str)], copy: bool) {
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let store = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the legacy store");
    for (id, title) in sessions {
        store
            .upsert_session(&chat_session(id, title))
            .await
            .expect("write a legacy session");
    }
    if copy {
        let target = Fts5HistoryStore::open(
            &history_database_path_beside(daemon),
            history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
        )
        .await
        .expect("open history.sqlite");
        copy_conversations(&EncryptedHistoryStore::new(store.clone()), &target)
            .await
            .expect("copy the legacy history");
        target.pool().close().await;
    }
    drop(store);
    db.pool().close().await;
}

/// The legacy history tables `daemon` still has.
async fn legacy_tables(daemon: &Path) -> Vec<String> {
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite to inspect it");
    let mut present = Vec::new();
    for table in LEGACY_HISTORY_TABLES {
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(db.pool())
        .await
        .expect("read sqlite_master");
        if found != 0 {
            present.push(table.to_string());
        }
    }
    db.pool().close().await;
    present
}

struct Fixture {
    dir: tempfile::TempDir,
    key_file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join("chat-history.master.key");
        std::fs::write(&key_file, MASTER_KEY).expect("write the key file");
        Self { dir, key_file }
    }

    /// `ah server maintenance drop-legacy-history --db-path <daemon> …`, in a
    /// home of its own.
    fn drop_legacy_history(&self, daemon: &Path, extra: &[&str]) -> Output {
        let home = self.dir.path().join("home");
        std::fs::create_dir_all(&home).expect("create home");
        let mut command = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        command
            .args(["server", "maintenance", "drop-legacy-history", "--db-path"])
            .arg(daemon)
            .arg("--key-file")
            .arg(&self.key_file)
            .args(extra)
            .env("AH_HOME", &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", self.dir.path().join("run"))
            .env(ah_local_db::TEST_ISOLATED_OS_STORE_ENV, "1")
            .env("NO_COLOR", "1");
        command.output().expect("run ah")
    }
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The operator's drop refuses until it is safe, and then drops:
///
/// 1. without `--server-is-stopped` it refuses and drops nothing;
/// 2. with no `history.sqlite` beside the database it refuses, and creates
///    none (an empty one would vouch for a copy that never ran);
/// 3. after a partial copy (a session written after the copy) it refuses,
///    names the missing row, and leaves every legacy table;
/// 4. once the copy has caught up it drops every legacy table.
#[tokio::test(flavor = "multi_thread")]
async fn drop_legacy_history_command_refuses_without_parity_and_drops_with_it() {
    let mut log = FailureLog::new("drop_legacy_history_command", "refuses-then-drops");
    let fixture = Fixture::new();
    let all = LEGACY_HISTORY_TABLES.len();

    // 2. No history.sqlite beside the database.
    let lone_dir = fixture.dir.path().join("lone");
    std::fs::create_dir_all(&lone_dir).expect("create dir");
    let lone = lone_dir.join("daemon.sqlite");
    write_legacy(&lone, &[("chat-heron", "heron notes")], false).await;
    let output = fixture.drop_legacy_history(&lone, &["--server-is-stopped"]);
    log.output("no history.sqlite", &output);
    assert!(
        !output.status.success(),
        "it must refuse without history.sqlite"
    );
    assert!(
        stderr_of(&output).contains("has no history.sqlite beside it"),
        "the refusal names the missing file: {}",
        stderr_of(&output)
    );
    assert!(
        !history_database_path_beside(&lone).exists(),
        "the refusal creates no history.sqlite"
    );
    assert_eq!(legacy_tables(&lone).await.len(), all, "nothing is dropped");

    // The database the operator drops: one session copied, then one written
    // after the copy (an older binary, or a copy cut short).
    let daemon = fixture.dir.path().join("daemon.sqlite");
    write_legacy(&daemon, &[("chat-heron", "heron notes")], true).await;
    write_legacy(&daemon, &[("chat-lantern", "lantern notes")], false).await;

    // 1. Without --server-is-stopped.
    let output = fixture.drop_legacy_history(&daemon, &[]);
    log.output("without --server-is-stopped", &output);
    assert!(
        !output.status.success(),
        "it must refuse without --server-is-stopped"
    );
    assert!(
        stderr_of(&output).contains("--server-is-stopped"),
        "the refusal says what to confirm: {}",
        stderr_of(&output)
    );
    assert_eq!(
        legacy_tables(&daemon).await.len(),
        all,
        "nothing is dropped"
    );

    // 3. A partial copy.
    let output = fixture.drop_legacy_history(&daemon, &["--server-is-stopped"]);
    log.output("partial copy", &output);
    let stderr = stderr_of(&output);
    assert!(
        !output.status.success(),
        "a partial copy must refuse the drop"
    );
    assert!(
        stderr.contains("refusing to drop the legacy history tables")
            && stderr.contains("chat sessions: 2 (1 missing, 0 stale)"),
        "the refusal names what is missing: {stderr}"
    );
    assert_eq!(
        legacy_tables(&daemon).await.len(),
        all,
        "every legacy table stays"
    );

    // 4. The copy catches up; the drop goes ahead.
    write_legacy(&daemon, &[], true).await;
    let output = fixture.drop_legacy_history(&daemon, &["--server-is-stopped"]);
    log.output("after the copy caught up", &output);
    assert!(
        output.status.success(),
        "with parity the drop succeeds: {}",
        stderr_of(&output)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("dropped the legacy history tables"),
        "it reports the drop"
    );
    assert!(
        legacy_tables(&daemon).await.is_empty(),
        "every legacy table is dropped"
    );
}
