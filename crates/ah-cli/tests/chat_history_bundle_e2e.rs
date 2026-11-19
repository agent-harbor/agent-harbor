// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR4 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! `ah chat-history export` / `import` move history between devices of one
//! vault as a sealed, signed `AHH1` bundle
//! (`specs/Encrypted-Chat-History-Database.md` § "Moving history between
//! devices", `specs/CLI/chat-history.md`).
//!
//! Every test drives the real `ah` binary against real files: a real vault on
//! each simulated device (`ah credentials init`, so the identity X25519 and
//! Ed25519 keys are the real ones in `umk.json`), and the real chat history
//! store (`daemon.sqlite`), each device sealed under its own history key.
//! Device B joins device A's vault by receiving A's `umk.json`, which is what
//! enrollment gives a device (the HBR1 suites do the same); device C creates
//! a vault of its own. Nothing is mocked: export and import never reach the
//! network, so not even the vault relay stand-in
//! (`common/mock_vault_relay.rs`) is needed. Sessions are seeded and read back
//! through the `ah-local-db` library with each device's own key, so every
//! comparison is between decrypted contents, and "writes nothing" compares
//! every row of every table of `daemon.sqlite` before and after.
//!
//! Fixtures use invented identities only (`alice.example@example.test`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_local_db::chat_history::{
    BundleBuilder, BundleEntry, BundleExportFilter, BundleHeader, ChatAeadCipher, ChatCitation,
    ChatConversationPayload, ChatOrigin, ChatRole, ChatSourceCapture, ChatSurface, ChatTurn,
    EncryptedChatHistoryStore, ParsedBundle, SymmetricKey,
};
use ah_local_db::{Database, PoolConfig};
use serde_json::Value;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/isolated_keychain.rs"]
mod isolated_keychain;
use failure_log::FailureLog;

const SUITE: &str = "chat-history-bundle";
const PASSPHRASE: &str = "history-bundle-test-passphrase";
const PROFILE: &str = "alice.example@example.test";
/// A word that appears in every seeded turn and source capture, and must never
/// appear in a bundle in the clear.
const SENTINEL: &str = "zephyrquokka";

/// One simulated device: its own home, vault and chat history store, sealed
/// under its own history master key.
struct Device {
    root: TempDir,
    history_key: [u8; 32],
}

impl Device {
    fn new(key_byte: u8) -> Self {
        let device = Self {
            root: TempDir::new().expect("device tempdir"),
            history_key: [key_byte; 32],
        };
        std::fs::create_dir_all(device.home()).expect("mkdir home");
        // macOS keeps the history key in the login Keychain only; give this
        // home one of its own (see the module).
        isolated_keychain::provision(&device.home());
        std::fs::create_dir_all(device.runtime_dir()).expect("mkdir runtime dir");
        // A pre-provisioned chat history master key: on Linux it keeps the
        // store off the Secret Service, which a headless test host may not
        // have; on macOS the first `ah` imports it into the test keychain.
        std::fs::write(device.key_file(), device.history_key).expect("write chat history key");
        device
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn runtime_dir(&self) -> PathBuf {
        self.root.path().join("run")
    }

    fn key_file(&self) -> PathBuf {
        self.root.path().join("chat-history.master.key")
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home().join("credentials")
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
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            // No session bus: the history key comes from the key file and the
            // vault opens with the passphrase, never from the runner's keyring.
            .env("XDG_RUNTIME_DIR", self.runtime_dir())
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.root.path().join("profiles"),
            )
            .env("AH_CHAT_HISTORY_KEY_FILE", self.key_file())
            // The OS store is this test's own (`isolated_keychain`): a test
            // run may use it only when the harness says so.
            .env(ah_local_db::TEST_ISOLATED_OS_STORE_ENV, "1")
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("NO_COLOR", "1")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_ELECTRON_PATH")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL");
        command
    }

    fn run(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let output = self.command(args).reliable_output().expect("spawn ah");
        log.output(label, &output);
        output
    }

    fn run_json(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Value {
        let output = self.run(log, label, args);
        assert!(output.status.success(), "{label} failed (see the test log)");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"))
    }

    /// Run a command that must fail, returning its `error.code`.
    fn run_failing(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> String {
        let output = self.run(log, label, args);
        assert!(
            !output.status.success(),
            "{label} must fail (see the test log)"
        );
        let value: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"));
        value["error"]["code"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: no error code in {value}"))
            .to_string()
    }

    /// Create a new vault on this device (a real first device).
    fn create_vault(&self, log: &mut FailureLog, name: &str) {
        let output = self.run(
            log,
            "credentials init",
            &["credentials", "init", "--device-name", name],
        );
        assert!(
            output.status.success(),
            "credentials init failed (see the test log)"
        );
    }

    /// Join the vault `other` created: receive its `umk.json`, as an enrolled
    /// device holds it.
    fn join_vault_of(&self, other: &Device) {
        let vault_dir = self.credentials_dir().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("mkdir vault");
        std::fs::copy(
            other.credentials_dir().join("vault/umk.json"),
            vault_dir.join("umk.json"),
        )
        .expect("share the wrapped UMK");
    }

    fn vault(&self) -> ah_vault::Vault {
        ah_vault::Vault::open(self.credentials_dir())
    }

    fn import(&self, log: &mut FailureLog, label: &str, bundle: &Path) -> Value {
        self.run_json(
            log,
            label,
            &["chat-history", "import", path_str(bundle), "--json"],
        )
    }

    fn import_failing(&self, log: &mut FailureLog, label: &str, bundle: &Path) -> String {
        self.run_failing(
            log,
            label,
            &["chat-history", "import", path_str(bundle), "--json"],
        )
    }

    fn export(&self, log: &mut FailureLog, output: &Path) -> Value {
        self.run_json(
            log,
            "export",
            &[
                "chat-history",
                "export",
                "--to-device",
                "device-b",
                "--output",
                path_str(output),
                "--json",
            ],
        )
    }

    /// Write `entries` into this device's store through the store's upsert.
    fn seed(&self, entries: &[BundleEntry]) {
        block_on(async {
            let (db, store) = self.open_store().await;
            // Through the store the CLI uses: `history.sqlite` (SDS3).
            let backend = ah_local_db::history::open_history_backend(store)
                .await
                .expect("open the history store");
            for entry in entries {
                backend
                    .sessions()
                    .upsert_session(&entry.clone().into_upsert_request())
                    .await
                    .expect("seed a session");
            }
            drop(backend);
            db.pool().close().await;
        });
    }

    /// Every exportable session of this device, decrypted with its own key.
    fn entries(&self) -> BTreeMap<String, BundleEntry> {
        block_on(async {
            let (db, store) = self.open_store().await;
            let backend = ah_local_db::history::open_history_backend(store)
                .await
                .expect("open the history store");
            let sessions = backend.sessions();
            let mut out = BTreeMap::new();
            for id in sessions
                .bundle_session_ids(&BundleExportFilter::default())
                .await
                .expect("list sessions")
            {
                let entry = ah_local_db::chat_history::bundle_entry_from(sessions, &id)
                    .await
                    .expect("read")
                    .expect("present");
                out.insert(id, entry);
            }
            drop(backend);
            db.pool().close().await;
            out
        })
    }

    async fn open_store(&self) -> (Database, EncryptedChatHistoryStore) {
        let db = Database::open_sqlite_path(&self.db_path(), &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(self.history_key),
        )
        .await
        .expect("open the chat history store");
        (db, store)
    }

    /// Every row of every table of the store, `daemon.sqlite`'s and
    /// `history.sqlite`'s (SDS3), in a stable order.
    fn dump(&self) -> BTreeMap<String, Vec<Vec<Option<Vec<u8>>>>> {
        let db = history_db::open_history_view(&self.db_path(), &self.key_file(), true);
        // Each table under the file it is in, whichever schema name the
        // connection gives that file.
        let schemas: &[(&str, &str)] = if history_db::has_history(&self.db_path()) {
            &[("main", "history"), ("daemon", "daemon")]
        } else {
            &[("main", "daemon")]
        };
        let mut tables: Vec<(String, String)> = Vec::new();
        for (schema, file) in schemas {
            let mut listed: Vec<(String, String)> = db
                .prepare(&format!(
                    "SELECT name FROM {schema}.sqlite_master WHERE type = 'table' ORDER BY name"
                ))
                .expect("list tables")
                .query_map([], |row| row.get::<_, String>(0))
                .expect("query tables")
                .map(|t| {
                    let t = t.expect("table name");
                    (format!("{file}.{t}"), format!("{schema}.\"{t}\""))
                })
                .collect();
            tables.append(&mut listed);
        }
        let mut out = BTreeMap::new();
        for (label, table) in tables {
            let mut statement =
                db.prepare(&format!("SELECT * FROM {table}")).expect("prepare dump");
            let columns = statement.column_count();
            let mut rows: Vec<Vec<Option<Vec<u8>>>> = statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|i| {
                            Ok(match row.get_ref(i)? {
                                rusqlite::types::ValueRef::Null => None,
                                rusqlite::types::ValueRef::Text(t)
                                | rusqlite::types::ValueRef::Blob(t) => Some(t.to_vec()),
                                rusqlite::types::ValueRef::Integer(n) => {
                                    Some(n.to_string().into_bytes())
                                }
                                rusqlite::types::ValueRef::Real(r) => {
                                    Some(r.to_string().into_bytes())
                                }
                            })
                        })
                        .collect()
                })
                .expect("dump rows")
                .map(|r| r.expect("row"))
                .collect();
            rows.sort();
            // An empty table is left out: the first open of the store
            // creates `history.sqlite`'s empty schema (SDS3), which is not a
            // write of the import's.
            if !rows.is_empty() {
                out.insert(label, rows);
            }
        }
        out
    }

    /// One sealed column of one session, as stored (the SDS8 store's).
    fn stored_blob(&self, session_id: &str, column: &str) -> Vec<u8> {
        let db = rusqlite::Connection::open_with_flags(
            self.db_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open daemon.sqlite read-only");
        db.query_row(
            &format!("SELECT {column} FROM chat_sessions WHERE session_id = ?1"),
            [session_id],
            |row| row.get(0),
        )
        .expect("stored blob")
    }
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("UTF-8 temp path")
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(future)
}

fn session_id(provider: &str, conversation: &str) -> String {
    format!("{provider}:{PROFILE}:{conversation}")
}

/// The account of the invented sessions of `provider` (HBR8,
/// `specs/Chat-History-Sync-State.md` §4.1): an invented id of the
/// provider's shape (§4.1.2).
fn account_key(provider: &str) -> String {
    let id = match provider {
        "chatgpt" => "user-Ex4mpleAcc0untId0000000a",
        "gemini" => "123456789012345678901",
        "claude" => "0e0e0e0e-1111-4222-8333-94444444444a",
        _ => "0e0e0e0e-1111-4222-8333-94444444444b",
    };
    format!("id:{id}")
}

/// A human, backfilled chat session. `captured` adds a source capture, as a
/// read through the provider's endpoint has; without it the session is a
/// page-scraped copy.
fn session(
    provider: &str,
    conversation: &str,
    updated_at: &str,
    text: &str,
    captured: bool,
) -> BundleEntry {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    extra_metadata.insert("account_email".to_string(), PROFILE.to_string());
    BundleEntry {
        session_id: session_id(provider, conversation),
        provider: provider.to_string(),
        profile_name: PROFILE.to_string(),
        provider_conversation_id: Some(conversation.to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-10-01T08:00:00.000Z".to_string(),
        updated_at: updated_at.to_string(),
        payload: ChatConversationPayload {
            title: format!("Conversation {conversation}"),
            provider_url: Some(format!("https://{provider}.example.test/c/{conversation}")),
            model: Some("model-test".to_string()),
            turns: vec![
                ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content: format!("question about {SENTINEL} ({text})"),
                    created_at: Some("2026-10-01T08:00:00.000Z".to_string()),
                    model: None,
                    citations: Vec::new(),
                },
                ChatTurn {
                    turn_index: 1,
                    role: ChatRole::Assistant,
                    content: format!("{text}: {SENTINEL} answers [1]"),
                    created_at: Some("2026-10-01T08:00:05.000Z".to_string()),
                    model: Some("model-test-turn".to_string()),
                    citations: vec![ChatCitation {
                        index: 1,
                        url: Some("https://docs.example.test/page".to_string()),
                        title: Some("Example docs".to_string()),
                        cited_text: Some(format!("cited {text}")),
                        kind: None,
                    }],
                },
            ],
            extra_metadata,
        },
        source: captured.then(|| ChatSourceCapture {
            provider: provider.to_string(),
            schema: format!("{provider}.test-endpoint/v1"),
            captured_at: "2026-10-01T09:00:00.000Z".to_string(),
            body: format!("{{\"raw\":\"{text} {SENTINEL}\"}}"),
        }),
        account_key: Some(account_key(provider)),
        account_email: Some(PROFILE.to_string()),
        account_archived: false,
    }
}

/// Four sessions of device A: two captured ChatGPT conversations, a captured
/// Claude one and a page-scraped Gemini one.
fn seed_a(a: &Device) -> Vec<BundleEntry> {
    let sessions = vec![
        session(
            "chatgpt",
            "conv-1",
            "2026-10-02T10:00:00.000Z",
            "first",
            true,
        ),
        session(
            "chatgpt",
            "conv-2",
            "2026-10-03T10:00:00.000Z",
            "second",
            true,
        ),
        session(
            "claude",
            "conv-3",
            "2026-10-04T10:00:00.000Z",
            "third",
            true,
        ),
        session(
            "gemini",
            "conv-4",
            "2026-10-05T10:00:00.000Z",
            "fourth",
            false,
        ),
    ];
    a.seed(&sessions);
    sessions
}

/// Devices A and B of one vault, and the bundle A exported, at `dir/h.ahh`.
fn two_devices_and_bundle(log: &mut FailureLog, dir: &Path) -> (Device, Device, PathBuf) {
    let a = Device::new(7);
    a.create_vault(log, "device-a");
    let b = Device::new(9);
    b.join_vault_of(&a);
    seed_a(&a);
    let bundle = dir.join("h.ahh");
    let report = a.export(log, &bundle);
    assert_eq!(report["sessionCount"], 4, "{report}");
    assert_eq!(report["withSourceCount"], 3, "{report}");
    (a, b, bundle)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Export from A, import on B: every session arrives with its turns,
/// citations and source capture exactly, re-sealed under B's key and searchable
/// on B.
#[test]
fn chat_history_bundle_round_trip() {
    let mut log = FailureLog::new(SUITE, "round_trip");
    let dir = TempDir::new().expect("tempdir");
    let (a, b, bundle) = two_devices_and_bundle(&mut log, dir.path());
    let a_entries = a.entries();

    // Vacuity guards on the seed: four sessions, three captures, citations.
    assert_eq!(a_entries.len(), 4);
    assert_eq!(a_entries.values().filter(|e| e.source.is_some()).count(), 3);
    assert!(
        a_entries
            .values()
            .all(|e| e.payload.turns.iter().any(|t| !t.citations.is_empty()))
    );

    let bytes = std::fs::read(&bundle).expect("read bundle");
    assert_eq!(&bytes[..4], b"AHH1");
    assert!(
        !contains(&bytes, SENTINEL.as_bytes()),
        "content in the clear"
    );
    assert!(
        !contains(&bytes, b"Conversation conv-1"),
        "title in the clear"
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&bundle).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the bundle is private");
    }

    let report = b.import(&mut log, "import on B", &bundle);
    assert_eq!(report["inserted"], 4, "{report}");
    assert_eq!(report["updated"], 0, "{report}");
    assert_eq!(report["skipped"]["total"], 0, "{report}");
    let a_device = a.vault().read_this_device().expect("A's device record").id;
    assert!(!a_device.is_empty());
    assert_eq!(report["sourceDevice"], a_device.as_str(), "{report}");
    assert_eq!(report["recipientDevice"], "device-b", "{report}");

    // B decrypts, with its own key, exactly what A holds.
    assert_eq!(b.entries(), a_entries);

    // Re-sealed, not copied: B keeps the sessions under its own key. With
    // the SDS8 store each row's blobs are sealed under the device's key, so
    // B's differ from A's; with `history.sqlite` (SDS3) every page of B's file
    // is encrypted under B's key, which differs from A's, and no content is
    // in the clear in it.
    if history_db::has_history(&b.db_path()) {
        assert_ne!(
            history_db::history_key_hex(&a.key_file()),
            history_db::history_key_hex(&b.key_file())
        );
        let file = std::fs::read(history_db::history_path(&b.db_path())).expect("read");
        assert!(
            !contains(&file, SENTINEL.as_bytes()),
            "content in the clear on B"
        );
    } else {
        for id in a_entries.keys() {
            for column in ["encrypted_payload_blob", "encrypted_summary_blob"] {
                assert_ne!(a.stored_blob(id, column), b.stored_blob(id, column));
            }
        }
    }

    // Re-indexed under B's blind-index key.
    let hits = b.run_json(
        &mut log,
        "search on B",
        &["chat-history", "search", SENTINEL, "--json"],
    );
    let mut found: Vec<String> = hits
        .as_array()
        .expect("search hits")
        .iter()
        .map(|h| h["sessionId"].as_str().expect("id").to_string())
        .collect();
    found.sort();
    assert_eq!(found, a_entries.keys().cloned().collect::<Vec<_>>());
}

/// A device of another vault cannot import the bundle, and nothing is
/// written to its store; a device of the vault can.
#[test]
fn chat_history_bundle_wrong_recipient_rejected() {
    let mut log = FailureLog::new(SUITE, "wrong_recipient");
    let dir = TempDir::new().expect("tempdir");
    let (_a, b, bundle) = two_devices_and_bundle(&mut log, dir.path());

    let c = Device::new(11);
    c.create_vault(&mut log, "device-c");
    c.seed(&[session(
        "chatgpt",
        "conv-c",
        "2026-10-06T00:00:00.000Z",
        "c",
        true,
    )]);
    let before = c.dump();
    assert_eq!(c.entries().len(), 1);

    let code = c.import_failing(&mut log, "import on C", &bundle);
    assert_eq!(code, "wrong-recipient");
    assert_eq!(c.dump(), before, "a rejected import wrote to C's store");

    // Positive control: the same file imports on B.
    let report = b.import(&mut log, "import on B", &bundle);
    assert_eq!(report["inserted"], 4, "{report}");
}

/// A bundle sealed to this vault but signed with another vault's identity key
/// is rejected before any write, whichever signer key its header names.
#[test]
fn chat_history_bundle_wrong_signer_rejected() {
    let mut log = FailureLog::new(SUITE, "wrong_signer");
    let dir = TempDir::new().expect("tempdir");
    let a = Device::new(7);
    a.create_vault(&mut log, "device-a");
    let b = Device::new(9);
    b.join_vault_of(&a);
    let c = Device::new(11);
    c.create_vault(&mut log, "device-c");
    let entries = seed_a(&a);
    b.seed(&[session(
        "chatgpt",
        "conv-b",
        "2026-10-06T00:00:00.000Z",
        "b",
        true,
    )]);
    let before = b.dump();

    let ours = a.vault().read_wrapped().expect("A's umk.json");
    let theirs = c.vault().read_wrapped().expect("C's umk.json");
    let mut c_vault = c.vault();
    c_vault.unlock(PASSPHRASE).expect("unlock C's vault");
    let forge = |claimed_signer: [u8; 32], vault: &mut ah_vault::Vault| -> Vec<u8> {
        let header = BundleHeader {
            source_device: "device-a".to_string(),
            recipient_device: "device-b".to_string(),
            recipient_x25519_public: ours.x25519_public,
            signer_ed25519_public: claimed_signer,
            created_at_ms: 1_790_000_000_000,
            session_count: entries.len() as u32,
        };
        let mut builder = BundleBuilder::new(&header).expect("bundle");
        for entry in &entries {
            builder.push(entry).expect("push");
        }
        builder
            .finish(|digest| vault.sign_chat_history_bundle(digest).map_err(|e| e.to_string()))
            .expect("sign")
    };

    for (claimed, expected) in [
        (theirs.ed25519_public, "unknown-source"),
        (ours.ed25519_public, "bad-signature"),
    ] {
        let path = dir.path().join(format!("{expected}.ahh"));
        std::fs::write(&path, forge(claimed, &mut c_vault)).expect("write forged bundle");
        let code = b.import_failing(&mut log, expected, &path);
        assert_eq!(code, expected);
        assert_eq!(b.dump(), before, "{expected}: a rejected import wrote");
    }

    // Negative control: the same entries signed with this vault's key import.
    let mut a_vault = a.vault();
    a_vault.unlock(PASSPHRASE).expect("unlock A's vault");
    let path = dir.path().join("genuine.ahh");
    std::fs::write(&path, forge(ours.ed25519_public, &mut a_vault)).expect("write");
    let report = b.import(&mut log, "genuine", &path);
    assert_eq!(report["inserted"], 4, "{report}");
}

/// A changed byte in every field class fails with its code and writes
/// nothing. (The unit test `bundle_every_byte_flip_rejected` flips every
/// byte; this test runs the real binary on one byte per class.)
#[test]
fn chat_history_bundle_tamper_rejected() {
    let mut log = FailureLog::new(SUITE, "tamper");
    let dir = TempDir::new().expect("tempdir");
    let (_a, b, bundle) = two_devices_and_bundle(&mut log, dir.path());
    b.seed(&[session(
        "chatgpt",
        "conv-b",
        "2026-10-06T00:00:00.000Z",
        "b",
        true,
    )]);
    let before = b.dump();

    let bytes = std::fs::read(&bundle).expect("read bundle");
    let layout = ParsedBundle::parse(&bytes).expect("parse").layout().clone();
    assert_eq!(layout.frames.len(), 4);
    let last_frame = layout.frames.last().expect("frame").clone();
    let flip = |at: usize| -> Vec<u8> {
        let mut t = bytes.clone();
        t[at] ^= 0x01;
        t
    };
    let set = |range: &std::ops::Range<usize>, value: &[u8]| -> Vec<u8> {
        let mut t = bytes.clone();
        t[range.clone()].copy_from_slice(value);
        t
    };
    let mid = |r: &std::ops::Range<usize>| r.start + r.len() / 2;
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("magic", flip(layout.magic.start), "not-a-bundle"),
        ("version", flip(layout.version.start), "unsupported-version"),
        ("reserved", flip(layout.reserved.start), "malformed"),
        (
            "source label length",
            set(&layout.source_label_len, &[0xff]),
            "malformed",
        ),
        (
            "source label",
            flip(layout.source_label.start),
            "bad-signature",
        ),
        (
            "recipient label",
            flip(layout.recipient_label.start),
            "bad-signature",
        ),
        (
            "recipient key",
            flip(layout.recipient_key.start),
            "wrong-recipient",
        ),
        (
            "signer key",
            flip(layout.signer_key.start),
            "unknown-source",
        ),
        (
            "created at",
            flip(layout.created_at.end - 1),
            "bad-signature",
        ),
        (
            "session count",
            flip(layout.session_count.end - 1),
            "malformed",
        ),
        (
            "wrapped key length",
            set(&layout.wrapped_key_len, &[0xff, 0xff]),
            "malformed",
        ),
        (
            "wrapped key, first byte",
            flip(layout.wrapped_key.start),
            "bad-signature",
        ),
        (
            "wrapped key, middle byte",
            flip(mid(&layout.wrapped_key)),
            "bad-signature",
        ),
        (
            "wrapped key, last byte",
            flip(layout.wrapped_key.end - 1),
            "bad-signature",
        ),
        ("body length", flip(layout.body_len.start), "truncated"),
        (
            "entry length",
            set(&layout.frames[0].0, &[0xff, 0xff, 0xff, 0xff]),
            "malformed",
        ),
        (
            "first entry",
            flip(layout.frames[0].1.start),
            "bad-signature",
        ),
        (
            "middle of an entry",
            flip(mid(&layout.frames[1].1)),
            "bad-signature",
        ),
        (
            "last entry, last byte",
            flip(last_frame.1.end - 1),
            "bad-signature",
        ),
        (
            "signature, first byte",
            flip(layout.signature.start),
            "bad-signature",
        ),
        (
            "signature, last byte",
            flip(layout.signature.end - 1),
            "bad-signature",
        ),
    ];
    for (class, tampered, expected) in cases {
        assert_ne!(tampered, bytes, "{class}: nothing was changed");
        let path = dir.path().join("tampered.ahh");
        std::fs::write(&path, &tampered).expect("write tampered bundle");
        let code = b.import_failing(&mut log, class, &path);
        assert_eq!(code, expected, "{class}");
        assert_eq!(b.dump(), before, "{class}: a rejected import wrote");
    }

    // Negative control: the untampered bundle imports.
    let report = b.import(&mut log, "untampered", &bundle);
    assert_eq!(report["inserted"], 4, "{report}");
}

/// A cut anywhere is reported as truncated and a trailing byte as
/// malformed; neither writes.
#[test]
fn chat_history_bundle_truncated_rejected() {
    let mut log = FailureLog::new(SUITE, "truncated");
    let dir = TempDir::new().expect("tempdir");
    let (_a, b, bundle) = two_devices_and_bundle(&mut log, dir.path());
    b.seed(&[session(
        "chatgpt",
        "conv-b",
        "2026-10-06T00:00:00.000Z",
        "b",
        true,
    )]);
    let before = b.dump();

    let bytes = std::fs::read(&bundle).expect("read bundle");
    let layout = ParsedBundle::parse(&bytes).expect("parse").layout().clone();
    let cuts = [
        ("inside the header", 10),
        ("inside the wrapped key", layout.wrapped_key.start + 5),
        ("at the start of the body", layout.body_len.end),
        ("inside an entry", layout.frames[1].1.start + 3),
        ("inside the signature", layout.signature.start + 32),
        ("one byte short", bytes.len() - 1),
    ];
    for (place, len) in cuts {
        let path = dir.path().join("cut.ahh");
        std::fs::write(&path, &bytes[..len]).expect("write cut bundle");
        assert_eq!(
            b.import_failing(&mut log, place, &path),
            "truncated",
            "{place}"
        );
        assert_eq!(b.dump(), before, "{place}: a rejected import wrote");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    let path = dir.path().join("longer.ahh");
    std::fs::write(&path, &longer).expect("write longer bundle");
    assert_eq!(
        b.import_failing(&mut log, "trailing byte", &path),
        "malformed"
    );
    assert_eq!(b.dump(), before, "trailing byte: a rejected import wrote");
}

/// Import applies the precedence rules (a captured row survives a
/// page-scraped copy, newer wins, a tie keeps the local row), a dry run
/// reports the same and writes nothing, and a second import changes nothing.
#[test]
fn chat_history_bundle_import_idempotent_and_precedence() {
    let mut log = FailureLog::new(SUITE, "idempotent_precedence");
    let dir = TempDir::new().expect("tempdir");
    let a = Device::new(7);
    a.create_vault(&mut log, "device-a");
    let b = Device::new(9);
    b.join_vault_of(&a);

    let t = |day: u32| format!("2026-10-{day:02}T12:00:00.000Z");
    let local_x = session("chatgpt", "x", &t(1), "B captured", true);
    let local_z = session("chatgpt", "z", &t(5), "B newer", true);
    b.seed(&[
        local_x.clone(),
        session("chatgpt", "y", &t(1), "B older", true),
        local_z.clone(),
        session("gemini", "v", &t(3), "B scraped", false),
    ]);
    let remote_y = session("chatgpt", "y", &t(4), "A newer", true);
    let remote_v = session("gemini", "v", &t(3), "A captured", true);
    let remote_w = session("claude", "w", &t(2), "A only", true);
    a.seed(&[
        session("chatgpt", "x", &t(2), "A scraped", false),
        remote_y.clone(),
        session("chatgpt", "z", &t(3), "A older", true),
        remote_v.clone(),
        remote_w.clone(),
    ]);
    let bundle = dir.path().join("h.ahh");
    assert_eq!(a.export(&mut log, &bundle)["sessionCount"], 5);

    let actions = |report: &Value| -> BTreeMap<String, String> {
        report["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|s| {
                let action = match s["reason"].as_str() {
                    Some(reason) => format!("skipped:{reason}"),
                    None => s["action"].as_str().expect("action").to_string(),
                };
                (s["sessionId"].as_str().expect("id").to_string(), action)
            })
            .collect()
    };
    let expected: BTreeMap<String, String> = [
        (session_id("chatgpt", "x"), "skipped:kept-captured"),
        (session_id("chatgpt", "y"), "updated"),
        (session_id("chatgpt", "z"), "skipped:older"),
        (session_id("gemini", "v"), "updated"),
        (session_id("claude", "w"), "inserted"),
    ]
    .into_iter()
    .map(|(k, v)| (k, v.to_string()))
    .collect();

    // A dry run reports the decisions and writes nothing.
    let before = b.dump();
    let dry = b.run_json(
        &mut log,
        "dry run",
        &[
            "chat-history",
            "import",
            path_str(&bundle),
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(dry["dryRun"], true);
    assert_eq!(actions(&dry), expected);
    assert_eq!(b.dump(), before, "a dry run wrote");

    let first = b.import(&mut log, "first import", &bundle);
    assert_eq!(actions(&first), expected);
    assert_eq!(
        (&first["inserted"], &first["updated"]),
        (&Value::from(1), &Value::from(2)),
        "{first}"
    );
    assert_eq!(first["skipped"]["keptCaptured"], 1, "{first}");
    assert_eq!(first["skipped"]["older"], 1, "{first}");
    assert_eq!(first["skipped"]["unchanged"], 0, "{first}");

    let stored = b.entries();
    assert_eq!(
        stored[&session_id("chatgpt", "x")],
        local_x,
        "the captured row survives"
    );
    assert_eq!(
        stored[&session_id("chatgpt", "z")],
        local_z,
        "the newer local row stays"
    );
    assert_eq!(stored[&session_id("chatgpt", "y")], remote_y);
    assert_eq!(stored[&session_id("gemini", "v")], remote_v);
    assert_eq!(stored[&session_id("claude", "w")], remote_w);

    // A second import changes nothing, down to the last byte of the store.
    let after_first = b.dump();
    let second = b.import(&mut log, "second import", &bundle);
    assert_eq!(
        (&second["inserted"], &second["updated"]),
        (&Value::from(0), &Value::from(0))
    );
    assert_eq!(second["skipped"]["unchanged"], 3, "{second}");
    assert_eq!(second["skipped"]["older"], 1, "{second}");
    assert_eq!(second["skipped"]["keptCaptured"], 1, "{second}");
    assert_eq!(b.dump(), after_first, "a second import wrote");
}

/// One row of a device's `chat_accounts`, as text: `(account key, provider
/// account id, label, archived)`.
fn accounts_of(device: &Device) -> Vec<(String, Option<String>, Option<String>, bool)> {
    let db = rusqlite::Connection::open_with_flags(
        device.db_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open daemon.sqlite read-only");
    let mut statement = db
        .prepare(
            "SELECT provider || ' ' || account_key, provider_account_id, email, archived_at IS NOT NULL \
             FROM chat_accounts ORDER BY provider, account_key",
        )
        .expect("prepare");
    statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query")
        .map(|r| r.expect("row"))
        .collect()
}

/// Spec `Chat-History-Sync-State.md` §9 test 30 (HBR8,
/// `specs/Encrypted-Chat-History-Database.md` "Moving history between
/// devices", format version 2): a round trip between two devices of one
/// vault preserves each session's account key, label and archive state,
/// creates the `chat_accounts` rows the importing store lacks (an archive
/// account among them) and keeps the importing store's own label of an
/// account it has; it matches a stored session by provider, account key and
/// conversation id whatever its session id. An entry whose session id
/// another account's session holds is `account-conflict`. A version 1 bundle
/// is refused (`unsupported-version`) and writes nothing: the version byte is
/// checked before anything else (step 1), so the test makes one by setting
/// the byte of a version 2 bundle, which no other part of the import reads
/// first.
#[test]
fn e2e_bundle_round_trip_carries_the_account_key_and_refuses_version_1() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_bundle_round_trip_carries_the_account_key_and_refuses_version_1",
    );
    let dir = TempDir::new().expect("tempdir");
    let a = Device::new(7);
    a.create_vault(&mut log, "device-a");
    let b = Device::new(9);
    b.join_vault_of(&a);

    // Device A: a live account's session, an archive account's session, and
    // a session whose id device B holds for another account.
    let live = session(
        "chatgpt",
        "conv-live",
        "2026-10-02T10:00:00.000Z",
        "live",
        true,
    );
    let mut archived = session(
        "claude",
        "conv-old",
        "2026-10-03T10:00:00.000Z",
        "old",
        true,
    );
    archived.account_key = Some("archived:1".to_string());
    archived.account_email = Some("b.lee@example.org".to_string());
    archived.account_archived = true;
    let held = session(
        "chatgpt",
        "conv-held",
        "2026-10-04T10:00:00.000Z",
        "held",
        true,
    );
    // Device B: the live account under its own label, holding conv-live
    // under another session id; and another account holding conv-held's id.
    let mut b_live = session(
        "chatgpt",
        "conv-live",
        "2026-09-01T10:00:00.000Z",
        "b's older copy",
        true,
    );
    b_live.session_id = format!("chatgpt:{}:conv-live", account_key("chatgpt"));
    b_live.profile_name = "b-profile".to_string();
    b_live.account_email = Some("avery.label-on-b@example.test".to_string());
    let mut b_other = session(
        "chatgpt",
        "conv-held",
        "2026-09-01T10:00:00.000Z",
        "another account",
        true,
    );
    b_other.account_key = Some("id:user-Ex4mpleAcc0untId0000000z".to_string());
    a.seed(&[live.clone(), archived.clone(), held.clone()]);
    b.seed(&[b_live.clone(), b_other.clone()]);

    let bundle = dir.path().join("v2.ahh");
    let report = a.export(&mut log, &bundle);
    assert_eq!(report["sessionCount"], 3, "{report}");
    let bytes = std::fs::read(&bundle).expect("read bundle");
    assert_eq!(bytes[4], 2, "format version 2");

    // A version 1 bundle writes nothing.
    let v1 = dir.path().join("v1.ahh");
    let mut old = bytes.clone();
    old[4] = 1;
    std::fs::write(&v1, &old).expect("write v1");
    let before = b.dump();
    assert_eq!(
        b.import_failing(&mut log, "import v1", &v1),
        "unsupported-version"
    );
    assert_eq!(b.dump(), before, "a refused bundle writes nothing");

    let imported = b.import(&mut log, "import v2", &bundle);
    let decisions: BTreeMap<String, String> = imported["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .map(|s| {
            (
                s["sessionId"].as_str().unwrap_or_default().to_string(),
                format!(
                    "{}:{}",
                    s["action"].as_str().unwrap_or_default(),
                    s["reason"].as_str().unwrap_or_default()
                ),
            )
        })
        .collect();
    assert_eq!(
        decisions,
        BTreeMap::from([
            (live.session_id.clone(), "updated:".to_string()),
            (archived.session_id.clone(), "inserted:".to_string()),
            (
                held.session_id.clone(),
                "skipped:account-conflict".to_string()
            ),
        ]),
        "{imported}"
    );
    let entries = b.entries();
    // Matched by account and conversation: B's own row was updated.
    let updated = &entries[&b_live.session_id];
    assert!(
        !entries.contains_key(&live.session_id),
        "no second row for conv-live"
    );
    assert_eq!(
        updated.payload.turns[1].content,
        live.payload.turns[1].content
    );
    assert_eq!(
        updated.account_key.as_deref(),
        Some(account_key("chatgpt").as_str())
    );
    assert_eq!(
        updated.account_email.as_deref(),
        Some("avery.label-on-b@example.test"),
        "the importing store keeps its own label"
    );
    let copy = &entries[&archived.session_id];
    assert_eq!(copy.account_key.as_deref(), Some("archived:1"));
    assert_eq!(copy.account_email.as_deref(), Some("b.lee@example.org"));
    assert!(copy.account_archived);
    assert_eq!(
        entries[&held.session_id].payload.turns[1].content, b_other.payload.turns[1].content,
        "the other account's session is unchanged"
    );
    assert_eq!(
        accounts_of(&b),
        vec![
            (
                format!("chatgpt {}", account_key("chatgpt")),
                Some(account_key("chatgpt")[3..].to_string()),
                Some("avery.label-on-b@example.test".to_string()),
                false
            ),
            (
                "chatgpt id:user-Ex4mpleAcc0untId0000000z".to_string(),
                Some("user-Ex4mpleAcc0untId0000000z".to_string()),
                Some(PROFILE.to_string()),
                false
            ),
            (
                "claude archived:1".to_string(),
                None,
                Some("b.lee@example.org".to_string()),
                true
            ),
        ],
        "the missing accounts were recorded"
    );
    // The archive account is listed as archived.
    let status = b.run_json(&mut log, "status", &["chat-history", "status", "--json"]);
    let archive = status["summary"]["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["accountKey"] == "archived:1")
        .cloned()
        .unwrap_or_else(|| panic!("no archive account: {status}"));
    assert_eq!(archive["archived"], true, "{status}");
    assert_eq!(archive["storedConversations"], 1, "{status}");

    // A second import changes nothing.
    let before = b.dump();
    let again = b.import(&mut log, "import again", &bundle);
    assert_eq!(again["inserted"], 0, "{again}");
    assert_eq!(again["updated"], 0, "{again}");
    assert_eq!(b.dump(), before, "a re-import writes nothing");
}
