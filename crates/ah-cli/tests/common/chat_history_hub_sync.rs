// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cases of `ah chat-history sync` (HSS6;
//! `specs/Hub-Synced-Session-Search.md` § "`ah chat-history sync`",
//! `specs/CLI/chat-history.md` § "ah chat-history sync"), shared by the
//! SQLite-hub suite (`chat_history_hub_sync.rs`) and the single-owner
//! PostgreSQL-hub suite (`chat_history_hub_sync_pg.rs`).
//!
//! Each case runs the real `ah` binary on one or two simulated devices
//! against a real hub:
//!
//! * the hub is a real `ah-rest-server` serving HTTP in the test's process,
//!   started by the ingestion route's own harness
//!   (`crates/ah-rest-server/tests/common/chat_history_import.rs`, included
//!   by `#[path]` as `chat_import`): a single-user hub over SQLite (its
//!   real SQLCipher `history.sqlite`) or a single-owner hub over a fresh
//!   PostgreSQL database, with the history vault the bundles are sealed to;
//! * each device is an isolated `AH_HOME` whose configuration names the hub
//!   as `[servers.hub]` with the owner's API key, whose vault is the hub's
//!   (it holds the vault's `umk.json`, as an enrolled device does;
//!   HSS-AREQ10), and whose chat-history store (`daemon.sqlite` and its SDS3
//!   `history.sqlite`) is sealed under its own history key, read from a key
//!   file. Its chats are written through the store's real upsert.
//!
//! What the hub holds is read through its REST API
//! (`GET /api/v1/chat-history/sessions`), and on a SQLite hub its chats'
//! write times (`last_synced_at`) through the hub's own store, as the
//! harness reads a hub's store ([`hub_write_times`]); what the device
//! acknowledged is read from its `daemon.sqlite` (`chat_hub_acks`), and its
//! chats' write times through the store
//! (`HistoryBackend::hub_sync_candidates`).
//!
//! # Mocks and stand-ins
//!
//! None of the CLI, the store, the vault, the bundle, the route or the
//! limiter. The departures, each justified:
//!
//! * The hub's history master key is the harness's fixed test key, and the
//!   device's is a key file (`AH_CHAT_HISTORY_KEY_FILE`): a test must not
//!   touch the OS keystore (`specs/Encrypted-Chat-History-Database.md`
//!   § "Keys in tests"). Linux only, where file key storage exists.
//! * The failed batch is a real refusal: the hub's request limit
//!   (`ServerConfig::session_import_rate_limit`) lowered to three requests a
//!   window, so the fourth batch is answered `429` with the limiter's own
//!   `Retry-After`. Its window is crossed with the limiter's manual clock
//!   (`LimiterClock::manual`) instead of waiting a minute.
//! * A wall clock that stepped back is staged by moving one chat's
//!   acknowledgement (`chat_hub_acks.acked_write_at`, in the device's plain
//!   `daemon.sqlite`) past the chat's write time: the history's write time
//!   is stamped by the store's own clock, which a test cannot set back.
//! * The batches of the resume case are one chat each: the internal test
//!   hook `_AH_TEST_CHAT_SYNC_BATCH_BYTES` lowers the 32 MiB batch limit
//!   (never raises it), so five small chats make five batches without
//!   sealing 32 MiB of them. The splitter itself is unit-tested at, under
//!   and over the production limit (`chat_history_hub_sync::tests`).
//!
//! Fixtures use invented identities only.

#![allow(dead_code)] // each suite uses the cases of its backend

use std::path::PathBuf;
use std::process::{Command, Output};

use ah_local_db::chat_history::{BundleEntry, BundleExportFilter, EncryptedChatHistoryStore};
use ah_local_db::{Database, PoolConfig, SymmetricKey};
use ah_process_output::ReliableOutput;
use ah_rest_server::config::SessionImportRateLimitConfig;
use ah_rest_server::middleware::rate_limit::LimiterClock;
use reqwest::StatusCode;
use serde_json::Value;
use tempfile::TempDir;

use crate::chat_import::{
    Backend, FixedKeys, Hub, HubOptions, OWNER_KEY, PASS, PHRASES, TestVault, browser_chat, chat,
    start_hub,
};
use crate::failure_log::FailureLog;

pub const SUITE: &str = "chat_history_hub_sync";

/// The name the devices' configuration gives the hub.
const HUB_NAME: &str = "hub";

/// One simulated device (module documentation).
pub struct Device {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
    history_key: [u8; 32],
}

impl Device {
    /// A device of `vault` whose configuration names `hub_url` as the hub
    /// `hub`, with the owner's API key; `None`: no hub is configured.
    pub fn new(key_byte: u8, vault: &TestVault, hub_url: Option<&str>) -> Self {
        let tmp = tempfile::Builder::new().prefix("hss6-sync-").tempdir().expect("device dir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical root");
        let device = Self {
            home: root.join("home"),
            ah_home: root.join("ah-home"),
            tmpdir: root.join("tmp"),
            root,
            _tmp: tmp,
            history_key: [key_byte; 32],
        };
        for dir in [
            &device.home,
            &device.ah_home,
            &device.tmpdir,
            &device.root.join("run"),
        ] {
            std::fs::create_dir_all(dir).expect("device dir");
        }
        std::fs::write(device.key_file(), device.history_key).expect("history key file");
        // The hub's vault: this device holds its `umk.json`, as an enrolled
        // device does.
        let vault_dir = device.ah_home.join("credentials").join("vault");
        std::fs::create_dir_all(&vault_dir).expect("vault dir");
        std::fs::copy(
            vault.dir().join("vault").join("umk.json"),
            vault_dir.join("umk.json"),
        )
        .expect("share the vault's umk.json");
        if let Some(url) = hub_url {
            std::fs::write(
                device.ah_home.join("config.toml"),
                format!(
                    "[servers.{HUB_NAME}]\nurl = \"{url}\"\nauth_mode = \"api_key\"\n\
                     api_key = \"{OWNER_KEY}\"\n"
                ),
            )
            .expect("device config");
        }
        device
    }

    fn key_file(&self) -> PathBuf {
        self.root.join("chat-history.master.key")
    }

    fn db_path(&self) -> PathBuf {
        self.ah_home.join("daemon.sqlite")
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .current_dir(&self.tmpdir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            // No session bus: the history key comes from the key file and
            // the vault opens with the passphrase, never from a keyring.
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("TMPDIR", &self.tmpdir)
            .env("AGENT_BROWSER_PROFILES_DIR", self.root.join("profiles"))
            .env("AH_CHAT_HISTORY_KEY_FILE", self.key_file())
            .env("AH_VAULT_PASSPHRASE", PASS)
            // The host's managed configuration (`/etc/agent-harbor/…`) must
            // not name servers for this device.
            .env(
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                ah_test_private_daemon::absent_managed_config(&self.ah_home),
            )
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        for (key, value) in env {
            command.env(key, value);
        }
        command
    }

    /// Run `ah chat-history sync <args>` with `env`.
    pub async fn sync_output(
        &self,
        log: &mut FailureLog,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Output {
        let mut full = vec!["chat-history", "sync"];
        full.extend_from_slice(args);
        let mut command = self.command(&full, env);
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        log.output(&format!("ah {}", full.join(" ")), &output);
        output
    }

    /// `ah chat-history sync --server hub --json <args>`: its report.
    pub async fn sync(&self, log: &mut FailureLog, args: &[&str], env: &[(&str, &str)]) -> Value {
        let mut full = vec!["--server", HUB_NAME, "--json"];
        full.extend_from_slice(args);
        let output = self.sync_output(log, &full, env).await;
        assert!(
            output.status.success(),
            "ah chat-history sync {full:?} failed; log {}",
            log.path().display()
        );
        serde_json::from_slice(&output.stdout).expect("the report is JSON")
    }

    /// A sync with `args` that must fail: its `error.code`.
    pub async fn sync_failing(
        &self,
        log: &mut FailureLog,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> String {
        let error = self.sync_error(log, args, env).await;
        error["code"].as_str().expect("an error code").to_string()
    }

    /// Run `ah chat-history sync <args> --json`, which must fail, and return
    /// its `{"error": …}` object.
    pub async fn sync_error(
        &self,
        log: &mut FailureLog,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Value {
        let output = self.sync_output(log, args, env).await;
        assert!(
            !output.status.success(),
            "ah chat-history sync {args:?} must fail; log {}",
            log.path().display()
        );
        let mut value: Value = serde_json::from_slice(&output.stdout).expect("the error is JSON");
        value["error"].take()
    }

    /// Open this device's store as the CLI does (SDS3: `history.sqlite`
    /// beside `daemon.sqlite`). The caller closes the database when done.
    async fn open_store(&self) -> (Database, ah_local_db::history::HistoryBackend) {
        let db = Database::open_sqlite_path(&self.db_path(), &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(self.history_key),
        )
        .await
        .expect("open the chat history store");
        let backend = ah_local_db::history::open_history_backend(store)
            .await
            .expect("open the history");
        (db, backend)
    }

    /// Write `entries` into this device's store through its upsert.
    pub async fn seed(&self, entries: &[BundleEntry]) {
        let (db, backend) = self.open_store().await;
        for entry in entries {
            backend
                .sessions()
                .upsert_session(&entry.clone().into_upsert_request())
                .await
                .expect("seed a chat");
        }
        drop(backend);
        db.pool().close().await;
    }

    /// Each chat the sync selects, with its local write time
    /// (`last_synced_at`), in session id order.
    pub async fn write_times(&self) -> Vec<(String, String)> {
        let (db, backend) = self.open_store().await;
        let times = backend
            .hub_sync_candidates(&BundleExportFilter::default())
            .await
            .expect("the sync's selection")
            .into_iter()
            .map(|c| (c.session_id, c.last_synced_at.unwrap_or_default()))
            .collect();
        drop(backend);
        db.pool().close().await;
        times
    }

    /// The acknowledgements in `daemon.sqlite`: `(hub_url, session_id,
    /// acked_write_at, acked_decision)`, in order.
    pub fn acks(&self) -> Vec<(String, String, String, String)> {
        let db = rusqlite::Connection::open_with_flags(
            self.db_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open daemon.sqlite read-only");
        let mut statement = db
            .prepare(
                "SELECT hub_url, session_id, acked_write_at, acked_decision FROM chat_hub_acks \
                 ORDER BY hub_url, session_id",
            )
            .expect("chat_hub_acks exists");
        statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("read the acknowledgements")
            .map(|row| row.expect("row"))
            .collect()
    }

    /// Move the acknowledgement of `session_id` to `acked_write_at`, as a
    /// wall clock that stepped back leaves it: later than the chat's write
    /// time (module documentation).
    pub fn set_acked_write_at(&self, session_id: &str, acked_write_at: &str) {
        let db = rusqlite::Connection::open(self.db_path()).expect("open daemon.sqlite");
        let changed = db
            .execute(
                "UPDATE chat_hub_acks SET acked_write_at = ?1 WHERE session_id = ?2",
                rusqlite::params![acked_write_at, session_id],
            )
            .expect("move the acknowledgement");
        assert_eq!(changed, 1, "{session_id} has one acknowledgement");
    }
}

/// Each chat of a SQLite hub's history with its write time
/// (`last_synced_at`), in session id order, read through the hub's own
/// store under the harness's fixed history key, as the device's are
/// ([`Device::write_times`]). `None` for a PostgreSQL hub, whose
/// `conversations` rows keep no `last_synced_at`.
pub async fn hub_write_times(hub: &Hub) -> Option<Vec<(String, String)>> {
    if !matches!(hub.backend, Backend::Sqlite) {
        return None;
    }
    let store = EncryptedChatHistoryStore::open_with_key_source(
        hub.db.pool().clone(),
        std::sync::Arc::new(FixedKeys),
    )
    .await
    .expect("the hub's store");
    let backend = ah_local_db::history::open_history_backend(store)
        .await
        .expect("the hub's history");
    let times = backend
        .hub_sync_candidates(&BundleExportFilter::default())
        .await
        .expect("the hub's chats")
        .into_iter()
        .map(|c| (c.session_id, c.last_synced_at.unwrap_or_default()))
        .collect();
    Some(times)
}

/// Every chat item the hub's owner history lists, whole, in session id
/// order: comparing two listings compares every field the hub reports.
pub async fn hub_items(hub: &Hub) -> Vec<Value> {
    let response = hub
        .client
        .get(hub.url("/api/v1/chat-history/sessions?kind=chat&origin=all&limit=500"))
        .header("Authorization", format!("ApiKey {OWNER_KEY}"))
        .send()
        .await
        .expect("list the hub's chats");
    assert_eq!(response.status(), StatusCode::OK, "list the hub's chats");
    let body: Value = response.json().await.expect("listing");
    let mut items = body["items"].as_array().expect("items").clone();
    items.sort_by(|a, b| a["sessionId"].as_str().cmp(&b["sessionId"].as_str()));
    items
}

fn ids_of(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .map(|item| item["sessionId"].as_str().expect("sessionId").to_string())
        .collect()
}

/// The session ids of a report's `sessions`, sorted, each with its action
/// and reason.
fn decisions(report: &Value) -> Vec<(String, String, Option<String>)> {
    let mut out: Vec<_> = report["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .map(|s| {
            (
                s["sessionId"].as_str().expect("sessionId").to_string(),
                s["action"].as_str().expect("action").to_string(),
                s["reason"].as_str().map(str::to_string),
            )
        })
        .collect();
    out.sort();
    out
}

fn sorted_ids(entries: &[BundleEntry]) -> Vec<String> {
    let mut ids: Vec<String> = entries.iter().map(|e| e.session_id.clone()).collect();
    ids.sort();
    ids
}

/// The device's chats: a captured human chat, a page-scraped one, and a
/// browser-automation chat that still names its local recording, which the
/// sync leaves out of the bundle (a bundle entry of origin `agent_ask`
/// never carries `ahrPath`; the route would refuse one, `bad-entry`).
fn device_chats() -> Vec<BundleEntry> {
    let mut browser = browser_chat("sync-browser", PHRASES[2]);
    if let ah_local_db::chat_history::ChatOrigin::AgentAsk { ahr_path, .. } = &mut browser.origin {
        *ahr_path = Some("/var/lib/ah-fixture/sessions/fixture/recording.ahr".to_string());
    }
    vec![
        chat("sync-captured", PHRASES[0], true),
        chat("sync-scraped", PHRASES[1], false),
        browser,
    ]
}

/// `chat_sync_idempotence` (the milestone's verification entry, all of it):
/// two syncs of the same store leave one hub entry per chat and the second
/// sends nothing; `--all` sends everything, the hub answers `unchanged` for
/// each and changes no row; a chat sent from two devices of the vault is one
/// entry; on a SQLite hub, `--all` leaves every chat's `last_synced_at` as
/// it was. Also: the acknowledgements are as of each chat's write time; a
/// chat rewritten with its `updated_at` kept is sent again (the local write
/// time drives the resend); a chat whose write time is earlier than its
/// acknowledgement (a clock step back) is sent again; and a chat written
/// after its acknowledgement is sent again, alone.
pub async fn chat_sync_idempotence(backend: Backend) {
    let mut log = FailureLog::new(SUITE, "chat_sync_idempotence");
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let hub_url = hub.base_url.clone();
    let device_a = Device::new(0x41, &vault, Some(&hub_url));
    let device_b = Device::new(0x42, &vault, Some(&hub_url));
    let chats = device_chats();
    let ids = sorted_ids(&chats);
    device_a.seed(&chats).await;

    // The first sync sends every chat in one batch; the hub inserts each.
    let first = device_a.sync(&mut log, &[], &[]).await;
    assert_eq!(first["hub"], HUB_NAME, "{first}");
    assert_eq!(first["dryRun"], false, "{first}");
    assert_eq!(
        (
            &first["sent"],
            &first["batches"],
            &first["alreadyAcknowledged"]
        ),
        (&Value::from(3), &Value::from(1), &Value::from(0)),
        "{first}"
    );
    assert_eq!(first["inserted"], 3, "{first}");
    assert_eq!(
        decisions(&first),
        ids.iter()
            .map(|id| (id.clone(), "inserted".to_string(), None))
            .collect::<Vec<_>>()
    );
    assert_eq!(first["skippedLocally"]["total"], 0, "{first}");
    let stored = hub_items(&hub).await;
    assert_eq!(ids_of(&stored), ids, "one hub entry per chat");
    let hub_written = hub_write_times(&hub).await;
    if let Some(times) = &hub_written {
        assert_eq!(
            times.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            ids,
            "the hub's write times"
        );
        assert!(times.iter().all(|(_, at)| !at.is_empty()), "{times:?}");
    }

    // Each chat is acknowledged as of its write time, under the hub's
    // normalized URL.
    let written = device_a.write_times().await;
    assert_eq!(
        device_a.acks(),
        written
            .iter()
            .map(|(id, at)| (
                hub_url.clone(),
                id.clone(),
                at.clone(),
                "inserted".to_string()
            ))
            .collect::<Vec<_>>(),
        "the acknowledgements"
    );
    assert!(written.iter().all(|(_, at)| !at.is_empty()), "{written:?}");

    // The second sync sends nothing; the hub is unchanged. In text, too.
    let second = device_a.sync(&mut log, &[], &[]).await;
    assert_eq!(
        (
            &second["sent"],
            &second["batches"],
            &second["alreadyAcknowledged"]
        ),
        (&Value::from(0), &Value::from(0), &Value::from(3)),
        "{second}"
    );
    assert_eq!(second["sessions"], Value::Array(Vec::new()), "{second}");
    let text = device_a.sync_output(&mut log, &["--server", HUB_NAME], &[]).await;
    assert!(
        text.status.success(),
        "text sync; log {}",
        log.path().display()
    );
    assert_eq!(
        String::from_utf8_lossy(&text.stdout).trim(),
        "Synced to hub hub: sent=0 in 0 batches, inserted=0 updated=0 skipped=0 (unchanged=0 \
         older=0 kept-captured=0 account-conflict=0), skipped locally=0; 3 already \
         acknowledged."
    );
    assert_eq!(
        hub_items(&hub).await,
        stored,
        "a sync that sends nothing changes nothing"
    );

    // `--all` sends everything; the hub answers `unchanged` for each and
    // changes no row.
    let all = device_a.sync(&mut log, &["--all"], &[]).await;
    assert_eq!(
        (&all["sent"], &all["inserted"], &all["updated"]),
        (&Value::from(3), &Value::from(0), &Value::from(0)),
        "{all}"
    );
    assert_eq!(all["skipped"]["unchanged"], 3, "{all}");
    assert_eq!(
        decisions(&all),
        ids.iter()
            .map(|id| (
                id.clone(),
                "skipped".to_string(),
                Some("unchanged".to_string())
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(hub_items(&hub).await, stored, "--all changes no row");
    // Nor any row's write time, which the listing does not show (a
    // PostgreSQL hub keeps none: `hub_write_times`).
    assert_eq!(
        hub_write_times(&hub).await,
        hub_written,
        "--all leaves every chat's last_synced_at on the hub as it was"
    );

    // The same chats on a second device of the vault: sent (that device has
    // no acknowledgement), answered `unchanged`, and still one entry each.
    device_b.seed(&chats).await;
    let other = device_b.sync(&mut log, &[], &[]).await;
    assert_eq!(other["sent"], 3, "{other}");
    assert_eq!(other["skipped"]["unchanged"], 3, "{other}");
    assert_eq!(
        hub_items(&hub).await,
        stored,
        "a chat sent from two devices is one entry"
    );
    assert_eq!(
        device_b.acks().len(),
        3,
        "the second device acknowledged its chats"
    );

    // A chat rewritten with its `updated_at` kept (its content changed, the
    // provider's stamp did not) is sent again, alone: the local write time
    // (`last_synced_at`), not `updated_at`, drives the resend.
    let scraped = &chats[1];
    let mut rewritten = chat("sync-scraped", PHRASES[1], false);
    assert_eq!(rewritten.session_id, scraped.session_id);
    rewritten.payload.turns[0].content = "question about sync-scraped, asked again".to_string();
    assert_eq!(
        rewritten.updated_at, scraped.updated_at,
        "updated_at is kept"
    );
    let stamp = |times: &[(String, String)]| {
        times
            .iter()
            .find(|(id, _)| *id == rewritten.session_id)
            .map(|(_, at)| at.clone())
            .expect("the chat is listed")
    };
    let before = stamp(&device_a.write_times().await);
    device_a.seed(std::slice::from_ref(&rewritten)).await;
    assert_ne!(
        stamp(&device_a.write_times().await),
        before,
        "the rewrite is a new local write"
    );
    let resent = device_a.sync(&mut log, &[], &[]).await;
    assert_eq!(
        (&resent["sent"], &resent["alreadyAcknowledged"]),
        (&Value::from(1), &Value::from(2)),
        "{resent}"
    );
    assert_eq!(
        decisions(&resent).into_iter().map(|(id, _, _)| id).collect::<Vec<_>>(),
        vec![rewritten.session_id.clone()],
        "{resent}"
    );

    // A wall clock that stepped back: the chat's write time is earlier than
    // its acknowledgement. It is sent again (the hub has it: `unchanged`),
    // and acknowledged as of its write time.
    let captured = &chats[0];
    device_a.set_acked_write_at(&captured.session_id, "2099-01-01T00:00:00.000Z");
    let stepped = device_a.sync(&mut log, &[], &[]).await;
    assert_eq!(
        (&stepped["sent"], &stepped["alreadyAcknowledged"]),
        (&Value::from(1), &Value::from(2)),
        "{stepped}"
    );
    assert_eq!(
        decisions(&stepped),
        vec![(
            captured.session_id.clone(),
            "skipped".to_string(),
            Some("unchanged".to_string())
        )]
    );
    let written_at = device_a
        .write_times()
        .await
        .into_iter()
        .find(|(id, _)| *id == captured.session_id)
        .map(|(_, at)| at)
        .expect("the chat is listed");
    assert!(
        device_a
            .acks()
            .iter()
            .any(|(_, id, at, _)| *id == captured.session_id && *at == written_at),
        "acknowledged as of its write time"
    );

    // A chat written after its acknowledgement is sent again, alone, and
    // updates its one entry.
    let mut changed = chat("sync-scraped", PHRASES[1], false);
    changed.updated_at = "2026-11-03T08:00:00.000Z".to_string();
    changed.payload.turns[1].content = format!("the answer mentions {} twice", PHRASES[1]);
    device_a.seed(std::slice::from_ref(&changed)).await;
    let after_write = device_a.sync(&mut log, &[], &[]).await;
    assert_eq!(
        (
            &after_write["sent"],
            &after_write["updated"],
            &after_write["alreadyAcknowledged"]
        ),
        (&Value::from(1), &Value::from(1), &Value::from(2)),
        "{after_write}"
    );
    assert_eq!(
        decisions(&after_write),
        vec![(changed.session_id.clone(), "updated".to_string(), None)]
    );
    assert_eq!(
        ids_of(&hub_items(&hub).await),
        ids,
        "still one entry per chat"
    );
}

/// `--dry-run`: the hub verifies the batch and reports its decisions; the
/// hub writes nothing, the device records no acknowledgement, and the text
/// report starts "Would sync". A real sync afterwards still sends every chat.
pub async fn dry_run_writes_no_acknowledgement(backend: Backend) {
    let mut log = FailureLog::new(SUITE, "chat_sync_dry_run");
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let device = Device::new(0x51, &vault, Some(&hub.base_url));
    let chats = device_chats();
    device.seed(&chats).await;

    let dry = device.sync(&mut log, &["--dry-run"], &[]).await;
    assert_eq!(dry["dryRun"], true, "{dry}");
    assert_eq!(
        (&dry["sent"], &dry["inserted"]),
        (&Value::from(3), &Value::from(3)),
        "{dry}"
    );
    assert!(device.acks().is_empty(), "a dry run acknowledges nothing");
    hub.assert_nothing_written("a dry run").await;

    let text = device.sync_output(&mut log, &["--server", HUB_NAME, "--dry-run"], &[]).await;
    assert!(
        text.status.success(),
        "text dry run; log {}",
        log.path().display()
    );
    assert!(
        String::from_utf8_lossy(&text.stdout)
            .starts_with("Would sync to hub hub: sent=3 in 1 batch,"),
        "log {}",
        log.path().display()
    );
    assert!(device.acks().is_empty(), "a dry run acknowledges nothing");

    let real = device.sync(&mut log, &[], &[]).await;
    assert_eq!(
        (&real["sent"], &real["inserted"]),
        (&Value::from(3), &Value::from(3)),
        "{real}"
    );
    assert_eq!(device.acks().len(), 3);
}

/// `chat_sync_batches_resume_after_a_failed_batch`: a batch that fails
/// leaves the earlier ones acknowledged, and the next run sends only the
/// rest. Five chats of one batch each; the hub admits three requests a
/// window, so the fourth batch is refused (`429`, `rate-limited`) and the
/// run stops there, reporting the hub's `Retry-After`. After the window,
/// the next run sends the last two.
pub async fn batches_resume_after_a_failed_batch(backend: Backend) {
    let mut log = FailureLog::new(SUITE, "chat_sync_batches_resume");
    let vault = TestVault::create();
    let clock = LimiterClock::manual();
    let mut options = HubOptions::single_user(Some(vault.hub_vault(PASS)));
    options.limits = SessionImportRateLimitConfig {
        register_per_window: 3,
        register_backstop_per_window: 3,
        clock: clock.clone(),
        ..SessionImportRateLimitConfig::default()
    };
    let window = options.limits.window;
    let hub = start_hub(backend, options).await;
    let device = Device::new(0x61, &vault, Some(&hub.base_url));
    let chats: Vec<BundleEntry> = (1..=5)
        .map(|n| {
            chat(
                &format!("resume-{n}"),
                PHRASES[n % PHRASES.len()],
                n % 2 == 0,
            )
        })
        .collect();
    let ids = sorted_ids(&chats);
    device.seed(&chats).await;
    // Every chat is larger than one byte: each goes in a batch alone.
    let one_per_batch = [("_AH_TEST_CHAT_SYNC_BATCH_BYTES", "1")];

    let error = device
        .sync_error(&mut log, &["--server", HUB_NAME, "--json"], &one_per_batch)
        .await;
    assert_eq!(
        error["code"], "rate-limited",
        "the fourth batch is refused: {error}"
    );
    // The hub's limiter answers `Retry-After` in whole seconds within its
    // window, and the error reports it as given, in the field and the text.
    let retry_after = error["retryAfter"].as_str().unwrap_or_else(|| panic!("retryAfter: {error}"));
    let secs: u64 = retry_after.parse().unwrap_or_else(|_| panic!("delay-seconds: {error}"));
    assert!((1..=window.as_secs()).contains(&secs), "{error}");
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains(&format!("Retry-After: {retry_after};")),
        "{message}"
    );
    // The three batches before it are acknowledged, and only they: the
    // chats are sent in session id order.
    let acked: Vec<String> = device.acks().into_iter().map(|(_, id, _, _)| id).collect();
    assert_eq!(acked, ids[..3].to_vec(), "the batches before the failure");
    assert_eq!(ids_of(&hub_items(&hub).await), ids[..3].to_vec());

    // The next run, past the window, sends only the rest.
    clock.advance(window + std::time::Duration::from_secs(1));
    let resumed = device.sync(&mut log, &[], &one_per_batch).await;
    assert_eq!(
        (
            &resumed["sent"],
            &resumed["batches"],
            &resumed["alreadyAcknowledged"]
        ),
        (&Value::from(2), &Value::from(2), &Value::from(3)),
        "{resumed}"
    );
    assert_eq!(
        decisions(&resumed),
        ids[3..]
            .iter()
            .map(|id| (id.clone(), "inserted".to_string(), None))
            .collect::<Vec<_>>()
    );
    let acked: Vec<String> = device.acks().into_iter().map(|(_, id, _, _)| id).collect();
    assert_eq!(acked, ids);
    assert_eq!(ids_of(&hub_items(&hub).await), ids, "every chat once");
}

/// With no hub named, none in `[import] server` and no enrollment daemon,
/// the sync fails `no-hub` and sends nothing.
pub async fn no_hub(vault: &TestVault) {
    let mut log = FailureLog::new(SUITE, "chat_sync_no_hub");
    let device = Device::new(0x71, vault, None);
    device.seed(&device_chats()).await;
    let code = device.sync_failing(&mut log, &["--json"], &[]).await;
    assert_eq!(code, "no-hub");
}
