// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR8 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! the rehearsal of the one-time account-key migration,
//! `specs/Chat-History-Account-Key-Migration.md`, and the comparison of the
//! schema it produces with the one a new store gets
//! (`specs/Chat-History-Sync-State.md` §9 tests 29 and 32). Both are removed
//! when the procedure is retired (the migration's §10).
//!
//! **The script is the spec's.** The tests extract the `sh` block of the
//! migration's §11 at run time and run it verbatim with `sqlite3`, `jq` and
//! `awk`, so the spec stays the single source of the script. They come from
//! the development shell (`flake.nix`); the tests find them on `PATH` and
//! fail, naming the missing tool, when one is absent: a rehearsal that
//! silently skipped would not show the procedure works. `probe` and `list`
//! need a signed-in browser and are not run; their result files are written
//! by hand in the documented format (the migration's §2).
//!
//! **The older store.** No code of this tree writes an email-keyed store any
//! more, so the fixture is built in two steps (see
//! [`write_hbr7_store`]): the schema is the one an HBR7 phase 2 `ah` created
//! (`tests/fixtures/chat-history-hbr7-phase2-schema.sql`, recorded from
//! `sqlite_master`), and the invented rows are written into it with SQL. The
//! sessions' sealed blobs are made by today's store
//! under the device's key, in a separate donor file, and copied: their AEAD
//! data binds the session id, origin and provider, which the copy keeps, not
//! the account, which HBR8 added. Everything the HBR8 `ah` then does with the
//! migrated store (the first open's merge, `status`, a backfill through the
//! scripted host of `common/sync_host.rs`, the one stand-in; that file says
//! why it is needed) is the real code.
//!
//! Fixtures use invented identities only (`example.test`, `example.org`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSessionAccount,
    ChatSourceCapture, ChatSurface, ChatTurn, EncryptedChatHistoryStore,
    RETIRED_BLIND_INDEX_TABLES, SymmetricKey, UpsertChatSessionRequest,
};
use ah_local_db::{Database, PoolConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/isolated_keychain.rs"]
mod isolated_keychain;
use failure_log::FailureLog;

#[path = "common/sync_host.rs"]
mod sync_host;
use sync_host::{Conv, SyncHost, chatgpt_pages, install_listing, thread_answer};

const SUITE: &str = "chat-history-account-key-migration";
const KEY: [u8; 32] = [11u8; 32];
const AVERY: &str = "avery@example.test";
/// An earlier address of Avery's ChatGPT account.
const AVERY_OLD: &str = "avery.old@example.org";
/// An email some of Avery's conversations were wrongly stored under, and the
/// last email of a defunct account.
const BLEE: &str = "b.lee@example.org";
const CARA: &str = "cara@example.test";
const GWEN: &str = "gwen@example.test";
/// Avery's ChatGPT `user.id` and Gwen's Grok `session.userId` (invented).
const AVERY_ID: &str = "user-Ex4mpleAcc0untId0000000a";
const GWEN_ID: &str = "0e0e0e0e-1111-4222-8333-944444444444";

/// The `sh` block of §11 of the migration procedure, verbatim.
fn migrate_script() -> String {
    let spec = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Chat-History-Account-Key-Migration.md");
    let text = std::fs::read_to_string(&spec).expect("read the migration procedure");
    let mut lines = text.lines().skip_while(|l| *l != "## 11. The script");
    assert!(lines.next().is_some(), "the spec has no §11");
    let mut lines = lines.skip_while(|l| *l != "```sh");
    assert!(lines.next().is_some(), "§11 has no sh block");
    let body: Vec<&str> = lines.take_while(|l| *l != "```").collect();
    assert!(
        body.first() == Some(&"#!/bin/sh"),
        "§11's block is the script"
    );
    format!("{}\n", body.join("\n"))
}

/// The recorded HBR7 phase 2 schema (module docs).
fn hbr7_schema() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/chat-history-hbr7-phase2-schema.sql"),
    )
    .expect("read the HBR7 schema fixture")
}

/// `tool` on `PATH`, or a failure that names it.
fn require_tool(tool: &str) {
    let found = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
        .unwrap_or(false);
    assert!(
        found,
        "{tool} is not on PATH: the migration rehearsal runs the spec's script with sqlite3, jq \
         and awk from the development shell (flake.nix)"
    );
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(future)
}

fn sha256(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("UTF-8 temp path")
}

struct Device {
    root: TempDir,
}

impl Device {
    fn new() -> Self {
        let device = Self {
            root: TempDir::new().expect("device tempdir"),
        };
        for dir in [
            device.home(),
            device.profiles_dir(),
            device.root.path().join("run"),
        ] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        // macOS keeps the history key in the login Keychain only; give this
        // home one of its own (see the module).
        isolated_keychain::provision(&device.home());
        std::fs::write(device.key_file(), KEY).expect("write chat history key");
        device
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn profiles_dir(&self) -> PathBuf {
        self.root.path().join("browser-profiles")
    }

    fn key_file(&self) -> PathBuf {
        self.root.path().join("chat-history.master.key")
    }

    fn db_path(&self) -> PathBuf {
        self.home().join("daemon.sqlite")
    }

    fn command(&self, args: &[&str]) -> Command {
        let home = self.home();
        let mut command = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        command
            .args(args)
            .env("AH_HOME", &home)
            .env("HOME", &home)
            .env("TZ", "UTC")
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", self.root.path().join("run"))
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles_dir())
            .env("AH_CHAT_HISTORY_KEY_FILE", self.key_file())
            // The OS store is this test's own (`isolated_keychain`): a test
            // run may use it only when the harness says so.
            .env(ah_local_db::TEST_ISOLATED_OS_STORE_ENV, "1")
            .env("NO_COLOR", "1")
            .env_remove("AGENT_BROWSER_PROFILE")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_ELECTRON_PATH")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL");
        command
    }

    fn run_json(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Value {
        let output = self.command(args).reliable_output().expect("spawn ah");
        log.output(label, &output);
        assert!(output.status.success(), "{label} failed (see the test log)");
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    fn write_profile(&self, name: &str, provider_emails: Value) {
        let dir = self.profiles_dir().join(name);
        std::fs::create_dir_all(dir.join("browsers/chromium/Default")).expect("mkdir profile");
        let now = chrono::Utc::now();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: name.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["hbr8-migration-test".to_string()],
            ..Default::default()
        }
        .write_to(dir.join("metadata.json"))
        .expect("write metadata");
        let path = dir.join("metadata.json");
        let mut value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        value["providerEmails"] = provider_emails;
        std::fs::write(&path, value.to_string()).expect("write metadata");
    }

    fn metadata_path(&self, profile: &str) -> PathBuf {
        self.profiles_dir().join(profile).join("metadata.json")
    }

    /// One `ah chat-history backfill` of ChatGPT through the stand-in host.
    fn backfill(
        &self,
        log: &mut FailureLog,
        host: &SyncHost,
        profile: &str,
        extra: &[&str],
    ) -> Value {
        host.new_run();
        let mut args = vec![
            "chat-history",
            "backfill",
            "--timeout",
            "30",
            "--request-spacing-ms",
            "0",
            "--service",
            "chatgpt",
            "--browser-profile",
            profile,
            "--json",
        ];
        args.extend_from_slice(extra);
        let mut command = self.command(&args);
        command
            .env("AH_ELECTRON_PATH", &host.path)
            .env("WAYLAND_DISPLAY", "ah-test-wayland");
        let output = command.reliable_output().expect("spawn ah backfill");
        log.output(&format!("backfill {profile}"), &output);
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
        report["sweeps"][0].clone()
    }
}

/// The text rows of `sql` against the database at `path` (read-only).
fn rows(path: &Path, sql: &str) -> Vec<Vec<Option<String>>> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open the database");
    let mut statement = db.prepare(sql).expect("prepare");
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            (0..columns)
                .map(|i| {
                    Ok(match row.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => None,
                        rusqlite::types::ValueRef::Integer(n) => Some(n.to_string()),
                        rusqlite::types::ValueRef::Real(r) => Some(r.to_string()),
                        rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                            Some(String::from_utf8_lossy(t).into_owned())
                        }
                    })
                })
                .collect()
        })
        .expect("query")
        .map(|r| r.expect("row"))
        .collect()
}

/// A stored `CREATE` statement without SQL comments and whitespace: `DROP
/// COLUMN` rewrites the stored text, so only its tokens are compared
/// (`specs/Chat-History-Sync-State.md` §9 test 29).
fn normalized_sql(sql: &str) -> String {
    sql.lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Every object of `names` in the database at `path`: its type, table and
/// normalized `CREATE` text; for a table, its columns in order
/// (`pragma_table_info`) and its indexes (`pragma_index_list`) with their
/// columns (`pragma_index_xinfo`).
fn schema_of(path: &Path, names: &BTreeSet<String>) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for row in rows(path, "SELECT type, name, tbl_name, sql FROM sqlite_master") {
        let [kind, name, table, sql] =
            [&row[0], &row[1], &row[2], &row[3]].map(|c| c.clone().unwrap_or_default());
        if !names.contains(&name) {
            continue;
        }
        let mut facts = vec![format!("{kind} on {table}: {}", normalized_sql(&sql))];
        if kind == "table" {
            for column in rows(
                path,
                &format!(
                    "SELECT cid, name, type, \"notnull\", dflt_value, pk FROM pragma_table_info('{name}') ORDER BY cid"
                ),
            ) {
                facts.push(format!("column {column:?}"));
            }
            for index in rows(
                path,
                &format!(
                    "SELECT name, \"unique\", origin, partial FROM pragma_index_list('{name}') ORDER BY name"
                ),
            ) {
                let index_name = index[0].clone().unwrap_or_default();
                let columns = rows(
                    path,
                    &format!(
                        "SELECT seqno, cid, name, \"desc\", coll, \"key\" FROM pragma_index_xinfo('{index_name}') ORDER BY seqno"
                    ),
                );
                facts.push(format!("index {index:?} columns {columns:?}"));
            }
        }
        out.insert(name, facts);
    }
    out
}

/// The names of every object in the database at `path`.
fn object_names(path: &Path) -> BTreeSet<String> {
    rows(path, "SELECT name FROM sqlite_master")
        .into_iter()
        .filter_map(|r| r[0].clone())
        .collect()
}

/// Run `sh migrate.sh <args>` (the spec's script) in `dir`.
fn migrate(log: &mut FailureLog, dir: &Path, label: &str, args: &[&str]) -> Output {
    let output = Command::new("sh")
        .arg(dir.join("migrate.sh"))
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run the migration script");
    log.output(label, &output);
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

/// Create the database at `path` with the HBR7 phase 2 chat-history schema.
fn create_hbr7_schema(path: &Path) {
    rusqlite::Connection::open(path)
        .expect("create the older store")
        .execute_batch(&hbr7_schema())
        .expect("apply the HBR7 schema");
}

/// Spec §9 test 29: a new store and a store migrated by the one-time
/// procedure from an HBR7 store have the same tables, columns in the same
/// order, indexes and constraints; neither has `chat_account_rekeys`,
/// `provider_user_id`, `last_account_email` or
/// `idx_chat_sessions_provider_conv`.
#[test]
fn e2e_account_key_migration_schema_matches_a_new_store() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_account_key_migration_schema_matches_a_new_store",
    );
    require_tool("sqlite3");
    require_tool("jq");
    require_tool("awk");
    let scratch = TempDir::new().expect("scratch dir");
    let dir = scratch.path();
    std::fs::write(dir.join("migrate.sh"), migrate_script()).expect("write migrate.sh");

    // A store migrated from an empty HBR7 store with an empty map.
    let migrated = dir.join("migrated.sqlite");
    create_hbr7_schema(&migrated);
    std::fs::write(
        dir.join("map.tsv"),
        "# provider\tstored email\tprofile\taccount\tlabel\tkind\n",
    )
    .expect("write the map");
    let applied = migrate(
        &mut log,
        dir,
        "apply",
        &[
            "apply",
            "--db",
            path_str(&migrated),
            "--map",
            path_str(&dir.join("map.tsv")),
            "--expected",
            "0",
        ],
    );
    assert!(applied.status.success(), "apply failed (see the test log)");
    // The migrated store is opened by the current library once, as `ah` opens
    // the operator's store after the procedure: the store's open adds what
    // later milestones gave the session index (FSA5's `org_id` and
    // `index_source_seq` and their indexes, Fleet-Session-Archive.md §4), in
    // the order a new store has them.
    block_on(async {
        sqlx::any::install_default_drivers();
        let pool = sqlx::AnyPool::connect(&format!("sqlite://{}", path_str(&migrated)))
            .await
            .expect("open the migrated store");
        EncryptedChatHistoryStore::ensure_schema(&pool).await.expect("the store's open");
        pool.close().await;
    });

    // A new store, created by the real `ah`; the numbered migrations' own
    // objects (from a database the library opened without the chat history
    // store) are left out of the comparison.
    let device = Device::new();
    device.run_json(
        &mut log,
        "status (a new store)",
        &["chat-history", "status", "--json"],
    );
    let numbered_only = dir.join("numbered.sqlite");
    block_on(async {
        let db = Database::open_sqlite_path(&numbered_only, &PoolConfig::default())
            .await
            .expect("open a database with the numbered migrations only");
        db.pool().close().await;
    });
    // The session index's tables are numbered migrations' objects since FSA5
    // (`20261028000100_chat_history_session_index`) as well as the store's;
    // they stay in the comparison. The migration's blind-index table is not
    // among them: the store's open drops it (SDS30), as it drops the HBR7
    // store's, which the assertion below checks.
    let session_index_objects: BTreeSet<String> = [
        "chat_history_meta",
        "sqlite_autoindex_chat_history_meta_1",
        "chat_sessions",
        "sqlite_autoindex_chat_sessions_1",
        "idx_chat_sessions_org_updated",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    // So are the sync-state tables and their indexes since FSA12
    // (`20261117000100_chat_history_sync_state_tenancy`, in the shape the
    // store creates, with the tenant and the owner the store's open adds to
    // a migrated HBR7 store), so they stay in the comparison too.
    let sync_state_objects: BTreeSet<String> =
        rows(&numbered_only, "SELECT name, tbl_name FROM sqlite_master")
            .into_iter()
            .filter(|row| {
                row[1]
                    .as_deref()
                    .is_some_and(|table| ah_local_db::SYNC_STATE_TABLES.contains(&table))
            })
            .filter_map(|row| row[0].clone())
            .collect();
    assert!(
        sync_state_objects.contains("chat_sync_conversations"),
        "the numbered migrations create the sync-state tables: {sync_state_objects:?}"
    );
    let numbered: BTreeSet<String> = object_names(&numbered_only)
        .difference(&session_index_objects)
        .cloned()
        .collect::<BTreeSet<String>>()
        .difference(&sync_state_objects)
        .cloned()
        .collect();
    // SDS8's conversation-model sync cursors are created by the store on
    // every open (`ah_local_db::history::HISTORY_SCHEMA_STATEMENTS`, `CREATE
    // TABLE IF NOT EXISTS`) and are no part of the account-key migration: an
    // HBR7 store gains the table the first time a newer `ah` opens it,
    // before or after the script runs, and the script never touches it.
    // The table and the index SQLite makes for its primary key.
    // SDS9 adds the adapter sources' conversations the same way, with their
    // indexes.
    let created_on_open: BTreeSet<String> = [
        "history_sync_cursors",
        "sqlite_autoindex_history_sync_cursors_1",
        "history_conversations",
        "sqlite_autoindex_history_conversations_1",
        "idx_history_conversations_activity",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let new_names: BTreeSet<String> = object_names(&device.db_path())
        .difference(&numbered)
        .cloned()
        .collect::<BTreeSet<String>>()
        .difference(&created_on_open)
        .cloned()
        .collect();
    assert!(
        created_on_open.is_subset(&object_names(&device.db_path())),
        "a new store has the tables it creates on open"
    );
    let migrated_names: BTreeSet<String> =
        object_names(&migrated).difference(&created_on_open).cloned().collect();
    // SDS30: neither store keeps a blind-index table; the open dropped the
    // ones the numbered migration and the HBR7 schema created.
    for path in [device.db_path(), migrated.clone()] {
        let names = object_names(&path);
        for table in RETIRED_BLIND_INDEX_TABLES {
            assert!(
                !names.contains(*table),
                "{table} is dropped from {}",
                path.display()
            );
        }
    }
    log.note(&format!(
        "new store objects: {new_names:?}\nmigrated: {migrated_names:?}"
    ));
    assert_eq!(new_names, migrated_names, "the same objects");
    let new_schema = schema_of(&device.db_path(), &new_names);
    let migrated_schema = schema_of(&migrated, &migrated_names);
    for (name, facts) in &new_schema {
        assert_eq!(
            Some(facts),
            migrated_schema.get(name),
            "{name}: a new and a migrated store differ"
        );
    }
    assert_eq!(new_schema.len(), migrated_schema.len());
    for schema in [&new_schema, &migrated_schema] {
        let text = format!("{schema:?}");
        for gone in [
            "chat_account_rekeys",
            "provider_user_id",
            "last_account_email",
            "idx_chat_sessions_provider_conv",
        ] {
            assert!(!text.contains(gone), "{gone} is gone: {text}");
        }
        assert!(text.contains("idx_chat_sessions_account_conv"), "{text}");
        assert!(text.contains("last_account_key"), "{text}");
        assert!(text.contains("chat_accounts"), "{text}");
    }
}

/// One invented session of the older store: its HBR7 session id, provider,
/// recording profile, conversation, stored email (none for an email-less
/// copy), update time and whether it has a source capture.
struct OldSession {
    session_id: &'static str,
    provider: &'static str,
    profile: &'static str,
    conversation: &'static str,
    email: Option<&'static str>,
    updated_at: &'static str,
}

/// The older store's sessions (see the test's docs for what each is).
const OLD_SESSIONS: [OldSession; 9] = [
    OldSession {
        session_id: "chatgpt:p-avery:conv-a1",
        provider: "chatgpt",
        profile: "p-avery",
        conversation: "conv-a1",
        email: Some(AVERY),
        updated_at: "2026-10-10T10:00:00.000Z",
    },
    OldSession {
        session_id: "chatgpt:p-avery:conv-a2",
        provider: "chatgpt",
        profile: "p-avery",
        conversation: "conv-a2",
        email: Some(AVERY),
        updated_at: "2026-10-10T09:00:00.000Z",
    },
    OldSession {
        session_id: "chatgpt:p-avery:conv-a3",
        provider: "chatgpt",
        profile: "p-avery",
        conversation: "conv-a3",
        email: Some(AVERY),
        updated_at: "2026-10-10T08:00:00.000Z",
    },
    // A copy of conv-a1 under Avery's earlier address.
    OldSession {
        session_id: "chatgpt:p-old:conv-a1",
        provider: "chatgpt",
        profile: "p-old",
        conversation: "conv-a1",
        email: Some(AVERY_OLD),
        updated_at: "2026-10-09T10:00:00.000Z",
    },
    // An email-less copy of conv-a2.
    OldSession {
        session_id: "chatgpt:p-anon:conv-a2",
        provider: "chatgpt",
        profile: "p-anon",
        conversation: "conv-a2",
        email: None,
        updated_at: "2026-10-08T09:00:00.000Z",
    },
    // Avery's conversation, wrongly stored under BLEE through p-wrong.
    OldSession {
        session_id: "chatgpt:p-wrong:conv-r1",
        provider: "chatgpt",
        profile: "p-wrong",
        conversation: "conv-r1",
        email: Some(BLEE),
        updated_at: "2026-10-07T10:00:00.000Z",
    },
    // BLEE's own conversation, of a defunct account: an archive account.
    OldSession {
        session_id: "chatgpt:p-blee:conv-b1",
        provider: "chatgpt",
        profile: "p-blee",
        conversation: "conv-b1",
        email: Some(BLEE),
        updated_at: "2026-10-06T10:00:00.000Z",
    },
    // A defunct Claude account: the second archive account.
    OldSession {
        session_id: "claude:p-cara:conv-c1",
        provider: "claude",
        profile: "p-cara",
        conversation: "conv-c1",
        email: Some(CARA),
        updated_at: "2026-10-05T10:00:00.000Z",
    },
    OldSession {
        session_id: "grok:p-gwen:conv-g1",
        provider: "grok",
        profile: "p-gwen",
        conversation: "conv-g1",
        email: Some(GWEN),
        updated_at: "2026-10-04T10:00:00.000Z",
    },
];

/// A store with the HBR7 phase 2 schema at `path`, filled with invented rows
/// (module docs): the sessions of [`OLD_SESSIONS`], each with an email-keyed
/// sync row (the email-less copy's under the unknown key `''`) and a listing
/// row; two sync rows that link no session; a `chat_sync_accounts` row with a
/// `provider_user_id`, a throttle row and a re-key row; and the per-profile
/// outcomes, one of them an `account-email-changed` stop.
fn write_hbr7_store(path: &Path, donor: &Path) {
    // The donor: today's store writes the sealed blobs under the device's
    // key, each session under a staging conversation id.
    block_on(async {
        let db = Database::open_sqlite_path(donor, &PoolConfig::default())
            .await
            .expect("open the donor");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .expect("open the donor store");
        for (i, s) in OLD_SESSIONS.iter().enumerate() {
            let mut extra_metadata = BTreeMap::new();
            extra_metadata.insert("session_kind".to_string(), "chat".to_string());
            if let Some(email) = s.email {
                extra_metadata.insert("account_email".to_string(), email.to_string());
            }
            let account_key = match s.provider {
                "chatgpt" => "id:user-Ex4mpleAcc0untId000donor",
                "gemini" => "id:123456789012345678901",
                _ => "id:0e0e0e0e-1111-4222-8333-9dddddd0d0d0",
            };
            store
                .upsert_session(&UpsertChatSessionRequest {
                    session_id: s.session_id.to_string(),
                    provider: s.provider.to_string(),
                    profile_name: s.profile.to_string(),
                    provider_conversation_id: Some(format!("staging-{i}")),
                    origin: ChatOrigin::Human {
                        surface: ChatSurface::Backfill,
                    },
                    cipher: ChatAeadCipher::Aes256Gcm,
                    created_at: "2026-10-01T08:00:00.000Z".to_string(),
                    updated_at: s.updated_at.to_string(),
                    payload: ChatConversationPayload {
                        title: format!("Invented {}", s.conversation),
                        provider_url: None,
                        model: None,
                        turns: vec![
                            ChatTurn {
                                turn_index: 0,
                                role: ChatRole::User,
                                content: format!("question about {}", s.conversation),
                                created_at: None,
                                model: None,
                                citations: Vec::new(),
                            },
                            ChatTurn {
                                turn_index: 1,
                                role: ChatRole::Assistant,
                                content: format!("stored answer about {}", s.conversation),
                                created_at: None,
                                model: None,
                                citations: Vec::new(),
                            },
                        ],
                        extra_metadata,
                    },
                    source: Some(ChatSourceCapture {
                        provider: s.provider.to_string(),
                        schema: format!("{}.invented-capture/v1", s.provider),
                        captured_at: s.updated_at.to_string(),
                        body: format!("{{\"id\":\"{}\"}}", s.conversation),
                    }),
                    account: Some(ChatSessionAccount {
                        account_key: account_key.to_string(),
                        label: None,
                    }),
                })
                .await
                .expect("write a donor session");
        }
        db.pool().close().await;
    });

    create_hbr7_schema(path);
    let db = rusqlite::Connection::open(path).expect("open the older store");
    db.execute(
        "ATTACH DATABASE ?1 AS donor",
        [donor.to_str().expect("UTF-8 path")],
    )
    .expect("attach the donor");
    let columns = "session_id, session_kind, provider, profile_name, account_email, task_id, \
         provider_conversation_id, origin_kind, surface, in_agent_shell, incognito, ahr_session_id, \
         ahr_path, turn_count, uncompressed_bytes, compressed_bytes, aead_alg, schema_version, \
         created_at, updated_at, last_synced_at, content_hash, encrypted_summary_blob, \
         encrypted_payload_blob, encrypted_source_blob, source_uncompressed_bytes, \
         source_compressed_bytes";
    db.execute_batch(&format!(
        "INSERT INTO chat_history_meta SELECT * FROM donor.chat_history_meta;
         INSERT INTO chat_sessions ({columns}) SELECT {columns} FROM donor.chat_sessions;"
    ))
    .expect("copy the donor's sessions");
    db.execute("DETACH DATABASE donor", []).expect("detach");
    for s in &OLD_SESSIONS {
        db.execute(
            "UPDATE chat_sessions SET provider_conversation_id = ?1, account_email = ?2 WHERE session_id = ?3",
            rusqlite::params![s.conversation, s.email, s.session_id],
        )
        .expect("set the routing columns");
        let key = s.email.map_or(String::new(), |e| format!("email:{e}"));
        db.execute(
            "INSERT INTO chat_sync_conversations (provider, account_key, provider_conversation_id, \
             remote_updated_at, encrypted_envelope_blob, first_listed_at, last_listed_at, body_state, \
             fetched_remote_updated_at, fetched_at, fetched_turn_count, session_id) \
             VALUES (?1, ?2, ?3, ?4, x'00', ?4, ?4, ?5, ?6, ?4, 2, ?7)",
            rusqlite::params![
                s.provider,
                key,
                s.conversation,
                s.updated_at,
                if s.email.is_some() { "fetched" } else { "stale" },
                s.email.map(|_| s.updated_at),
                s.session_id
            ],
        )
        .expect("write a sync row");
        db.execute(
            "INSERT INTO chat_sync_listings VALUES (?1, ?2, ?3, ?4, 'default', 0, ?5)",
            rusqlite::params![s.provider, key, s.conversation, s.profile, s.updated_at],
        )
        .expect("write a listing row");
    }
    db.execute_batch(&format!(
        "INSERT INTO chat_sync_conversations (provider, account_key, provider_conversation_id, \
           remote_updated_at, first_listed_at, last_listed_at, body_state) VALUES \
           ('chatgpt', 'email:{AVERY}', 'conv-a9', '2026-10-11T10:00:00.000Z', \
            '2026-10-11T10:00:00.000Z', '2026-10-11T10:00:00.000Z', 'discovered'), \
           ('grok', 'email:{GWEN}', 'conv-g9', '2026-10-11T10:00:00.000Z', \
            '2026-10-11T10:00:00.000Z', '2026-10-11T10:00:00.000Z', 'unreadable');
         INSERT INTO chat_sync_accounts (provider, account_key, account_context, provider_user_id, \
           watermark, last_listing_completed_at, last_complete_listing_count) VALUES \
           ('chatgpt', 'email:{AVERY}', 'default', '{AVERY_ID}', '2026-10-10T10:00:00.000Z', \
            '2026-10-11T10:00:00.000Z', 5);
         INSERT INTO chat_sync_account_throttle VALUES \
           ('chatgpt', 'email:{AVERY}', '2099-01-01T00:00:00Z', 'throttled', 3, '2026-10-11T10:00:00.000Z');
         INSERT INTO chat_account_rekeys VALUES ('chatgpt', 'email:{AVERY_OLD}', 'email:{AVERY}', \
           '{AVERY_ID}', '2026-10-09T12:00:00.000Z', 'p-avery', 1, 1, 0);
         INSERT INTO chat_backfill_cursors (provider, profile_name, last_outcome, last_outcome_at, \
           last_reason, last_success_at, last_account_email) VALUES \
           ('chatgpt', 'p-avery', 'ok', '2026-10-11T10:00:00Z', NULL, '2026-10-11T10:00:00Z', '{AVERY}'), \
           ('chatgpt', 'p-wrong', 'error', '2026-10-11T11:00:00Z', 'account-email-changed', NULL, '{BLEE}'), \
           ('grok', 'p-gwen', 'ok', '2026-10-11T10:00:00Z', NULL, '2026-10-11T10:00:00Z', '{GWEN}');"
    ))
    .expect("write the listing state, throttle, re-key and outcomes");
}

/// Spec §9 test 32: the rehearsal of
/// `specs/Chat-History-Account-Key-Migration.md` on invented data. The §11
/// script, extracted verbatim, runs against a store with the HBR7 phase 2
/// schema holding an email-less copy, a `repair` rule narrowed by profile, two
/// emails of one account, two archive accounts, session-less rows, a
/// throttle row and a re-key row. `backup`, `inventory`, `d1` to `d3`,
/// `overlap`, `draft` and `check` leave the copy byte-identical; `apply`
/// refuses a malformed map, an incomplete map, a wrong `--expected` and a
/// second run, each leaving the file byte-identical; `verify` matches
/// `check`'s plan; the first open by the real `ah` merges exactly the
/// predicted copies and `status --json` lists the predicted accounts; a
/// scripted `--full-listing` backfill reads only the rows the migration made
/// `stale` and seals the right email into the repaired session.
#[test]
fn e2e_account_key_migration_procedure_migrates_a_store_written_by_ah() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_account_key_migration_procedure_migrates_a_store_written_by_ah",
    );
    require_tool("sqlite3");
    require_tool("jq");
    require_tool("awk");
    let device = Device::new();
    for (profile, emails) in [
        ("p-avery", json!({ "chatgpt": AVERY })),
        ("p-wrong", json!({ "chatgpt": BLEE, "claude": CARA })),
        ("p-gwen", json!({ "grok": GWEN })),
    ] {
        device.write_profile(profile, emails);
    }
    let scratch = TempDir::new().expect("scratch dir");
    let dir = scratch.path();
    std::fs::write(dir.join("migrate.sh"), migrate_script()).expect("write migrate.sh");
    write_hbr7_store(&device.db_path(), &dir.join("donor.sqlite"));
    let db = device.db_path();
    let db = path_str(&db);
    let backup = dir.join("backup.sqlite");
    let copy = dir.join("copy.sqlite");
    let copy_path = path_str(&copy);

    // §3 step 1: back up; a second backup to the same file is refused.
    let output = migrate(
        &mut log,
        dir,
        "backup",
        &["backup", "--db", db, "--out", path_str(&backup)],
    );
    assert!(output.status.success(), "backup failed (see the test log)");
    assert!(
        has_line(&stdout(&output), "chat_sessions: 9 rows"),
        "{}",
        stdout(&output)
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&backup).expect("backup").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the backup is private");
    }
    let again = migrate(
        &mut log,
        dir,
        "backup again",
        &["backup", "--db", db, "--out", path_str(&backup)],
    );
    assert!(!again.status.success(), "an existing --out is refused");
    std::fs::copy(&backup, &copy).expect("copy the backup");

    // Steps 2 to 6: the read-only commands leave the copy byte-identical.
    let copy_hash = sha256(&copy);
    let read_only = |log: &mut FailureLog, label: &str, args: &[&str]| -> String {
        let output = migrate(log, dir, label, args);
        assert!(output.status.success(), "{label} failed (see the test log)");
        assert_eq!(sha256(&copy), copy_hash, "{label} wrote to the copy");
        stdout(&output)
    };
    let inventory = read_only(&mut log, "inventory", &["inventory", "--db", copy_path]);
    for line in [
        format!("chatgpt | {AVERY} | 3 | 3 | p-avery"),
        "chatgpt | - | 1 | 1 | p-anon".to_string(),
        "sessions | 9".to_string(),
    ] {
        assert!(
            has_line(&inventory, &line),
            "inventory lacks {line:?}:\n{inventory}"
        );
    }
    assert!(
        inventory.lines().any(|l| l.starts_with(&format!("chatgpt | {BLEE} | 2 | 2 | "))
            && l.contains("p-blee")
            && l.contains("p-wrong")),
        "{inventory}"
    );
    let d1 = read_only(
        &mut log,
        "d1",
        &[
            "d1",
            "--db",
            copy_path,
            "--provider",
            "chatgpt",
            "--email",
            BLEE,
            "--profile",
            "p-wrong",
        ],
    );
    for line in [
        "selected sessions | 1",
        "with a copy under another email | 0",
        "with no copy under another email | 1",
    ] {
        assert!(has_line(&d1, line), "d1 lacks {line:?}:\n{d1}");
    }
    let d2 = read_only(
        &mut log,
        "d2",
        &[
            "d2",
            "--db",
            copy_path,
            "--provider",
            "chatgpt",
            "--email",
            BLEE,
            "--right",
            AVERY,
            "--profile",
            "p-wrong",
        ],
    );
    assert!(
        d2.lines().any(|l| l.starts_with("p-wrong | ") && l.ends_with(" | this")),
        "{d2}"
    );
    let d3 = read_only(
        &mut log,
        "d3",
        &[
            "d3",
            "--metadata",
            path_str(&device.metadata_path("p-wrong")),
            "--email",
            BLEE,
            "--right",
            AVERY,
        ],
    );
    assert!(has_line(&d3, "providerEmails.chatgpt: this"), "{d3}");
    assert!(!d3.contains(BLEE), "d3 never prints a value");
    // D5 (§5): what `list` would have recorded for Avery's profile.
    let listing = dir.join("listing.jsonl");
    std::fs::write(
        &listing,
        format!(
            "{}\n",
            json!({ "provider": "chatgpt", "profile": "p-avery", "state": "ok",
                    "ids": ["conv-a1", "conv-a2", "conv-a3", "conv-r1"] })
        ),
    )
    .expect("write the listing file");
    let overlap = read_only(
        &mut log,
        "overlap",
        &[
            "overlap",
            "--db",
            copy_path,
            "--provider",
            "chatgpt",
            "--email",
            BLEE,
            "--profile",
            "p-wrong",
            "--listing",
            path_str(&listing),
        ],
    );
    assert!(
        has_line(&overlap, "their conversation is in the listing | 1"),
        "{overlap}"
    );
    // §4: what `probe` would have recorded.
    let probe = dir.join("probe.tsv");
    std::fs::write(
        &probe,
        format!(
            "chatgpt\tp-avery\tok\t{AVERY_ID}\t{AVERY}\t2026-10-25T00:00:00Z\n\
             grok\tp-gwen\tok\t{GWEN_ID}\t{GWEN}\t2026-10-25T00:00:00Z\n\
             claude\tp-wrong\tsigned-out\t-\t-\t2026-10-25T00:00:00Z\n"
        ),
    )
    .expect("write the probe file");
    let draft = read_only(
        &mut log,
        "draft",
        &["draft", "--db", copy_path, "--probe", path_str(&probe)],
    );
    for line in [
        format!("chatgpt\t{AVERY}\t*\tid:{AVERY_ID}\t{AVERY}\town"),
        format!("grok\t{GWEN}\t*\tid:{GWEN_ID}\t{GWEN}\town"),
    ] {
        assert!(has_line(&draft, &line), "draft lacks {line:?}:\n{draft}");
    }
    assert!(
        draft.lines().any(|l| l.starts_with("# DECIDE") && l.contains(BLEE)),
        "{draft}"
    );
    // §6: the decided map.
    let map = dir.join("map.tsv");
    let rules = [
        format!("chatgpt\t{AVERY}\t*\tid:{AVERY_ID}\t{AVERY}\town"),
        format!("chatgpt\t{AVERY_OLD}\t*\tid:{AVERY_ID}\t{AVERY}\town"),
        format!("chatgpt\t{BLEE}\tp-wrong\tid:{AVERY_ID}\t{AVERY}\trepair"),
        format!("chatgpt\t{BLEE}\t*\tarchived:1\t{BLEE}\town"),
        format!("claude\t{CARA}\t*\tarchived:1\t{CARA}\town"),
        format!("grok\t{GWEN}\t*\tid:{GWEN_ID}\t{GWEN}\town"),
    ];
    std::fs::write(
        &map,
        format!(
            "# provider\tstored email\tprofile\taccount\tlabel\tkind\n{}\n",
            rules.join("\n")
        ),
    )
    .expect("write the map");
    let plan = read_only(
        &mut log,
        "check",
        &[
            "check",
            "--db",
            copy_path,
            "--map",
            path_str(&map),
            "--probe",
            path_str(&probe),
        ],
    );
    for line in [
        "sessions | chatgpt | archived:1 | 1".to_string(),
        format!("sessions | chatgpt | id:{AVERY_ID} | 6"),
        "sessions | claude | archived:1 | 1".to_string(),
        format!("sessions | grok | id:{GWEN_ID} | 1"),
        "copies merged at the next open | 2".to_string(),
        "conversations under two or more accounts | 0".to_string(),
        "account ids no probe reported (check each) | 0".to_string(),
        "sessions with no account (must be 0) | 0".to_string(),
        "accounts with two labels (must be 0) | 0".to_string(),
        "sync rows dropped (they link no session) | 2".to_string(),
        "expected (the --expected of apply) | 9".to_string(),
    ] {
        assert!(has_line(&plan, &line), "check lacks {line:?}:\n{plan}");
    }
    assert!(
        has_line(
            &plan,
            &format!("rule | chatgpt | - | - | id:{AVERY_ID} | own | follow | 1")
        ),
        "the email-less copy follows its conversation:\n{plan}"
    );

    // Step 8: `apply` on the live store; each refusal writes nothing.
    let live = device.db_path();
    let refuse = |log: &mut FailureLog, label: &str, map: &Path, expected: &str| -> String {
        let before = sha256(&live);
        let output = migrate(
            log,
            dir,
            label,
            &[
                "apply",
                "--db",
                db,
                "--map",
                path_str(map),
                "--expected",
                expected,
            ],
        );
        assert!(
            !output.status.success(),
            "{label} must be refused (see the test log)"
        );
        assert_eq!(sha256(&live), before, "{label} wrote to the store");
        format!(
            "{}{}",
            stdout(&output),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    let malformed = dir.join("malformed.tsv");
    std::fs::write(
        &malformed,
        format!("{}\nchatgpt\t{AVERY}\t*\tid:{AVERY_ID}\town\n", rules[1]),
    )
    .expect("write a malformed map");
    let text = refuse(&mut log, "apply (malformed map)", &malformed, "9");
    assert!(text.contains("5 fields, expected 6"), "{text}");
    let incomplete = dir.join("incomplete.tsv");
    std::fs::write(
        &incomplete,
        rules
            .iter()
            .filter(|r| !r.starts_with("claude"))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .expect("write an incomplete map");
    let text = refuse(&mut log, "apply (incomplete map)", &incomplete, "9");
    assert!(
        text.contains("FAILS: every chat session has an account"),
        "{text}"
    );
    let text = refuse(&mut log, "apply (wrong --expected)", &map, "8");
    assert!(
        text.contains("FAILS: the sessions are the ones checked"),
        "{text}"
    );

    let applied = migrate(
        &mut log,
        dir,
        "apply",
        &[
            "apply",
            "--db",
            db,
            "--map",
            path_str(&map),
            "--expected",
            "9",
        ],
    );
    assert!(applied.status.success(), "apply failed (see the test log)");
    let applied_text = stdout(&applied);
    for line in [
        "sessions moved | 9",
        "accounts | 4",
        "sync rows kept | 7",
        "sync rows to read again | 3",
    ] {
        assert!(
            has_line(&applied_text, line),
            "apply lacks {line:?}:\n{applied_text}"
        );
    }
    let text = refuse(&mut log, "apply (second run)", &map, "9");
    assert!(
        text.contains("FAILS: the store is an email-keyed store (HBR7) that is not migrated yet"),
        "{text}"
    );

    // §9 item 1: `verify` matches the plan.
    let verify = migrate(&mut log, dir, "verify", &["verify", "--db", db]);
    assert!(verify.status.success(), "verify failed (see the test log)");
    let verified = stdout(&verify);
    let sessions_lines = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|l| l.starts_with("sessions | "))
            .map(String::from)
            .collect()
    };
    assert_eq!(
        sessions_lines(&verified),
        sessions_lines(&plan),
        "{verified}"
    );
    for line in [
        "copies merged at the next open | 2",
        "conversations under two or more accounts | 0",
        "sessions without an account | 0",
        "sessions whose account is not recorded | 0",
        "sync rows under an email or unknown key | 0",
        "sync rows whose account differs from their session | 0",
        "profiles pointing at no account | 0",
        "listing and account rows | 0",
        "ok",
    ] {
        assert!(
            has_line(&verified, line),
            "verify lacks {line:?}:\n{verified}"
        );
    }
    // Step 8's metadata step for the repaired email D3 classified `this`.
    let jq = Command::new("sh")
        .arg("-c")
        .arg(
            "jq --arg p \"$P\" 'del(.providerEmails[$p])' \"$M\" > \"$M.new\" \
             && chmod --reference=\"$M\" \"$M.new\" && mv \"$M.new\" \"$M\"",
        )
        .env("P", "chatgpt")
        .env("M", device.metadata_path("p-wrong"))
        .reliable_output()
        .expect("run jq");
    assert!(jq.status.success(), "the metadata step failed");

    // §9 items 2 and 3: the first open by HBR8 merges the predicted copies.
    let status = device.run_json(
        &mut log,
        "status (first open)",
        &["chat-history", "status", "--json"],
    );
    assert_eq!(
        status["mergedDuplicates"]["chatgpt"]["rowsRemoved"], 2,
        "{status}"
    );
    assert_eq!(status["conflictingAccountGroups"], 0, "{status}");
    let accounts: BTreeSet<(String, String, String, bool)> = status["summary"]["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .filter(|a| a["accountKey"].is_string())
        .map(|a| {
            (
                a["provider"].as_str().unwrap_or_default().to_string(),
                a["accountKey"].as_str().unwrap_or_default().to_string(),
                a["accountEmail"].as_str().unwrap_or_default().to_string(),
                a["archived"] == true,
            )
        })
        .collect();
    assert_eq!(
        accounts,
        BTreeSet::from([
            (
                "chatgpt".to_string(),
                format!("id:{AVERY_ID}"),
                AVERY.to_string(),
                false
            ),
            (
                "chatgpt".to_string(),
                "archived:1".to_string(),
                BLEE.to_string(),
                true
            ),
            (
                "claude".to_string(),
                "archived:1".to_string(),
                CARA.to_string(),
                true
            ),
            (
                "grok".to_string(),
                format!("id:{GWEN_ID}"),
                GWEN.to_string(),
                false
            ),
        ]),
        "{status}"
    );
    let kinds: Vec<&str> = status["attention"]
        .as_array()
        .expect("attention")
        .iter()
        .map(|g| g["kind"].as_str().unwrap_or(""))
        .collect();
    assert!(
        !kinds.contains(&"unreadable"),
        "archive and dropped rows need no attention: {kinds:?}"
    );

    // §9 item 4: Avery's full listing reads only the rows `apply` made stale
    // and seals the right email into the repaired session.
    let host = SyncHost::new(device.root.path());
    let listed: Vec<Conv> = OLD_SESSIONS
        .iter()
        .filter(|s| {
            s.provider == "chatgpt"
                && ["conv-a1", "conv-a2", "conv-a3", "conv-r1"].contains(&s.conversation)
        })
        .filter(|s| !["chatgpt:p-old:conv-a1", "chatgpt:p-anon:conv-a2"].contains(&s.session_id))
        .map(|s| {
            Conv::new(
                s.conversation,
                chrono::DateTime::parse_from_rfc3339(s.updated_at)
                    .expect("time")
                    .with_timezone(&chrono::Utc),
            )
        })
        .collect();
    install_listing(
        &host,
        "p-avery",
        "default",
        false,
        &chatgpt_pages(&sync_host::sorted(&listed), 100),
        Some((AVERY, &["default"])),
    );
    install_listing(
        &host,
        "p-avery",
        "default",
        true,
        &chatgpt_pages(&[], 100),
        None,
    );
    host.sign_in_id("p-avery", "chatgpt", AVERY_ID);
    host.answer_fetch_default(
        "p-avery",
        &thread_answer("chatgpt", "__ID__", "read again after the migration", true),
    );
    let swept = device.backfill(&mut log, &host, "p-avery", &["--full-listing"]);
    assert_eq!(swept["outcome"], "ok", "{swept}");
    assert_eq!(swept["accountKey"], format!("id:{AVERY_ID}"), "{swept}");
    let mut read = host.fetched_ids();
    read.sort();
    assert_eq!(
        read,
        ["conv-a1", "conv-a2", "conv-r1"],
        "the rows the migration made stale, and only they, are read"
    );
    let repaired = block_on(async {
        let db = Database::open_sqlite_path(&device.db_path(), &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .expect("open the store");
        // The store the CLI reads: `history.sqlite` (SDS3).
        let backend = ah_local_db::history::open_history_backend(store)
            .await
            .expect("open the history store");
        let session = backend
            .sessions()
            .get_session("chatgpt:p-wrong:conv-r1")
            .await
            .expect("read")
            .expect("the repaired session keeps its id");
        db.pool().close().await;
        session
    });
    assert_eq!(
        repaired.account_key.as_deref(),
        Some(format!("id:{AVERY_ID}").as_str())
    );
    assert_eq!(
        repaired.payload.extra_metadata.get("account_email").map(String::as_str),
        Some(AVERY),
        "the right email is sealed into the repaired session"
    );
    assert_eq!(
        repaired.payload.turns[1].content,
        "read again after the migration"
    );
}
