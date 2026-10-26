// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR6 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! `ah chat-history backfill` over the per-conversation sync state
//! (`specs/Chat-History-Sync-State.md`, the tests of §9).
//!
//! Every test drives the real `ah` binary against the real chat history
//! store (`daemon.sqlite`, sealed under a pre-provisioned key) and real
//! browser profile directories. The one stand-in is the automation host
//! ([`sync_host::SyncHost`]): a scripted `/bin/sh` host that speaks the
//! host's real `listConversationEnvelopes` / `fetchConversations` JSON-RPC in
//! one session per sweep, pages a scripted, mutable listing, and logs every
//! request; `common/sync_host.rs` says why it is needed and how it is
//! scripted. The tests assert on the requests the CLI sent, on the report it
//! printed and on the store's plaintext columns, read directly with SQLite
//! (sealed blobs are never decrypted here, except through `ah chat-history
//! search`/`show`).
//!
//! Some tests also move time: the backoff test sets `next_attempt_at` in the
//! past instead of waiting hours, and the throttle tests wait out windows of
//! one to three seconds.
//!
//! Stores "written by the current release" (the seeding and merge tests) are
//! written through the `ah-local-db` library with the device's key, with the
//! HBR6 tables then dropped: the previous release's write path does not
//! exist in this tree, and its on-disk state is exactly that (see
//! `crates/ah-local-db/tests/chat_history_sync_state.rs`). The import test
//! uses a real second device of the same vault (`ah credentials init`, then
//! its `umk.json`), as the HBR4 bundle tests do.
//!
//! The fixtures' update times are spread over more than the watermark margin
//! (ten minutes, §5.2), so an unchanged first page reaches below it. Fixtures
//! use invented identities and ids only (`avery.example@example.test`,
//! `conv-0001`, …).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Command, Output};

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSourceCapture, ChatSurface,
    ChatTurn, EncryptedChatHistoryStore, SymmetricKey, UpsertChatSessionRequest,
};
use ah_local_db::{Database, PoolConfig};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/sync_host.rs"]
mod sync_host;
use sync_host::{
    Conv, SyncHost, chatgpt_pages, convs, empty_answer, failure_answer, grok_pages,
    install_listing, sorted, thread_answer, whole_page,
};

const SUITE: &str = "chat-history-sync-state";
const PASSPHRASE: &str = "sync-state-test-passphrase";
const AVERY: &str = "avery.example@example.test";
const BLAKE: &str = "blake.example@example.test";
const HISTORY_KEY: [u8; 32] = [7u8; 32];

struct Device {
    root: TempDir,
    key: [u8; 32],
}

impl Device {
    fn new() -> Self {
        Self::with_key(HISTORY_KEY)
    }

    fn with_key(key: [u8; 32]) -> Self {
        let device = Self {
            root: TempDir::new().expect("device tempdir"),
            key,
        };
        std::fs::create_dir_all(device.home()).expect("mkdir home");
        std::fs::create_dir_all(device.profiles_dir()).expect("mkdir profiles");
        std::fs::create_dir_all(device.root.path().join("run")).expect("mkdir runtime dir");
        std::fs::write(device.key_file(), device.key).expect("write chat history key");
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
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", self.root.path().join("run"))
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles_dir())
            .env("AH_CHAT_HISTORY_KEY_FILE", self.key_file())
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("NO_COLOR", "1")
            .env_remove("AGENT_BROWSER_PROFILE")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_ELECTRON_PATH")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL");
        command
    }

    fn run(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let output = self.command(args).output().expect("spawn ah");
        log.output(label, &output);
        output
    }

    fn run_json(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Value {
        let output = self.run(log, label, args);
        assert!(output.status.success(), "{label} failed (see the test log)");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"))
    }

    /// A managed profile directory, with the account email it records for
    /// every provider when `email` is given.
    fn write_profile(&self, name: &str, email: Option<&str>) {
        let dir = self.profiles_dir().join(name);
        std::fs::create_dir_all(dir.join("browsers/chromium/Default")).expect("mkdir profile");
        let now = Utc::now();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: name.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["hbr6-test".to_string()],
            ..Default::default()
        }
        .write_to(dir.join("metadata.json"))
        .expect("write metadata");
        if let Some(email) = email {
            let path = dir.join("metadata.json");
            let mut value: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read metadata"))
                    .expect("metadata is JSON");
            // `providerEmails` is what a sweep records and the only field
            // the backfill reads (`specs/Chat-History-Sync-State.md`
            // §4.1.1); the top-level `email` stays, as older binaries wrote it.
            value["email"] = json!(email);
            value["providerEmails"] = json!({
                "chatgpt": email, "claude": email, "gemini": email, "grok": email,
            });
            std::fs::write(&path, value.to_string()).expect("write metadata");
        }
    }

    /// `ah chat-history backfill` of one `(service, profile)` with the stand-in host.
    fn backfill(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &SyncHost,
        service: &str,
        profile: &str,
        extra: &[&str],
    ) -> Output {
        host.new_run();
        self.backfill_hooked(log, label, host, service, profile, extra)
    }

    /// [`Self::backfill`] without starting a new run of the host, so a
    /// throttle or kill hook set just before applies to it.
    fn backfill_hooked(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &SyncHost,
        service: &str,
        profile: &str,
        extra: &[&str],
    ) -> Output {
        let mut args = vec![
            "chat-history",
            "backfill",
            "--timeout",
            "30",
            "--request-spacing-ms",
            "0",
            "--service",
            service,
            "--browser-profile",
            profile,
            "--json",
        ];
        args.extend_from_slice(extra);
        let mut command = self.command(&args);
        command
            .env("AH_ELECTRON_PATH", &host.path)
            // The stand-in host never draws, so no compositor is needed.
            .env("WAYLAND_DISPLAY", "ah-test-wayland");
        let output = command.output().expect("spawn ah backfill");
        log.output(label, &output);
        output
    }

    /// [`Self::backfill`] that must succeed; returns its single sweep entry.
    fn sweep(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &SyncHost,
        service: &str,
        profile: &str,
        extra: &[&str],
    ) -> Value {
        let output = self.backfill(log, label, host, service, profile, extra);
        assert!(output.status.success(), "{label} failed (see the test log)");
        let report: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: stdout is not JSON ({e})"));
        report["sweeps"][0].clone()
    }

    /// Rows of the store, every column as text (`None` for NULL).
    fn rows(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let db = rusqlite::Connection::open_with_flags(
            self.db_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open the store");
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
                            rusqlite::types::ValueRef::Text(t)
                            | rusqlite::types::ValueRef::Blob(t) => {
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

    fn scalar(&self, sql: &str) -> Option<String> {
        self.rows(sql).into_iter().next().and_then(|r| r.into_iter().next().flatten())
    }

    fn exec(&self, sql: &str) {
        rusqlite::Connection::open(self.db_path())
            .expect("open the store for writing")
            .execute_batch(sql)
            .expect("alter the store");
    }

    /// One sync row's columns by name.
    fn sync_row(&self, id: &str) -> BTreeMap<String, Option<String>> {
        let columns = [
            "account_key",
            "body_state",
            "attempts",
            "last_error_status",
            "last_error_kind",
            "next_attempt_at",
            "gone_at",
            "session_id",
            "fetched_remote_updated_at",
            "remote_updated_at",
        ];
        let row = self
            .rows(&format!(
                "SELECT {} FROM chat_sync_conversations WHERE provider_conversation_id = '{id}'",
                columns.join(", ")
            ))
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no sync row for {id}"));
        columns.iter().map(|c| c.to_string()).zip(row).collect()
    }

    fn state_of(&self, id: &str) -> String {
        self.sync_row(id)["body_state"].clone().unwrap_or_default()
    }

    fn account_state(&self, provider: &str, context: &str) -> BTreeMap<String, Option<String>> {
        let columns = [
            "account_key",
            "watermark",
            "archived_watermark",
            "last_listing_completed_at",
            "listing_trusted",
        ];
        let row = self
            .rows(&format!(
                "SELECT {} FROM chat_sync_accounts WHERE provider = '{provider}' AND account_context = '{context}'",
                columns.join(", ")
            ))
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no account state for {provider}/{context}"));
        columns.iter().map(|c| c.to_string()).zip(row).collect()
    }

    async fn open_store(&self) -> (Database, EncryptedChatHistoryStore) {
        let db = Database::open_sqlite_path(&self.db_path(), &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(self.key),
        )
        .await
        .expect("open the chat history store");
        (db, store)
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(future)
}

fn ids(convs: &[Conv]) -> BTreeSet<String> {
    convs.iter().map(|c| c.id.clone()).collect()
}

fn set(ids: &[String]) -> BTreeSet<String> {
    ids.iter().cloned().collect()
}

/// A fixed point well in the past, so every listing starts after its newest item.
fn base() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .expect("base time")
        .with_timezone(&Utc)
}

/// Install a ChatGPT account with one context (`default`) and an empty
/// archived listing.
fn install_chatgpt(host: &SyncHost, profile: &str, email: &str, items: &[Conv], page_size: usize) {
    host.clear_listing(profile);
    let listing = sorted(items);
    install_listing(
        host,
        profile,
        "default",
        false,
        &chatgpt_pages(&listing, page_size),
        Some((email, &["default"])),
    );
    install_listing(
        host,
        profile,
        "default",
        true,
        &chatgpt_pages(&[], page_size),
        None,
    );
}

fn captured_template(provider: &str) -> Value {
    thread_answer(provider, "__ID__", "stored answer about __ID__", true)
}

/// Wait until `retry_not_before` (RFC 3339) has passed.
fn wait_until(retry_not_before: &str) {
    let end = DateTime::parse_from_rfc3339(retry_not_before)
        .expect("retryNotBefore is RFC 3339")
        .with_timezone(&Utc);
    while Utc::now() <= end {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Spec §9 test 1: a first run lists and reads everything; a second run with
/// no changes sends exactly one listing page per listing (ChatGPT: the
/// default and the archived listing of each context) and no reads.
#[test]
fn e2e_sync_state_second_run_lists_one_page_and_reads_nothing() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_second_run_lists_one_page_and_reads_nothing",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let mut personal = convs("conv-p", 45, base(), 1);
    personal.iter_mut().for_each(|c| c.context = "acct-personal".into());
    let mut archived = convs("conv-pa", 3, base() - Duration::hours(5), 1);
    archived.iter_mut().for_each(|c| {
        c.context = "acct-personal".into();
        c.archived = true;
    });
    let mut team = convs("conv-t", 12, base() - Duration::hours(1), 1);
    team.iter_mut().for_each(|c| c.context = "acct-team".into());
    let contexts = ["acct-personal", "acct-team"];
    install_listing(
        &host,
        "work",
        "acct-personal",
        false,
        &chatgpt_pages(&personal, 20),
        Some((AVERY, &contexts)),
    );
    install_listing(
        &host,
        "work",
        "acct-personal",
        true,
        &chatgpt_pages(&archived, 20),
        None,
    );
    install_listing(
        &host,
        "work",
        "acct-team",
        false,
        &chatgpt_pages(&team, 20),
        None,
    );
    install_listing(
        &host,
        "work",
        "acct-team",
        true,
        &chatgpt_pages(&[], 20),
        None,
    );
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    let all: BTreeSet<String> =
        ids(&personal).into_iter().chain(ids(&archived)).chain(ids(&team)).collect();

    // --- Run 1: everything is listed (to the end) and read once.
    let first = device.sweep(&mut log, "run 1", &host, "chatgpt", "work", &[]);
    assert_eq!(first["outcome"], "ok", "{first}");
    assert_eq!(first["listedCount"], 60, "{first}");
    assert_eq!(first["newCount"], 60, "{first}");
    assert_eq!(first["listingComplete"], true, "{first}");
    assert_eq!(first["earlyStop"], false, "{first}");
    assert_eq!(first["syncedCount"], 60, "{first}");
    let read = host.fetched_ids();
    assert_eq!(read.len(), 60, "each conversation is read once");
    assert_eq!(set(&read), all);
    // 3 pages of 45 (20 + 20 overlapping by one + 7), and one page for each other listing.
    assert_eq!(host.list_requests().len(), 6);
    // Each read is sent under the context that listed the conversation.
    let team_read = host
        .requests()
        .into_iter()
        .find(|(m, p)| m == "fetchConversations" && p["items"][0]["id"] == "conv-t-0001")
        .expect("conv-t-0001 was read");
    assert_eq!(team_read.1["items"][0]["accountContext"], "acct-team");

    // --- Run 2: nothing changed.
    let second = device.sweep(&mut log, "run 2", &host, "chatgpt", "work", &[]);
    assert_eq!(second["outcome"], "ok", "{second}");
    assert_eq!(second["syncedCount"], 0, "{second}");
    assert_eq!(second["earlyStop"], true, "{second}");
    assert_eq!(host.fetched_ids(), Vec::<String>::new(), "no reads");
    let pages = host.list_requests();
    assert_eq!(pages.len(), 4, "one page per listing: {pages:?}");
    assert!(
        pages.iter().all(|p| p.get("pageCursor").is_none()),
        "every listing stops at its first page: {pages:?}"
    );
    // Only fetched rows, unchanged: 20 of the personal page, 3 archived, 12 team.
    assert_eq!(second["skippedExistingCount"], 35, "{second}");
    assert_eq!(second["deferredCount"], 0, "{second}");
}

/// Spec §9 test 2: a run throttled after 300 of 1000 reads, resumed after its
/// window, reads the other 700 and sends no listing page beyond the
/// early-stop page.
#[test]
fn e2e_sync_state_resume_after_read_throttle_repeats_no_listing_page() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_resume_after_read_throttle_repeats_no_listing_page",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let index = convs("conv", 1000, base(), 1);
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.answer_fetch_default("work", &captured_template("chatgpt"));

    // `backfill` starts a new run itself, which clears the hook; set it after.
    host.new_run();
    host.throttle_after(300, 1);
    let output = device.backfill_hooked(
        &mut log,
        "run 1 (throttled after 300)",
        &host,
        "chatgpt",
        "work",
        &["--limit", "1000"],
    );
    assert!(output.status.success(), "run 1 failed (see the test log)");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let first = &report["sweeps"][0];
    assert_eq!(first["outcome"], "throttled", "{first}");
    assert_eq!(first["syncedCount"], 300, "{first}");
    assert_eq!(first["deferredCount"], 700, "{first}");
    let read_first: Vec<String> = host.fetched_ids().into_iter().take(300).collect();
    let retry = first["retryNotBefore"].as_str().expect("retryNotBefore").to_string();
    wait_until(&retry);

    let second = device.sweep(
        &mut log,
        "run 2 (resumed)",
        &host,
        "chatgpt",
        "work",
        &["--limit", "1000"],
    );
    assert_eq!(second["outcome"], "ok", "{second}");
    assert_eq!(second["syncedCount"], 700, "{second}");
    assert_eq!(second["deferredCount"], 0, "{second}");
    let pages = host.list_requests();
    assert_eq!(
        pages.len(),
        2,
        "the early-stop page and the archived listing: {pages:?}"
    );
    let read_second = host.fetched_ids();
    assert_eq!(read_second.len(), 700);
    let expected: BTreeSet<String> = ids(&index).difference(&set(&read_first)).cloned().collect();
    assert_eq!(
        set(&read_second),
        expected,
        "exactly the 700 not read before"
    );
}

/// Spec §9 test 3: a run throttled during the listing after page 1; the
/// resumed run finds page 1 unchanged, does not stop there (its oldest item
/// is newer than the watermark), and reads the changed conversations of
/// page 2.
#[test]
fn e2e_sync_state_resume_after_listing_throttle_lists_past_stored_page() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_resume_after_listing_throttle_lists_past_stored_page",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let mut index = convs("conv", 60, base(), 1);
    install_chatgpt(&host, "work", AVERY, &index, 20);
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    let complete = device.sweep(
        &mut log,
        "run 1 (complete listing)",
        &host,
        "chatgpt",
        "work",
        &[],
    );
    assert_eq!(complete["listingComplete"], true, "{complete}");
    let watermark = device.account_state("chatgpt", "default")["watermark"].clone();

    // 30 conversations change: more than a page.
    let changed: Vec<String> = index[30..].iter().map(|c| c.id.clone()).collect();
    for (i, conv) in index[30..].iter_mut().enumerate() {
        conv.updated = base() + Duration::hours(1) + Duration::minutes(i as i64);
    }
    install_chatgpt(&host, "work", AVERY, &index, 20);
    // Run 2 is throttled when it asks for page 2.
    host.answer_list(
        "work",
        "default-0-19",
        &json!({ "items": [], "end": false, "listingSource": "api",
                 "throttleStop": { "status": 429, "retryAfterSecs": 1 } }),
    );
    let throttled = device.sweep(
        &mut log,
        "run 2 (throttled while listing)",
        &host,
        "chatgpt",
        "work",
        &[],
    );
    assert_eq!(throttled["outcome"], "throttled", "{throttled}");
    assert_eq!(
        host.list_requests().len(),
        2,
        "page 1, then the refused page 2"
    );
    assert!(
        host.fetched_ids().is_empty(),
        "no read after a throttle stop"
    );
    assert_eq!(
        device.account_state("chatgpt", "default")["watermark"],
        watermark,
        "an interrupted listing does not move the watermark"
    );
    let retry = throttled["retryNotBefore"].as_str().expect("retryNotBefore").to_string();
    wait_until(&retry);

    // Run 3: page 1 is as run 2 stored it; the listing must go on.
    install_chatgpt(&host, "work", AVERY, &index, 20);
    let resumed = device.sweep(&mut log, "run 3 (resumed)", &host, "chatgpt", "work", &[]);
    assert_eq!(resumed["outcome"], "ok", "{resumed}");
    let default_pages = host.list_requests().into_iter().filter(|p| p["archived"] != true).count();
    assert!(
        default_pages >= 2,
        "the listing must go past the stored page 1 ({default_pages} pages)"
    );
    assert_eq!(
        set(&host.fetched_ids()),
        set(&changed),
        "exactly the changed conversations are read"
    );
}

/// Spec §9 test 4: a conversation whose listed update time moves becomes
/// `stale`, is read exactly once, and `ah chat-history search` finds its new
/// turn.
#[test]
fn e2e_sync_state_changed_conversation_becomes_stale_and_is_refetched() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_changed_conversation_becomes_stale_and_is_refetched",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let mut index = convs("conv", 5, base(), 3);
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    device.sweep(&mut log, "run 1", &host, "chatgpt", "work", &[]);
    assert_eq!(host.fetched_ids().len(), 5);

    index[2].updated = base() + Duration::hours(2);
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.answer_fetch(
        "work",
        "conv-0003",
        &thread_answer(
            "chatgpt",
            "conv-0003",
            "a fresh lighthouse lantern answer",
            true,
        ),
    );
    // The listing alone makes it stale (checked through a sweep that reads nothing).
    let listed_only = device.sweep(
        &mut log,
        "run 2 (list, read nothing)",
        &host,
        "chatgpt",
        "work",
        &["--limit", "0"],
    );
    assert_eq!(listed_only["staleCount"], 1, "{listed_only}");
    assert_eq!(device.state_of("conv-0003"), "stale");
    let changed = device.sweep(&mut log, "run 3", &host, "chatgpt", "work", &[]);
    assert_eq!(changed["syncedCount"], 1, "{changed}");
    assert_eq!(host.fetched_ids(), ["conv-0003"]);
    assert_eq!(device.state_of("conv-0003"), "fetched");
    let hits = device.run_json(
        &mut log,
        "search",
        &["chat-history", "search", "lantern", "--json"],
    );
    let found: Vec<&str> = hits
        .as_array()
        .expect("hits")
        .iter()
        .filter_map(|h| h["providerConversationId"].as_str())
        .collect();
    assert_eq!(found, ["conv-0003"], "{hits}");
    device.sweep(&mut log, "run 4", &host, "chatgpt", "work", &[]);
    assert!(host.fetched_ids().is_empty(), "read exactly once");
}

/// Spec §9 test 5: an empty conversation is read once, counted in
/// `emptyCount` and not in `skippedExistingCount`, and not read again until
/// its update time changes (Claude, whose listing is one request).
#[test]
fn e2e_sync_state_empty_conversation_is_not_reread() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_empty_conversation_is_not_reread");
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let mut index = vec![
        Conv::new("conv-c1", base()),
        Conv::new("conv-c2", base() - Duration::minutes(20)),
        Conv::new("conv-ce", base() - Duration::minutes(40)),
    ];
    let install = |index: &[Conv]| {
        let mut items = index.to_vec();
        items.iter_mut().for_each(|c| c.context = "org-0001".into());
        let mut page = whole_page(&sorted(&items));
        page["accountEmail"] = json!(AVERY);
        page["contexts"] = json!(["org-0001"]);
        host.answer_list("work", "first", &page);
    };
    install(&index);
    host.answer_fetch_default("work", &captured_template("claude"));
    host.answer_fetch("work", "conv-ce", &empty_answer("conv-ce"));

    let first = device.sweep(&mut log, "run 1", &host, "claude", "work", &[]);
    assert_eq!(first["emptyCount"], 1, "{first}");
    assert_eq!(first["skippedExistingCount"], 0, "{first}");
    assert_eq!(first["syncedCount"], 2, "{first}");
    assert_eq!(first["listingComplete"], true, "{first}");
    assert_eq!(device.state_of("conv-ce"), "empty");

    let second = device.sweep(&mut log, "run 2", &host, "claude", "work", &[]);
    assert!(host.fetched_ids().is_empty(), "nothing is read again");
    assert_eq!(second["emptyCount"], 0, "{second}");
    assert_eq!(second["skippedExistingCount"], 2, "{second}");

    index[2].updated = base() + Duration::hours(1);
    install(&index);
    let third = device.sweep(&mut log, "run 3", &host, "claude", "work", &[]);
    assert_eq!(host.fetched_ids(), ["conv-ce"]);
    assert_eq!(third["emptyCount"], 1, "{third}");
}

/// Spec §5.6.1: a conversation listed without an update time (Gemini when
/// `MaZiqc` does not answer) is read once, not again while its `fetched_at`
/// is within `[ask] backfill-unversioned-refresh-days` (default 30), and
/// re-read once it is older. The refresh read replaces the stored body only
/// when the content changed, captured or not; otherwise only `fetched_at`
/// moves.
#[test]
fn e2e_sync_state_unversioned_conversation_refreshed_only_after_interval() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_unversioned_conversation_refreshed_only_after_interval",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    // A listing that names no times at all.
    let mut page = whole_page(&[Conv::new("gem-0001", base()), Conv::new("gem-0002", base())]);
    for item in page["items"].as_array_mut().expect("items") {
        let item = item.as_object_mut().expect("item");
        item.remove("updatedAt");
        item.remove("createdAt");
    }
    page["accountEmail"] = json!(AVERY);
    page["contexts"] = json!(["default"]);
    host.answer_list("work", "first", &page);
    // The reads carry the conversation's own times (as `hNvQHb` does), so
    // the stored payload depends only on the content.
    let timed = |answer: Value| {
        let mut answer = answer;
        answer["threads"][0]["createdAt"] = json!("2026-10-01T08:00:00.000Z");
        answer["threads"][0]["updatedAt"] = json!("2026-10-01T09:00:00.000Z");
        answer
    };
    host.answer_fetch_default("work", &timed(captured_template("gemini")));
    let payload_sql = "SELECT hex(encrypted_payload_blob) FROM chat_sessions \
                       WHERE provider_conversation_id = 'gem-0001'";
    let fetched_at_sql = "SELECT fetched_at FROM chat_sync_conversations \
                          WHERE provider_conversation_id = 'gem-0001'";
    let age = |days: i64| {
        let at = (Utc::now() - Duration::days(days))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        device.exec(&format!(
            "UPDATE chat_sync_conversations SET fetched_at = '{at}' \
             WHERE provider_conversation_id = 'gem-0001'"
        ));
        at
    };

    let first = device.sweep(&mut log, "run 1", &host, "gemini", "work", &[]);
    assert_eq!(first["syncedCount"], 2, "{first}");
    assert_eq!(device.state_of("gem-0001"), "fetched");
    assert_eq!(device.sync_row("gem-0001")["remote_updated_at"], None);

    // Within the interval: nothing is read.
    age(29);
    device.sweep(
        &mut log,
        "run 2 (within the interval)",
        &host,
        "gemini",
        "work",
        &[],
    );
    assert!(host.fetched_ids().is_empty(), "{:?}", host.fetched_ids());

    // Past it, with the same content: read again, the body is kept byte for
    // byte (a rewrite reseals it under a fresh nonce), `fetched_at` moves.
    let stored = device.scalar(payload_sql);
    let aged = age(40);
    let third = device.sweep(
        &mut log,
        "run 3 (same content)",
        &host,
        "gemini",
        "work",
        &[],
    );
    assert_eq!(host.fetched_ids(), ["gem-0001"]);
    assert_eq!(third["syncedCount"], 0, "{third}");
    assert_eq!(third["skippedExistingCount"], 1, "{third}");
    assert_eq!(
        device.scalar(payload_sql),
        stored,
        "an unchanged refresh keeps the body"
    );
    let moved = device.scalar(fetched_at_sql).expect("fetched_at");
    assert!(moved > aged, "fetched_at must move: {moved} after {aged}");
    assert_eq!(device.state_of("gem-0001"), "fetched");

    // Past it, with new content: the body is replaced.
    age(40);
    host.answer_fetch(
        "work",
        "gem-0001",
        &timed(thread_answer("gemini", "gem-0001", "a newer answer", true)),
    );
    let fourth = device.sweep(
        &mut log,
        "run 4 (changed content)",
        &host,
        "gemini",
        "work",
        &[],
    );
    assert_eq!(host.fetched_ids(), ["gem-0001"]);
    assert_eq!(fourth["syncedCount"], 1, "{fourth}");
    assert_ne!(
        device.scalar(payload_sql),
        stored,
        "a changed refresh replaces the body"
    );
}

/// Spec §9 test 6: a conversation answering 404 everywhere is retried on the
/// backoff schedule and parked `unreadable` after five attempts; a newer
/// update time revives it; an unparseable body is a `parse` failure.
#[test]
fn e2e_sync_state_unreadable_after_backoff_and_revived_by_newer_time() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_unreadable_after_backoff_and_revived_by_newer_time",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let mut index = vec![
        Conv::new("conv-ok", base()),
        Conv::new("conv-404", base() - Duration::minutes(20)),
        Conv::new("conv-parse", base() - Duration::minutes(40)),
    ];
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    host.answer_fetch(
        "work",
        "conv-404",
        &failure_answer("conv-404", 404, "not-found"),
    );
    host.answer_fetch(
        "work",
        "conv-parse",
        &failure_answer("conv-parse", 200, "parse"),
    );

    for attempt in 1..=5u32 {
        if attempt > 1 {
            // The backoff has passed (instead of waiting hours).
            device.exec(
                "UPDATE chat_sync_conversations SET next_attempt_at = '2000-01-01T00:00:00.000Z' \
                 WHERE provider_conversation_id = 'conv-404'",
            );
        }
        let before = Utc::now();
        let report = device.sweep(
            &mut log,
            &format!("attempt {attempt}"),
            &host,
            "chatgpt",
            "work",
            &[],
        );
        assert_eq!(report["outcome"], "partial", "{report}");
        let read = host.fetched_ids();
        assert!(
            read.contains(&"conv-404".to_string()),
            "attempt {attempt} reads conv-404: {read:?}"
        );
        if attempt > 1 {
            assert!(
                !read.contains(&"conv-parse".to_string()),
                "conv-parse waits for its backoff: {read:?}"
            );
        }
        let row = device.sync_row("conv-404");
        assert_eq!(
            row["attempts"].as_deref(),
            Some(attempt.to_string().as_str())
        );
        assert_eq!(row["last_error_kind"].as_deref(), Some("not-found"));
        assert_eq!(row["last_error_status"].as_deref(), Some("404"));
        let expected_state = if attempt < 5 { "failed" } else { "unreadable" };
        assert_eq!(
            row["body_state"].as_deref(),
            Some(expected_state),
            "attempt {attempt}"
        );
        let next = DateTime::parse_from_rfc3339(
            row["next_attempt_at"].as_deref().expect("next_attempt_at"),
        )
        .expect("RFC 3339")
        .with_timezone(&Utc);
        let backoff = Duration::hours(4i64.pow(attempt - 1));
        assert!(
            next >= before + backoff - Duration::seconds(5)
                && next <= Utc::now() + backoff + Duration::seconds(5),
            "attempt {attempt}: next attempt at {next}, expected about {backoff} from now"
        );
    }
    let parse = device.sync_row("conv-parse");
    assert_eq!(parse["last_error_kind"].as_deref(), Some("parse"));
    assert_eq!(parse["body_state"].as_deref(), Some("failed"));

    // Parked: not read even when its backoff has passed.
    device.exec(
        "UPDATE chat_sync_conversations SET next_attempt_at = '2000-01-01T00:00:00.000Z' \
         WHERE provider_conversation_id = 'conv-404'",
    );
    device.sweep(&mut log, "parked", &host, "chatgpt", "work", &[]);
    assert!(
        !host.fetched_ids().contains(&"conv-404".to_string()),
        "an unreadable row is not read"
    );

    // A newer update time revives it.
    index[1].updated = base() + Duration::hours(3);
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.clear_fetch("work", "conv-404");
    let revived = device.sweep(&mut log, "revived", &host, "chatgpt", "work", &[]);
    assert!(
        host.fetched_ids().contains(&"conv-404".to_string()),
        "{revived}"
    );
    let row = device.sync_row("conv-404");
    assert_eq!(row["body_state"].as_deref(), Some("fetched"));
    assert_eq!(row["attempts"].as_deref(), Some("0"));
}

/// Spec §9 test 7: a conversation removed from the listing is marked gone only
/// by a complete listing, never by an incremental or a page listing, and its
/// local copy stays searchable.
#[test]
fn e2e_sync_state_deleted_conversation_gone_only_after_complete_listing() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_deleted_conversation_gone_only_after_complete_listing",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let index = convs("conv", 30, base(), 2);
    install_chatgpt(&host, "work", AVERY, &index, 20);
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    host.answer_fetch(
        "work",
        "conv-0025",
        &thread_answer(
            "chatgpt",
            "conv-0025",
            "a remembered breakwater answer",
            true,
        ),
    );
    device.sweep(&mut log, "run 1", &host, "chatgpt", "work", &[]);
    assert_eq!(device.state_of("conv-0025"), "fetched");

    let remaining: Vec<Conv> = index.iter().filter(|c| c.id != "conv-0025").cloned().collect();
    install_chatgpt(&host, "work", AVERY, &remaining, 20);
    // Incremental: stops early, marks nothing gone.
    let incremental = device.sweep(
        &mut log,
        "run 2 (incremental)",
        &host,
        "chatgpt",
        "work",
        &[],
    );
    assert_eq!(incremental["earlyStop"], true, "{incremental}");
    assert_eq!(device.sync_row("conv-0025")["gone_at"], None);

    // A page listing (the endpoint failed; the sidebar was read) marks nothing gone.
    host.clear_listing("work");
    let mut page = whole_page(&sorted(&remaining));
    page["listingSource"] = json!("page");
    page["accountEmail"] = json!(AVERY);
    page["contexts"] = json!(["default"]);
    for item in page["items"].as_array_mut().expect("items") {
        item.as_object_mut().expect("item").remove("updatedAt");
    }
    host.answer_list("work", "first", &page);
    let from_page = device.sweep(
        &mut log,
        "run 3 (page listing)",
        &host,
        "chatgpt",
        "work",
        &[],
    );
    assert_eq!(from_page["listingSource"], "page", "{from_page}");
    assert_eq!(from_page["listingComplete"], false, "{from_page}");
    assert_eq!(device.sync_row("conv-0025")["gone_at"], None);

    // A complete listing marks it gone; the local copy stays.
    install_chatgpt(&host, "work", AVERY, &remaining, 20);
    let full = device.sweep(
        &mut log,
        "run 4 (--full-listing)",
        &host,
        "chatgpt",
        "work",
        &["--full-listing"],
    );
    assert_eq!(full["listingComplete"], true, "{full}");
    assert!(
        device.sync_row("conv-0025")["gone_at"].is_some(),
        "gone after a complete listing"
    );
    assert_eq!(
        device
            .scalar("SELECT COUNT(*) FROM chat_sync_conversations WHERE gone_at IS NOT NULL")
            .as_deref(),
        Some("1")
    );
    let hits = device.run_json(
        &mut log,
        "search",
        &["chat-history", "search", "breakwater", "--json"],
    );
    assert_eq!(hits[0]["providerConversationId"], "conv-0025", "{hits}");
    let status = device.run_json(&mut log, "status", &["chat-history", "status", "--json"]);
    let block = status["syncState"]
        .as_array()
        .expect("syncState")
        .iter()
        .find(|b| b["accountContext"] == "default")
        .expect("the default context's block");
    assert_eq!(block["gone"], 1, "{status}");
    assert_eq!(block["listed"], 29, "{status}");
}

/// Spec §9 test 8: a listing whose order is broken runs to the end and sets
/// `listing_trusted` to 0; the next complete, ordered listing restores it
/// (Grok, token paging).
#[test]
fn e2e_sync_state_order_violation_lists_to_end_and_untrusts_context() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_order_violation_lists_to_end_and_untrusts_context",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let index = convs("conv", 30, base(), 2);
    let install = |listing: &[Conv]| {
        host.clear_listing("work");
        install_listing(
            &host,
            "work",
            "default",
            false,
            &grok_pages(listing, 10),
            Some((AVERY, &["default"])),
        );
    };
    install(&index);
    host.answer_fetch_default("work", &captured_template("grok"));
    device.sweep(&mut log, "run 1", &host, "grok", "work", &[]);
    assert_eq!(host.list_requests().len(), 3);
    assert_eq!(
        device.account_state("grok", "default")["listing_trusted"].as_deref(),
        Some("1")
    );
    let watermark = device.account_state("grok", "default")["watermark"].clone();
    assert!(watermark.is_some());

    // Run 2: the provider returns page 1 out of order.
    let mut broken = index.clone();
    broken.swap(2, 3);
    install(&broken);
    let violated = device.sweep(&mut log, "run 2 (order broken)", &host, "grok", "work", &[]);
    assert_eq!(
        host.list_requests().len(),
        3,
        "a broken order lists to the end"
    );
    assert_eq!(violated["earlyStop"], false, "{violated}");
    let state = device.account_state("grok", "default");
    assert_eq!(state["listing_trusted"].as_deref(), Some("0"));
    assert_eq!(
        state["watermark"], watermark,
        "a violated listing does not move the watermark"
    );

    // Run 3: ordered again, but untrusted: to the end, then trusted.
    install(&index);
    device.sweep(
        &mut log,
        "run 3 (ordered, untrusted)",
        &host,
        "grok",
        "work",
        &[],
    );
    assert_eq!(
        host.list_requests().len(),
        3,
        "an untrusted context lists to the end"
    );
    assert_eq!(
        device.account_state("grok", "default")["listing_trusted"].as_deref(),
        Some("1")
    );

    // Run 4: trusted: the early stop again.
    let trusted = device.sweep(&mut log, "run 4 (trusted)", &host, "grok", "work", &[]);
    assert_eq!(host.list_requests().len(), 1, "{trusted}");
    assert_eq!(trusted["earlyStop"], true, "{trusted}");
}

/// Spec §9 test 9: the CLI is killed after the host answered one read and
/// before the next; every completed read is in the store with its state, and
/// the next run repeats no listing page beyond the early-stop page and no
/// completed read.
#[test]
fn e2e_sync_state_kill_between_two_reads_loses_nothing() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_kill_between_two_reads_loses_nothing");
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let index = convs("conv", 10, base(), 2);
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.answer_fetch_default("work", &captured_template("chatgpt"));

    // The host kills the CLI when the 4th read arrives: three were answered.
    host.new_run();
    host.kill_at_fetch(4);
    let output = device.backfill_hooked(&mut log, "run 1 (killed)", &host, "chatgpt", "work", &[]);
    assert!(!output.status.success(), "the CLI was killed");
    let answered: Vec<String> = host.fetched_ids().into_iter().take(3).collect();
    assert_eq!(answered.len(), 3);
    for id in &answered {
        let row = device.sync_row(id);
        assert_eq!(
            row["body_state"].as_deref(),
            Some("fetched"),
            "{id}: {row:?}"
        );
        assert!(row["session_id"].is_some(), "{id} is linked to its session");
    }
    let captured =
        device.scalar("SELECT COUNT(*) FROM chat_sessions WHERE encrypted_source_blob IS NOT NULL");
    assert_eq!(
        captured.as_deref(),
        Some("3"),
        "every completed read is stored with its capture"
    );
    assert_eq!(
        device
            .scalar("SELECT COUNT(*) FROM chat_sync_conversations WHERE body_state = 'discovered'")
            .as_deref(),
        Some("7")
    );

    let resumed = device.sweep(&mut log, "run 2", &host, "chatgpt", "work", &[]);
    assert_eq!(resumed["outcome"], "ok", "{resumed}");
    assert_eq!(host.list_requests().len(), 2, "one page per listing");
    let read = host.fetched_ids();
    assert_eq!(read.len(), 7);
    let expected: BTreeSet<String> = ids(&index).difference(&set(&answered)).cloned().collect();
    assert_eq!(set(&read), expected, "no completed read is repeated");
}

/// A session as the previous release wrote it (captured or page-scraped).
fn previous_release_session(
    session_id: &str,
    profile: &str,
    conversation: &str,
    email: Option<&str>,
    updated_at: &str,
    captured: bool,
    answer: &str,
) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    if let Some(email) = email {
        extra_metadata.insert("account_email".to_string(), email.to_string());
    }
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: "chatgpt".to_string(),
        profile_name: profile.to_string(),
        provider_conversation_id: Some(conversation.to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-10-01T08:00:00.000Z".to_string(),
        updated_at: updated_at.to_string(),
        payload: ChatConversationPayload {
            title: format!("Invented {conversation}"),
            provider_url: None,
            model: None,
            turns: vec![
                ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content: format!("question about {conversation}"),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
                ChatTurn {
                    turn_index: 1,
                    role: ChatRole::Assistant,
                    content: answer.to_string(),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
            ],
            extra_metadata,
        },
        source: captured.then(|| ChatSourceCapture {
            provider: "chatgpt".to_string(),
            schema: "chatgpt.invented-capture/v1".to_string(),
            captured_at: "2026-10-01T09:00:00.000Z".to_string(),
            body: format!("{{\"answer\":\"{answer}\"}}"),
        }),
    }
}

/// Write `sessions` as the previous release left them: through the store,
/// each under a temporary conversation id (so the HBR6 write path does not
/// resolve it to an earlier row), then the real id set with SQL and the HBR6
/// tables dropped.
fn write_previous_release_store(device: &Device, sessions: &[UpsertChatSessionRequest]) {
    block_on(async {
        let (db, store) = device.open_store().await;
        for (i, session) in sessions.iter().enumerate() {
            let mut staged = session.clone();
            staged.provider_conversation_id = Some(format!("staging-{i}"));
            store.upsert_session(&staged).await.expect("write a fixture session");
        }
        db.pool().close().await;
    });
    for session in sessions {
        device.exec(&format!(
            "UPDATE chat_sessions SET provider_conversation_id = '{}' WHERE session_id = '{}'",
            session.provider_conversation_id.as_deref().expect("conversation id"),
            session.session_id
        ));
    }
    device.exec(
        "DROP TABLE chat_sync_listings; DROP TABLE chat_sync_conversations; \
         DROP TABLE chat_sync_accounts; DROP TABLE chat_sync_account_throttle; \
         DROP TABLE chat_session_aliases;",
    );
}

/// Spec §9 test 10: a store written by the current release (captured and
/// page-scraped rows) is seeded per spec §6.2, and the first run re-reads only
/// rows whose listed time is newer than their stored `updated_at` (and the
/// page-scraped one, and what is new).
#[test]
fn e2e_sync_state_seeding_from_current_release_store() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_seeding_from_current_release_store");
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let t_a = base() - Duration::minutes(10);
    let t_b = base() - Duration::minutes(40);
    let t_c = base() - Duration::minutes(70);
    write_previous_release_store(
        &device,
        &[
            previous_release_session(
                "chatgpt:work:conv-a",
                "work",
                "conv-a",
                Some(AVERY),
                &sync_host::iso(t_a),
                true,
                "a",
            ),
            previous_release_session(
                "chatgpt:work:conv-b",
                "work",
                "conv-b",
                Some(AVERY),
                &sync_host::iso(t_b),
                true,
                "b",
            ),
            previous_release_session(
                "chatgpt:work:conv-c",
                "work",
                "conv-c",
                Some(AVERY),
                &sync_host::iso(t_c),
                false,
                "c",
            ),
        ],
    );

    // Seeded on open: captured rows `fetched` (not yet compared), the
    // page-scraped one `stale`, none listed yet.
    let status = device.run_json(&mut log, "status", &["chat-history", "status", "--json"]);
    let blocks = status["syncState"].as_array().expect("syncState");
    assert_eq!(blocks.len(), 1, "{status}");
    assert_eq!(blocks[0]["account"], format!("email:{AVERY}"), "{status}");
    assert_eq!(blocks[0]["accountContext"], Value::Null, "{status}");
    assert_eq!(blocks[0]["byState"]["fetched"], 2, "{status}");
    assert_eq!(blocks[0]["byState"]["stale"], 1, "{status}");
    assert_eq!(device.sync_row("conv-a")["fetched_remote_updated_at"], None);

    // The provider: conv-a unchanged since capture, conv-b continued, conv-d new.
    let index = vec![
        Conv::new("conv-b", t_b + Duration::hours(2)),
        Conv::new("conv-d", base()),
        Conv::new("conv-a", t_a),
        Conv::new("conv-c", t_c),
    ];
    install_chatgpt(&host, "work", AVERY, &index, 100);
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    let report = device.sweep(&mut log, "first HBR6 run", &host, "chatgpt", "work", &[]);
    assert_eq!(report["outcome"], "ok", "{report}");
    assert_eq!(
        set(&host.fetched_ids()),
        ["conv-b", "conv-c", "conv-d"].map(String::from).into_iter().collect(),
        "conv-a, unchanged since its capture, is not read"
    );
    let a = device.sync_row("conv-a");
    assert_eq!(a["body_state"].as_deref(), Some("fetched"));
    assert_eq!(
        a["fetched_remote_updated_at"].as_deref(),
        Some(sync_host::iso(t_a).as_str())
    );
    // The sessions read update the existing rows; nothing is duplicated.
    assert_eq!(
        device.scalar("SELECT COUNT(*) FROM chat_sessions").as_deref(),
        Some("4")
    );
}

/// Spec §9 test 11 (write side, §6.4): after a merge, a backfill by either
/// profile and an import of a bundle carrying the merged-away session id
/// update the surviving row and create no new one.
#[test]
fn e2e_sync_state_writes_resolve_to_merged_row() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_writes_resolve_to_merged_row");
    let device = Device::new();
    let other = Device::with_key([9u8; 32]);
    let output = device.run(
        &mut log,
        "credentials init",
        &["credentials", "init", "--device-name", "device-a"],
    );
    assert!(
        output.status.success(),
        "credentials init failed (see the test log)"
    );
    let vault_dir = other.home().join("credentials/vault");
    std::fs::create_dir_all(&vault_dir).expect("mkdir vault");
    std::fs::copy(
        device.home().join("credentials/vault/umk.json"),
        vault_dir.join("umk.json"),
    )
    .expect("share the wrapped UMK");
    for profile in ["profile-a", "profile-b"] {
        device.write_profile(profile, Some(AVERY));
    }
    let winner = "chatgpt:profile-a:conv-dup";
    let loser = "chatgpt:profile-b:conv-dup";
    write_previous_release_store(
        &device,
        &[
            previous_release_session(
                winner,
                "profile-a",
                "conv-dup",
                Some(AVERY),
                "2026-10-10T10:00:00.000Z",
                true,
                "captured copy",
            ),
            previous_release_session(
                loser,
                "profile-b",
                "conv-dup",
                Some(AVERY),
                "2026-10-11T10:00:00.000Z",
                false,
                "scraped copy",
            ),
        ],
    );
    let status = device.run(
        &mut log,
        "status (merges on open)",
        &["chat-history", "status"],
    );
    assert!(status.status.success());
    assert!(
        String::from_utf8_lossy(&status.stderr)
            .contains("Merged duplicate sessions: provider=chatgpt groups=1 rows_removed=1"),
        "the merge is reported on stderr (see the test log)"
    );
    let surviving = || {
        device.rows(
            "SELECT session_id FROM chat_sessions WHERE provider_conversation_id = 'conv-dup'",
        )
    };
    assert_eq!(surviving(), vec![vec![Some(winner.to_string())]]);

    // Backfills by the losing profile, then the winning one.
    let host = SyncHost::new(device.root.path());
    let mut conv = Conv::new("conv-dup", base());
    for (profile, answer) in [
        ("profile-b", "first backfilled lighthouse"),
        ("profile-a", "second backfilled harbour"),
    ] {
        conv.updated += Duration::hours(1);
        install_chatgpt(&host, profile, AVERY, std::slice::from_ref(&conv), 100);
        host.answer_fetch(
            profile,
            "conv-dup",
            &thread_answer("chatgpt", "conv-dup", answer, true),
        );
        let report = device.sweep(
            &mut log,
            &format!("backfill {profile}"),
            &host,
            "chatgpt",
            profile,
            &[],
        );
        assert_eq!(report["syncedCount"], 1, "{report}");
        assert_eq!(
            surviving(),
            vec![vec![Some(winner.to_string())]],
            "{profile} wrote the surviving row"
        );
        let shown = device.run_json(&mut log, "show", &["chat-history", "show", loser, "--json"]);
        assert_eq!(shown["sessionId"], winner, "the alias resolves: {shown}");
        assert_eq!(shown["payload"]["turns"][1]["content"], answer, "{shown}");
    }

    // An import of a bundle carrying the merged-away id (from another device
    // of the vault, written before the merge) updates the surviving row.
    block_on(async {
        let (db, store) = other.open_store().await;
        store
            .upsert_session(&previous_release_session(
                loser,
                "profile-b",
                "conv-dup",
                Some(AVERY),
                "2026-12-01T10:00:00.000Z",
                true,
                "imported newer copy",
            ))
            .await
            .expect("seed the other device");
        db.pool().close().await;
    });
    let bundle = other.root.path().join("history.ahh");
    let exported = other.run_json(
        &mut log,
        "export",
        &[
            "chat-history",
            "export",
            "--to-device",
            "device-a",
            "--output",
            bundle.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(exported["sessionCount"], 1, "{exported}");
    let imported = device.run_json(
        &mut log,
        "import",
        &["chat-history", "import", bundle.to_str().unwrap(), "--json"],
    );
    assert_eq!(imported["updated"], 1, "{imported}");
    assert_eq!(imported["inserted"], 0, "{imported}");
    assert_eq!(
        surviving(),
        vec![vec![Some(winner.to_string())]],
        "the import wrote the surviving row"
    );
    let shown = device.run_json(
        &mut log,
        "show",
        &["chat-history", "show", winner, "--json"],
    );
    assert_eq!(
        shown["payload"]["turns"][1]["content"], "imported newer copy",
        "{shown}"
    );
    assert_eq!(
        device.sync_row("conv-dup")["fetched_remote_updated_at"],
        None,
        "an import that replaced the body makes the next listing compare again"
    );
}

/// Spec §6.4, writes that match no row: a bundle entry whose session id is
/// held by another account's session (the email rule never matches it) is
/// reported as `skipped`, `account-conflict` by `--dry-run` and by the real
/// import alike; the real import succeeds, writes the bundle's other entry,
/// and leaves the other account's row byte-identical.
#[test]
fn e2e_sync_state_import_skips_another_accounts_session() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_import_skips_another_accounts_session",
    );
    let device = Device::new();
    let other = Device::with_key([9u8; 32]);
    let output = device.run(
        &mut log,
        "credentials init",
        &["credentials", "init", "--device-name", "device-a"],
    );
    assert!(
        output.status.success(),
        "credentials init failed (see the test log)"
    );
    let vault_dir = other.home().join("credentials/vault");
    std::fs::create_dir_all(&vault_dir).expect("mkdir vault");
    std::fs::copy(
        device.home().join("credentials/vault/umk.json"),
        vault_dir.join("umk.json"),
    )
    .expect("share the wrapped UMK");
    let shared = "chatgpt:profile-a:conv-shared";
    let fresh = "chatgpt:profile-a:conv-fresh";
    block_on(async {
        let (db, store) = device.open_store().await;
        store
            .upsert_session(&previous_release_session(
                shared,
                "profile-a",
                "conv-shared",
                Some(AVERY),
                "2026-10-10T10:00:00.000Z",
                true,
                "avery's conversation",
            ))
            .await
            .expect("seed this device");
        db.pool().close().await;
    });
    block_on(async {
        let (db, store) = other.open_store().await;
        for (id, conversation) in [(shared, "conv-shared"), (fresh, "conv-fresh")] {
            store
                .upsert_session(&previous_release_session(
                    id,
                    "profile-a",
                    conversation,
                    Some(BLAKE),
                    "2026-12-01T10:00:00.000Z",
                    true,
                    "blake's conversation",
                ))
                .await
                .expect("seed the other device");
        }
        db.pool().close().await;
    });
    let bundle = other.root.path().join("history.ahh");
    let exported = other.run_json(
        &mut log,
        "export",
        &[
            "chat-history",
            "export",
            "--to-device",
            "device-a",
            "--output",
            bundle.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(exported["sessionCount"], 2, "{exported}");
    let stored = || {
        device.rows(
            "SELECT session_id, account_email, updated_at, last_synced_at, \
             hex(content_hash), hex(encrypted_summary_blob), hex(encrypted_payload_blob), \
             hex(encrypted_source_blob) FROM chat_sessions WHERE session_id = 'chatgpt:profile-a:conv-shared'",
        )
    };
    let before = stored();
    assert_eq!(before.len(), 1);

    let decisions = |report: &Value| -> Vec<(String, String)> {
        report["sessions"]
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
            .collect()
    };
    let expected = vec![
        (fresh.to_string(), "inserted:".to_string()),
        (shared.to_string(), "skipped:account-conflict".to_string()),
    ];
    let dry = device.run_json(
        &mut log,
        "import --dry-run",
        &[
            "chat-history",
            "import",
            bundle.to_str().unwrap(),
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(decisions(&dry), expected, "{dry}");
    assert_eq!(dry["skipped"]["accountConflict"], 1, "{dry}");
    // `run_json` asserts the exit status: the real import completes.
    let real = device.run_json(
        &mut log,
        "import",
        &["chat-history", "import", bundle.to_str().unwrap(), "--json"],
    );
    assert_eq!(decisions(&real), expected, "{real}");
    assert_eq!(real["inserted"], 1, "{real}");
    assert_eq!(real["skipped"]["accountConflict"], 1, "{real}");
    assert_eq!(stored(), before, "the other account's row is unchanged");
    assert_eq!(
        device.rows("SELECT account_email FROM chat_sessions WHERE session_id = 'chatgpt:profile-a:conv-fresh'"),
        vec![vec![Some(BLAKE.to_string())]],
        "the bundle's other entry was written"
    );
}

/// Spec §9 test 12: two profiles signed in to two different accounts of one
/// provider (both in the `default` context) keep separate listings and
/// completeness; a complete listing of one marks nothing of the other gone.
/// A sweep with no resolvable account email is `error` and writes nothing.
#[test]
fn e2e_sync_state_accounts_do_not_share_listings() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_accounts_do_not_share_listings");
    let device = Device::new();
    for profile in ["avery-profile", "blake-profile", "anonymous-profile"] {
        device.write_profile(profile, None);
    }
    let host = SyncHost::new(device.root.path());
    let avery = convs("conv-av", 10, base(), 2);
    let blake = convs("conv-bl", 10, base() - Duration::hours(1), 2);
    install_chatgpt(&host, "avery-profile", AVERY, &avery, 100);
    install_chatgpt(&host, "blake-profile", BLAKE, &blake, 100);
    for profile in ["avery-profile", "blake-profile"] {
        host.answer_fetch_default(profile, &captured_template("chatgpt"));
    }
    device.sweep(&mut log, "avery 1", &host, "chatgpt", "avery-profile", &[]);
    device.sweep(&mut log, "blake 1", &host, "chatgpt", "blake-profile", &[]);
    let keys = device.rows(
        "SELECT account_key, COUNT(*) FROM chat_sync_conversations GROUP BY account_key ORDER BY account_key",
    );
    assert_eq!(
        keys,
        vec![
            vec![Some(format!("email:{AVERY}")), Some("10".to_string())],
            vec![Some(format!("email:{BLAKE}")), Some("10".to_string())],
        ]
    );
    assert_eq!(
        device
            .scalar("SELECT COUNT(*) FROM chat_sync_accounts WHERE account_context = 'default'")
            .as_deref(),
        Some("2"),
        "one listing state per account"
    );

    // Avery's complete listing names none of Blake's conversations.
    let full = device.sweep(
        &mut log,
        "avery full",
        &host,
        "chatgpt",
        "avery-profile",
        &["--full-listing"],
    );
    assert_eq!(full["listingComplete"], true, "{full}");
    assert_eq!(
        device
            .scalar("SELECT COUNT(*) FROM chat_sync_conversations WHERE gone_at IS NOT NULL")
            .as_deref(),
        Some("0"),
        "nothing of the other account is gone"
    );
    // Blake's own deletion is seen by Blake's complete listing only.
    install_chatgpt(&host, "blake-profile", BLAKE, &blake[1..], 100);
    device.sweep(
        &mut log,
        "avery full again",
        &host,
        "chatgpt",
        "avery-profile",
        &["--full-listing"],
    );
    assert_eq!(device.sync_row("conv-bl-0001")["gone_at"], None);
    device.sweep(
        &mut log,
        "blake full",
        &host,
        "chatgpt",
        "blake-profile",
        &["--full-listing"],
    );
    assert!(device.sync_row("conv-bl-0001")["gone_at"].is_some());

    // No email from the host and none recorded: `error`, nothing written.
    let mut anonymous = chatgpt_pages(&sorted(&convs("conv-anon", 3, base(), 2)), 100);
    anonymous[0].1["contexts"] = json!(["default"]);
    host.answer_list("anonymous-profile", "first", &anonymous[0].1);
    let before = device.rows(
        "SELECT (SELECT COUNT(*) FROM chat_sync_conversations), (SELECT COUNT(*) FROM chat_sync_listings), \
         (SELECT COUNT(*) FROM chat_sync_accounts), (SELECT COUNT(*) FROM chat_sync_account_throttle)",
    );
    let output = device.backfill(
        &mut log,
        "anonymous",
        &host,
        "chatgpt",
        "anonymous-profile",
        &[],
    );
    assert!(
        !output.status.success(),
        "an unknown account fails the run (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    let swept = &report["sweeps"][0];
    assert_eq!(swept["outcome"], "error", "{report}");
    assert!(
        swept["error"].as_str().unwrap_or_default().contains("account identity unknown"),
        "{report}"
    );
    assert!(host.fetched_ids().is_empty());
    assert_eq!(
        device.rows(
            "SELECT (SELECT COUNT(*) FROM chat_sync_conversations), (SELECT COUNT(*) FROM chat_sync_listings), \
             (SELECT COUNT(*) FROM chat_sync_accounts), (SELECT COUNT(*) FROM chat_sync_account_throttle)",
        ),
        before,
        "a sweep of an unknown account writes no account or sync state"
    );
    // HBR7 (§7.1): it still records its outcome for the profile.
    assert_eq!(
        device.scalar(
            "SELECT last_reason FROM chat_backfill_cursors WHERE profile_name = 'anonymous-profile'"
        )
        .as_deref(),
        Some("account-unknown")
    );
}

/// Spec §9 test 14: two profiles signed in to one account: a throttle stop
/// in a sweep through the first keeps a sweep through the second from
/// starting until the account's window closes, and `--ignore-throttle`
/// sweeps anyway.
#[test]
fn e2e_sync_state_throttle_is_shared_by_profiles_of_one_account() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_throttle_is_shared_by_profiles_of_one_account",
    );
    let device = Device::new();
    device.write_profile("first-profile", None);
    device.write_profile("second-profile", Some(AVERY));
    let host = SyncHost::new(device.root.path());
    let index = convs("conv", 6, base(), 2);
    for profile in ["first-profile", "second-profile"] {
        install_chatgpt(&host, profile, AVERY, &index, 100);
        host.answer_fetch_default(profile, &captured_template("chatgpt"));
    }

    host.new_run();
    host.throttle_after(1, 3);
    let output = device.backfill_hooked(
        &mut log,
        "first profile (throttled)",
        &host,
        "chatgpt",
        "first-profile",
        &[],
    );
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let first = &report["sweeps"][0];
    assert_eq!(first["outcome"], "throttled", "{report}");
    let retry = first["retryNotBefore"].as_str().expect("retryNotBefore").to_string();
    assert_eq!(
        device.scalar(&format!(
            "SELECT throttled_until FROM chat_sync_account_throttle WHERE account_key = 'email:{AVERY}'"
        ))
        .as_deref(),
        Some(retry.as_str()),
        "the window is the account's"
    );

    let starts = host.starts();
    let waiting = device.sweep(
        &mut log,
        "second profile (inside the window)",
        &host,
        "chatgpt",
        "second-profile",
        &[],
    );
    assert_eq!(waiting["outcome"], "throttled", "{waiting}");
    assert_eq!(waiting["retryNotBefore"], retry.as_str(), "{waiting}");
    assert_eq!(
        host.starts(),
        starts,
        "no host starts while the account is throttled"
    );

    let forced = device.sweep(
        &mut log,
        "second profile (--ignore-throttle)",
        &host,
        "chatgpt",
        "second-profile",
        &["--ignore-throttle"],
    );
    assert_eq!(host.starts(), starts + 1, "--ignore-throttle sweeps anyway");
    assert_eq!(forced["outcome"], "ok", "{forced}");

    wait_until(&retry);
    device.sweep(
        &mut log,
        "first profile (after the window)",
        &host,
        "chatgpt",
        "first-profile",
        &[],
    );
    assert_eq!(host.starts(), starts + 2, "the window closed");
}

/// Spec §9 test 15: a ChatGPT conversation moved to the front between two
/// listing pages is not taken for a shift; a conversation deleted above the
/// current page is, and that listing marks nothing gone and does not move the
/// watermark.
#[test]
fn e2e_sync_state_user_activity_during_listing_is_not_a_shift() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_user_activity_during_listing_is_not_a_shift",
    );
    let device = Device::new();
    device.write_profile("work", None);
    let host = SyncHost::new(device.root.path());
    let mut index = convs("conv", 30, base(), 1);
    install_chatgpt(&host, "work", AVERY, &index, 10);
    host.answer_fetch_default("work", &captured_template("chatgpt"));
    device.sweep(&mut log, "run 1", &host, "chatgpt", "work", &[]);

    // Install a listing whose first page comes from `before` and every later
    // page from `after`: the provider changed between the two requests.
    let install_changing = |before: &[Conv], after: &[Conv]| {
        install_chatgpt(&host, "work", AVERY, after, 10);
        let first = chatgpt_pages(&sorted(before), 10).remove(0).1;
        host.answer_list("work", "default-0-start", &first);
        let mut with_account = first;
        with_account["accountEmail"] = json!(AVERY);
        with_account["contexts"] = json!(["default"]);
        host.answer_list("work", "first", &with_account);
    };

    // Run 2: the user continues conv-0015 after page 1 was read.
    let before = index.clone();
    index[14].updated = base() + Duration::hours(1);
    install_changing(&before, &index);
    let moved = device.sweep(
        &mut log,
        "run 2 (moved to the front)",
        &host,
        "chatgpt",
        "work",
        &[],
    );
    assert_eq!(
        moved["earlyStop"], true,
        "not a shift: the listing stops early as usual: {moved}"
    );
    let default_pages = host.list_requests().into_iter().filter(|p| p["archived"] != true).count();
    assert_eq!(default_pages, 2, "page 1, then page 2 where it stops");
    assert_eq!(
        device.state_of("conv-0015"),
        "fetched",
        "missed by this listing"
    );
    // The next listing sees it.
    install_chatgpt(&host, "work", AVERY, &index, 10);
    device.sweep(&mut log, "run 3", &host, "chatgpt", "work", &[]);
    assert_eq!(host.fetched_ids(), ["conv-0015"]);
    let watermark = device.account_state("chatgpt", "default")["watermark"].clone();

    // Run 4: conv-0020 changes (so page 1 is not a stop page), and conv-0005
    // is deleted above page 2 after page 1 was read: a shift.
    let mut changed = index.clone();
    changed[19].updated = base() + Duration::hours(2);
    let after: Vec<Conv> = changed.iter().filter(|c| c.id != "conv-0005").cloned().collect();
    install_changing(&changed, &after);
    let shifted = device.sweep(
        &mut log,
        "run 4 (deleted above the page)",
        &host,
        "chatgpt",
        "work",
        &[],
    );
    assert_eq!(shifted["earlyStop"], false, "{shifted}");
    assert_eq!(
        shifted["listingComplete"], false,
        "a shifted listing is not complete: {shifted}"
    );
    let default_pages = host.list_requests().into_iter().filter(|p| p["archived"] != true).count();
    assert!(
        default_pages >= 3,
        "a shifted listing runs to the end ({default_pages} pages)"
    );
    assert_eq!(
        device.sync_row("conv-0005")["gone_at"],
        None,
        "a shifted listing marks nothing gone"
    );
    assert_eq!(
        device.account_state("chatgpt", "default")["watermark"],
        watermark,
        "a shifted listing does not move the watermark"
    );
}

/// A ChatGPT listing of `items` whose first page reports `email` and
/// `user_id` as the session gives them (either may be absent).
fn install_chatgpt_identity(
    host: &SyncHost,
    profile: &str,
    email: Option<&str>,
    user_id: Option<&str>,
    items: &[Conv],
) {
    host.clear_listing(profile);
    let pages = chatgpt_pages(&sorted(items), 100);
    install_listing(host, profile, "default", false, &pages, None);
    install_listing(
        host,
        profile,
        "default",
        true,
        &chatgpt_pages(&[], 100),
        None,
    );
    let mut first = pages[0].1.clone();
    first["contexts"] = json!(["default"]);
    if let Some(email) = email {
        first["accountEmail"] = json!(email);
    }
    if let Some(user_id) = user_id {
        first["providerUserId"] = json!(user_id);
    }
    host.answer_list(profile, "first", &first);
    host.answer_fetch_default(profile, &captured_template("chatgpt"));
}

impl Device {
    fn metadata_path(&self, profile: &str) -> PathBuf {
        self.profiles_dir().join(profile).join("metadata.json")
    }

    fn metadata(&self, profile: &str) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.metadata_path(profile)).expect("read metadata"),
        )
        .expect("metadata is JSON")
    }

    /// Replace `profile`'s recorded emails: the top-level `email` and
    /// `providerEmails` as given (each removed when `None`).
    fn set_recorded_emails(&self, profile: &str, email: Option<&str>, providers: Option<Value>) {
        let mut value = self.metadata(profile);
        let obj = value.as_object_mut().expect("metadata object");
        obj.remove("email");
        obj.remove("providerEmails");
        if let Some(email) = email {
            obj.insert("email".to_string(), json!(email));
        }
        if let Some(providers) = providers {
            obj.insert("providerEmails".to_string(), providers);
        }
        std::fs::write(self.metadata_path(profile), value.to_string()).expect("write metadata");
    }
}

/// HBR7, `specs/Chat-History-Sync-State.md` §4.1.1: ChatGPT takes its email
/// only from the provider session, or a recorded one when the session's
/// provider user id is recorded for that email and no other; Gemini takes
/// the login label, else the recorded email; the top-level `email` is never
/// read, and only a reported email is recorded.
#[test]
fn e2e_sync_state_email_comes_only_from_the_provider_session() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_email_comes_only_from_the_provider_session",
    );
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    let items = convs("conv-id", 2, base(), 20);

    // 1. No email from the session: neither the top-level `email` nor the
    // Claude account's recorded email is taken (the cross-provider fallback).
    device.write_profile("cross", None);
    device.set_recorded_emails("cross", Some(AVERY), Some(json!({ "claude": AVERY })));
    let before = std::fs::read(device.metadata_path("cross")).expect("metadata bytes");
    install_chatgpt_identity(&host, "cross", None, None, &items);
    let output = device.backfill(&mut log, "cross", &host, "chatgpt", "cross", &[]);
    assert!(
        !output.status.success(),
        "an unknown account fails (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    let swept = &report["sweeps"][0];
    assert_eq!(swept["reason"], "account-unknown", "{report}");
    assert_eq!(swept["accountEmail"], Value::Null, "{report}");
    assert!(host.fetched_ids().is_empty(), "nothing is read");
    assert_eq!(
        device
            .scalar("SELECT COUNT(*) FROM chat_sync_accounts WHERE provider = 'chatgpt'")
            .as_deref(),
        Some("0"),
        "nothing is recorded for an unknown account"
    );
    assert_eq!(
        std::fs::read(device.metadata_path("cross")).expect("metadata bytes"),
        before,
        "nothing is written back to metadata.json"
    );

    // 2. A sweep that reports BLAKE with a user id records both.
    device.write_profile("recorder", None);
    install_chatgpt_identity(
        &host,
        "recorder",
        Some(BLAKE),
        Some("user-invented-blake"),
        &items,
    );
    let recorded = device.sweep(&mut log, "recorder", &host, "chatgpt", "recorder", &[]);
    assert_eq!(recorded["outcome"], "ok", "{recorded}");
    assert_eq!(
        device.metadata("recorder")["providerEmails"]["chatgpt"],
        BLAKE,
        "a reported email is recorded"
    );
    assert_eq!(
        device.metadata("recorder").get("email"),
        None,
        "the top-level email is no longer written"
    );

    // 3. No email from the session, but the user id is recorded for the
    // profile's recorded email (and no other): the sweep proceeds, and the
    // fallback is not written back.
    device.write_profile("fallback", None);
    device.set_recorded_emails("fallback", None, Some(json!({ "chatgpt": BLAKE })));
    let before = std::fs::read(device.metadata_path("fallback")).expect("metadata bytes");
    install_chatgpt_identity(&host, "fallback", None, Some("user-invented-blake"), &items);
    let fallback = device.sweep(&mut log, "fallback", &host, "chatgpt", "fallback", &[]);
    assert_eq!(fallback["outcome"], "ok", "{fallback}");
    assert_eq!(fallback["accountEmail"], BLAKE, "{fallback}");
    assert_eq!(
        std::fs::read(device.metadata_path("fallback")).expect("metadata bytes"),
        before,
        "a fallback result is never written to providerEmails"
    );

    // 4. The user id is recorded for another email: the recorded email is
    // not evidence of this session's account.
    device.write_profile("mismatch", None);
    device.set_recorded_emails("mismatch", None, Some(json!({ "chatgpt": AVERY })));
    install_chatgpt_identity(&host, "mismatch", None, Some("user-invented-blake"), &items);
    let output = device.backfill(&mut log, "mismatch", &host, "chatgpt", "mismatch", &[]);
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    assert_eq!(report["sweeps"][0]["reason"], "account-unknown", "{report}");

    // 5. Gemini takes the login label, recorded for Gemini only; a later
    // sweep whose label gives none falls back to it.
    device.write_profile("gem", None);
    device.set_recorded_emails("gem", Some(AVERY), Some(json!({ "chatgpt": AVERY })));
    let gemini = convs("gem-conv", 2, base(), 20);
    host.clear_listing("gem");
    let mut first = whole_page(&gemini);
    first["accountEmail"] = json!(BLAKE);
    host.answer_list("gem", "first", &first);
    host.answer_fetch_default("gem", &captured_template("gemini"));
    let labelled = device.sweep(&mut log, "gem (label)", &host, "gemini", "gem", &[]);
    assert_eq!(labelled["accountEmail"], BLAKE, "{labelled}");
    let meta = device.metadata("gem");
    assert_eq!(meta["providerEmails"]["gemini"], BLAKE);
    assert_eq!(
        meta["providerEmails"]["chatgpt"], AVERY,
        "other providers stay"
    );
    assert_eq!(
        meta["email"], AVERY,
        "the top-level email is left as it was"
    );
    host.answer_list("gem", "first", &whole_page(&gemini));
    let unlabelled = device.sweep(&mut log, "gem (no label)", &host, "gemini", "gem", &[]);
    assert_eq!(unlabelled["accountEmail"], BLAKE, "{unlabelled}");

    // 6. Gemini without a label and with only the top-level `email` (and
    // another provider's record): the top-level `email` is never read.
    device.write_profile("gem-top", None);
    device.set_recorded_emails("gem-top", Some(AVERY), Some(json!({ "chatgpt": AVERY })));
    host.clear_listing("gem-top");
    host.answer_list("gem-top", "first", &whole_page(&gemini));
    let output = device.backfill(&mut log, "gem-top", &host, "gemini", "gem-top", &[]);
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    assert_eq!(report["sweeps"][0]["reason"], "account-unknown", "{report}");
}

/// HBR7, `specs/Chat-History-Sync-State.md` §4.1.1 "Replacing a session
/// clears its email": `ah browser-profiles import-cookies` and `copy-cookies`
/// remove the recorded email of each provider whose cookies they write (and
/// the top-level `email`), keep the others, and the next sweep records what
/// the provider reports. The source browser is a real Chromium cookie
/// database under the device's home. `ah desktop login-session` needs the
/// Linux login harness (a compositor and a real sign-in), which this suite
/// does not have; its call of the same clearing routine is covered here only
/// through that routine.
#[test]
fn e2e_replacing_a_session_clears_the_recorded_email() {
    use browser_credentials_migration::{
        Cookie, CookieExpiry, CookieValue, CookieWriter, SameSite, chromium::ChromiumCookieStore,
    };
    let mut log = FailureLog::new(SUITE, "e2e_replacing_a_session_clears_the_recorded_email");
    let device = Device::new();
    let created = Utc::now().timestamp() - 600;
    let cookie = |domain: &str, name: &str| Cookie {
        domain: domain.to_string(),
        name: name.to_string(),
        path: "/".to_string(),
        value: CookieValue::Plaintext(format!("invented-{name}")),
        expires: CookieExpiry::AtUnixSeconds(created + 30 * 86_400),
        secure: true,
        http_only: true,
        same_site: SameSite::Lax,
        created,
        last_accessed: created,
    };
    let all = json!({ "chatgpt": AVERY, "claude": AVERY, "gemini": AVERY, "grok": AVERY });

    // import-cookies: the source browser holds a ChatGPT session only.
    let source = device.home().join(".config/google-chrome/Default");
    std::fs::create_dir_all(&source).expect("mkdir source chrome");
    ChromiumCookieStore::new(&source)
        .write_cookies(&[cookie(".chatgpt.com", "__Secure-next-auth.session-token")])
        .expect("write source cookies");
    device.write_profile("imported", None);
    device.set_recorded_emails("imported", Some(AVERY), Some(all.clone()));
    let output = device.run(
        &mut log,
        "import-cookies",
        &[
            "browser-profiles",
            "--json",
            "import-cookies",
            "--profile",
            "imported",
            "--from",
            "Google Chrome:Default",
        ],
    );
    assert!(
        output.status.success(),
        "import-cookies failed (see the test log)"
    );
    let meta = device.metadata("imported");
    assert_eq!(meta.get("email"), None, "{meta}");
    assert_eq!(
        meta["providerEmails"],
        json!({ "claude": AVERY, "gemini": AVERY, "grok": AVERY }),
        "{meta}"
    );

    // copy-cookies: a managed profile holding a Claude session only.
    device.write_profile("claude-source", None);
    for dir in ["browsers/chromium/Default", "browsers/chromium"] {
        ChromiumCookieStore::new(device.profiles_dir().join("claude-source").join(dir))
            .write_cookies(&[cookie(".claude.ai", "sessionKey")])
            .expect("write profile cookies");
    }
    device.write_profile("copied", None);
    device.set_recorded_emails("copied", Some(AVERY), Some(all));
    let output = device.run(
        &mut log,
        "copy-cookies",
        &[
            "browser-profiles",
            "--json",
            "copy-cookies",
            "--from",
            "claude-source",
            "--to",
            "copied",
        ],
    );
    assert!(
        output.status.success(),
        "copy-cookies failed (see the test log)"
    );
    let meta = device.metadata("copied");
    assert_eq!(meta.get("email"), None, "{meta}");
    assert_eq!(
        meta["providerEmails"],
        json!({ "chatgpt": AVERY, "gemini": AVERY, "grok": AVERY }),
        "{meta}"
    );

    // The next sweep records what the provider reports for the new session.
    let host = SyncHost::new(device.root.path());
    install_chatgpt_identity(
        &host,
        "imported",
        Some(BLAKE),
        None,
        &convs("conv-new", 1, base(), 20),
    );
    let swept = device.sweep(
        &mut log,
        "imported sweep",
        &host,
        "chatgpt",
        "imported",
        &[],
    );
    assert_eq!(swept["accountEmail"], BLAKE, "{swept}");
    assert_eq!(
        device.metadata("imported")["providerEmails"]["chatgpt"],
        BLAKE
    );
}

// ===========================================================================
// HBR7: the automatic re-key of an email change (§4.1.2, §9 tests 19 to 23)
// ===========================================================================

/// The new email of an account whose email changed.
const RENAMED: &str = "avery.renamed@example.org";
/// The provider user id of that account, as the session reports it.
const AVERY_ID: &str = "user-invented-avery";

/// `profile` lists `items` (one page, every context in `contexts`) as the
/// provider session reports `email` and `user_id` (either may be absent);
/// every read is captured. Works for every provider: the stand-in answers the
/// first request, and the context listings a paged provider asks for next.
fn identity_listing(
    host: &SyncHost,
    provider: &str,
    profile: &str,
    email: Option<&str>,
    user_id: Option<&str>,
    contexts: &[&str],
    items: &[Conv],
) {
    host.clear_listing(profile);
    let listing = sorted(items);
    let mut first = whole_page(&listing);
    first["contexts"] = json!(contexts);
    if let Some(email) = email {
        first["accountEmail"] = json!(email);
    }
    if let Some(user_id) = user_id {
        first["providerUserId"] = json!(user_id);
    }
    host.answer_list(profile, "first", &first);
    for context in contexts {
        let own: Vec<Conv> = listing.iter().filter(|c| c.context == *context).cloned().collect();
        host.answer_list(profile, &format!("{context}-0-start"), &whole_page(&own));
        host.answer_list(profile, &format!("{context}-1-start"), &whole_page(&[]));
    }
    host.answer_fetch_default(profile, &captured_template(provider));
}

impl Device {
    /// `ah chat-history backfill` without `--json` (the text report).
    fn backfill_text(
        &self,
        log: &mut FailureLog,
        label: &str,
        host: &SyncHost,
        service: &str,
        profile: &str,
    ) -> Output {
        host.new_run();
        let mut command = self.command(&[
            "chat-history",
            "backfill",
            "--timeout",
            "30",
            "--request-spacing-ms",
            "0",
            "--service",
            service,
            "--browser-profile",
            profile,
        ]);
        command
            .env("AH_ELECTRON_PATH", &host.path)
            .env("WAYLAND_DISPLAY", "ah-test-wayland");
        let output = command.output().expect("spawn ah backfill");
        log.output(label, &output);
        output
    }

    /// Every row of every table except `skip`, each column `quote()`d.
    fn dump_except(&self, skip: &[&str]) -> Vec<String> {
        let tables: Vec<String> = self
            .rows(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
                 ORDER BY name",
            )
            .into_iter()
            .filter_map(|r| r.into_iter().next().flatten())
            .filter(|t| !skip.contains(&t.as_str()))
            .collect();
        let mut out = Vec::new();
        for table in tables {
            let columns: Vec<String> = self
                .rows(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .into_iter()
                .filter_map(|r| r.into_iter().next().flatten())
                .collect();
            let row = columns
                .iter()
                .map(|c| format!("quote(\"{c}\")"))
                .collect::<Vec<_>>()
                .join(" || '|' || ");
            out.push(format!("== {table}"));
            out.extend(
                self.rows(&format!("SELECT {row} AS r FROM {table} ORDER BY r"))
                    .into_iter()
                    .filter_map(|r| r.into_iter().next().flatten()),
            );
        }
        out
    }

    /// `(session id, updated_at, blind-index rows)` of `provider`'s sessions.
    fn session_facts(&self, provider: &str) -> Vec<Vec<Option<String>>> {
        self.rows(&format!(
            "SELECT session_id, updated_at, \
             (SELECT COUNT(*) FROM chat_blind_index b WHERE b.session_id = s.session_id) \
             FROM chat_sessions s WHERE provider = '{provider}' ORDER BY session_id"
        ))
    }

    fn column(&self, sql: &str) -> Vec<String> {
        self.rows(sql)
            .into_iter()
            .filter_map(|r| r.into_iter().next().flatten())
            .collect()
    }

    fn status_text(&self, log: &mut FailureLog, label: &str) -> String {
        let output = self.run(log, label, &["chat-history", "status"]);
        assert!(output.status.success(), "{label} failed (see the test log)");
        String::from_utf8(output.stdout).expect("UTF-8 status")
    }
}

/// Spec §9 test 19 (`specs/Chat-History-Sync-State.md` §4.1.2): a ChatGPT and
/// a Claude account listed under `O` with a user id, then reported as `N`
/// with the same id, are re-keyed, and the sweep goes on to list and read
/// under `N`. Session ids, blind-index rows and `updated_at` are unchanged,
/// the sealed payloads say `N` (`show`), envelopes open under `N`.
/// `backfill --json` reports `accountRekeyed` (ChatGPT) and the text output
/// its line (Claude). Another profile that listed `O` and records it in
/// `providerEmails` records `N`; one that records `O` but never listed under
/// it keeps `O`. `status` has no attention entry and names `O` nowhere but in
/// `accountRekeys`.
#[test]
fn e2e_sync_state_email_change_rekeys_chatgpt_and_claude_and_continues() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_email_change_rekeys_chatgpt_and_claude_and_continues",
    );
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for provider in ["chatgpt", "claude"] {
        let (main, other, keeps) = (
            format!("{provider}-main"),
            format!("{provider}-other"),
            format!("{provider}-keeps"),
        );
        for profile in [&main, &other, &keeps] {
            device.write_profile(profile, None);
        }
        device.set_recorded_emails(&keeps, None, Some(json!({ provider: AVERY })));
        let items = convs(&format!("{provider}-conv"), 3, base(), 20);
        for profile in [&main, &other] {
            identity_listing(
                &host,
                provider,
                profile,
                Some(AVERY),
                Some(AVERY_ID),
                &["default"],
                &items,
            );
            let swept = device.sweep(
                &mut log,
                &format!("{profile} as O"),
                &host,
                provider,
                profile,
                &[],
            );
            assert_eq!(swept["outcome"], "ok", "{swept}");
            assert_eq!(swept["accountRekeyed"], Value::Null, "{swept}");
        }
        let before = device.session_facts(provider);
        assert_eq!(before.len(), 3, "{before:?}");

        // The provider now reports N for the same user id, and one more
        // conversation.
        let mut renamed = items.clone();
        renamed.push(Conv::new(
            &format!("{provider}-conv-new"),
            base() + Duration::minutes(5),
        ));
        identity_listing(
            &host,
            provider,
            &main,
            Some(RENAMED),
            Some(AVERY_ID),
            &["default"],
            &renamed,
        );
        if provider == "chatgpt" {
            let swept = device.sweep(&mut log, "chatgpt as N", &host, provider, &main, &[]);
            assert_eq!(swept["outcome"], "ok", "{swept}");
            assert_eq!(swept["accountEmail"], RENAMED, "{swept}");
            assert_eq!(
                swept["accountRekeyed"],
                json!({
                    "from": AVERY, "to": RENAMED,
                    "sessionsMoved": 3, "conversationsMoved": 3, "sessionsMerged": 0,
                }),
                "{swept}"
            );
        } else {
            let output = device.backfill_text(&mut log, "claude as N", &host, provider, &main);
            assert!(
                output.status.success(),
                "claude as N failed (see the test log)"
            );
            let text = String::from_utf8(output.stdout).expect("UTF-8 report");
            let lines: Vec<&str> = text.lines().collect();
            let at = lines
                .iter()
                .position(|l| l.starts_with(&format!("  claude/{main}: ok ")))
                .unwrap_or_else(|| panic!("no sweep line:\n{text}"));
            assert_eq!(
                lines.get(at + 1).copied(),
                Some(
                    format!(
                        "    account email changed: {AVERY} -> {RENAMED}; moved 3 conversations"
                    )
                    .as_str()
                ),
                "{text}"
            );
        }
        // It went on under N: the new conversation, and only it, was read.
        assert_eq!(host.fetched_ids(), vec![format!("{provider}-conv-new")]);
        assert_eq!(
            device.column(&format!(
                "SELECT DISTINCT account_key FROM chat_sync_conversations WHERE provider = '{provider}'"
            )),
            vec![format!("email:{RENAMED}")]
        );
        assert_eq!(
            device.column(&format!(
                "SELECT DISTINCT account_key FROM chat_sync_listings WHERE provider = '{provider}'"
            )),
            vec![format!("email:{RENAMED}")]
        );
        assert_eq!(
            device.column(&format!(
                "SELECT account_key || '|' || provider_user_id FROM chat_sync_accounts WHERE provider = '{provider}'"
            )),
            vec![format!("email:{RENAMED}|{AVERY_ID}")]
        );
        assert_eq!(
            device.column(&format!(
                "SELECT account_key FROM chat_sync_account_throttle WHERE provider = '{provider}'"
            )),
            vec![format!("email:{RENAMED}")]
        );
        assert_eq!(
            device.column(&format!(
                "SELECT profile_name || '|' || last_account_email FROM chat_backfill_cursors \
                 WHERE provider = '{provider}' ORDER BY profile_name"
            )),
            vec![format!("{main}|{RENAMED}"), format!("{other}|{RENAMED}")]
        );
        assert_eq!(
            device.column(&format!(
                "SELECT DISTINCT account_email FROM chat_sessions WHERE provider = '{provider}'"
            )),
            vec![RENAMED.to_string()]
        );
        // Session ids, updated_at and blind-index rows of the moved sessions
        // are unchanged; the sealed payload says N.
        let after = device.session_facts(provider);
        for row in &before {
            assert!(after.contains(row), "{row:?} changed: {after:?}");
        }
        let first_id = format!("{provider}:{main}:{provider}-conv-0001");
        let shown = device.run_json(
            &mut log,
            "show",
            &["chat-history", "show", &first_id, "--json"],
        );
        assert_eq!(shown["accountEmail"], RENAMED, "{shown}");
        let title = block_on(async {
            let (_db, store) = device.open_store().await;
            store
                .sync_envelope_title(
                    provider,
                    &format!("email:{RENAMED}"),
                    &format!("{provider}-conv-0002"),
                )
                .await
                .expect("open the envelope")
        });
        assert_eq!(
            title.as_deref(),
            Some(format!("Invented {provider}-conv-0002").as_str())
        );
        // Profile metadata: tied profiles record N; one that never listed O keeps it.
        assert_eq!(device.metadata(&main)["providerEmails"][provider], RENAMED);
        assert_eq!(device.metadata(&other)["providerEmails"][provider], RENAMED);
        assert_eq!(device.metadata(&keeps)["providerEmails"][provider], AVERY);
    }

    let mut status = device.run_json(
        &mut log,
        "status --json",
        &["chat-history", "status", "--json"],
    );
    assert_eq!(
        status["attention"],
        json!([]),
        "a re-key needs nothing from the user"
    );
    let rekeys = status["accountRekeys"].as_array().cloned().unwrap_or_default();
    assert_eq!(rekeys.len(), 2, "{status}");
    for rekey in &rekeys {
        assert_eq!(
            (rekey["from"].as_str(), rekey["to"].as_str()),
            (Some(AVERY), Some(RENAMED))
        );
    }
    status.as_object_mut().expect("object").remove("accountRekeys");
    assert!(!status.to_string().contains(AVERY), "O is named: {status}");
    let text = device.status_text(&mut log, "status");
    assert!(!text.contains(AVERY), "O is named:\n{text}");
    assert!(!text.contains("Needs attention"), "{text}");
}

/// Spec §9 test 20: `N` already holds rows for two of `O`'s conversations:
/// `conv-a` with a session under each email (and an email-less session an
/// older release left), and `conv-b` with a session only under `O` (its `N`
/// row failed to read). The re-key leaves one session per conversation by
/// the §6.3 precedence, the email-less one merged in, aliases one hop and the
/// FTS snapshot cleared. `O`'s listing rows move onto the `N` rows (for one
/// profile and context the later `last_listed_at` is kept), and the account
/// and throttle rows combine by §4.1.2 steps 3 and 4: the earlier watermark,
/// the later throttle window. That window is open, so the sweep stops after
/// the re-key (`throttled`), still reporting `accountRekeyed`.
#[test]
fn e2e_sync_state_email_change_rekey_merges_collisions() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_email_change_rekey_merges_collisions");
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for profile in ["old", "new"] {
        device.write_profile(profile, None);
    }
    let all = convs("conv", 3, base(), 20);
    let (conv_a, conv_b) = ("conv-0001", "conv-0002");
    let old_key = format!("email:{AVERY}");
    let new_key = format!("email:{RENAMED}");

    // 1. `new` lists conv-a and conv-b as N (no user id); conv-b's read fails.
    identity_listing(
        &host,
        "chatgpt",
        "new",
        Some(RENAMED),
        None,
        &["default"],
        &all[..2],
    );
    host.answer_fetch("new", conv_b, &failure_answer(conv_b, 404, "not-found"));
    device.sweep(&mut log, "new as N", &host, "chatgpt", "new", &[]);
    // 2. `old` lists all three as O with the user id, and reads them.
    identity_listing(
        &host,
        "chatgpt",
        "old",
        Some(AVERY),
        Some(AVERY_ID),
        &["default"],
        &all,
    );
    let swept = device.sweep(&mut log, "old as O", &host, "chatgpt", "old", &[]);
    assert_eq!(swept["outcome"], "ok", "{swept}");
    // 3. `new` lists conv-a and conv-b as O too (no read), later than in 1.
    std::thread::sleep(std::time::Duration::from_millis(20));
    identity_listing(
        &host,
        "chatgpt",
        "new",
        Some(AVERY),
        Some(AVERY_ID),
        &["default"],
        &all[..2],
    );
    device.sweep(
        &mut log,
        "new as O",
        &host,
        "chatgpt",
        "new",
        &["--limit", "0"],
    );
    // 4. An email-less session of conv-a, as an older release stored it.
    block_on(async {
        let (db, store) = device.open_store().await;
        let mut legacy = previous_release_session(
            &format!("chatgpt:legacy:{conv_a}"),
            "legacy",
            conv_a,
            None,
            "2026-10-01T09:00:00.000Z",
            false,
            "an older answer",
        );
        legacy.provider_conversation_id = Some("staging-legacy".to_string());
        store.upsert_session(&legacy).await.expect("write the email-less session");
        db.pool().close().await;
    });
    device.exec(&format!(
        "UPDATE chat_sessions SET provider_conversation_id = '{conv_a}' WHERE session_id = 'chatgpt:legacy:{conv_a}'; \
         DELETE FROM chat_sync_conversations WHERE provider_conversation_id = 'staging-legacy';"
    ));
    // 5. Throttle rows: O's window is open, N's closed but updated later.
    let open_until =
        (Utc::now() + Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    device.exec(&format!(
        "UPDATE chat_sync_account_throttle SET throttled_until = '{open_until}', deferred_count = 4, \
         updated_at = '2026-10-01T00:00:00.000Z' WHERE account_key = '{old_key}'; \
         UPDATE chat_sync_account_throttle SET throttled_until = '2026-09-01T00:00:00Z', deferred_count = 2, \
         updated_at = '2026-10-02T00:00:00.000Z' WHERE account_key = '{new_key}'; \
         INSERT INTO chat_fts_snapshots (snapshot_id, covered_up_to_updated_at, session_count, \
         encrypted_snapshot_blob, created_at) VALUES ('sentinel', '2026-10-01T00:00:00.000Z', 1, X'00', \
         '2026-10-01T00:00:00.000Z');"
    ));
    assert_eq!(
        device.column("SELECT COUNT(*) FROM chat_sessions"),
        vec!["5".to_string()]
    );
    let listed_at = |key: &str, profile: &str, id: &str| {
        device.scalar(&format!(
            "SELECT last_listed_at FROM chat_sync_listings WHERE account_key = '{key}' \
             AND profile_name = '{profile}' AND provider_conversation_id = '{id}'"
        ))
    };
    let new_listed_under_o = listed_at(&old_key, "new", conv_a).expect("new listed conv-a as O");
    assert!(
        listed_at(&new_key, "new", conv_a).expect("new listed conv-a as N") < new_listed_under_o
    );
    let old_listed = listed_at(&old_key, "old", conv_a).expect("old listed conv-a");
    let watermark = |key: &str| {
        device.scalar(&format!(
            "SELECT watermark FROM chat_sync_accounts WHERE account_key = '{key}'"
        ))
    };
    let earlier = [watermark(&old_key), watermark(&new_key)].into_iter().flatten().min();

    // 6. `old`'s session now reports N; its recorded email was cleared, so the
    // sweep does not start from O's open window.
    device.set_recorded_emails("old", None, None);
    identity_listing(
        &host,
        "chatgpt",
        "old",
        Some(RENAMED),
        Some(AVERY_ID),
        &["default"],
        &all,
    );
    let swept = device.sweep(&mut log, "old as N", &host, "chatgpt", "old", &[]);
    assert_eq!(
        swept["outcome"], "throttled",
        "N's combined window is open: {swept}"
    );
    assert_eq!(
        swept["accountRekeyed"],
        json!({
            "from": AVERY, "to": RENAMED,
            "sessionsMoved": 3, "conversationsMoved": 3, "sessionsMerged": 2,
        }),
        "{swept}"
    );

    // One session per conversation; conv-a's winner by §6.3 (both captured:
    // the newer `updated_at`, `old`'s later read), the email-less one merged in.
    assert_eq!(
        device.column(
            "SELECT session_id || '|' || account_email FROM chat_sessions ORDER BY session_id"
        ),
        vec![
            format!("chatgpt:old:{conv_a}|{RENAMED}"),
            format!("chatgpt:old:{conv_b}|{RENAMED}"),
            format!("chatgpt:old:conv-0003|{RENAMED}"),
        ]
    );
    assert_eq!(
        device.column("SELECT old_session_id || '>' || session_id FROM chat_session_aliases ORDER BY old_session_id"),
        vec![
            format!("chatgpt:legacy:{conv_a}>chatgpt:old:{conv_a}"),
            format!("chatgpt:new:{conv_a}>chatgpt:old:{conv_a}"),
        ]
    );
    assert_eq!(
        device.column(
            "SELECT COUNT(*) FROM chat_session_aliases a WHERE a.old_session_id IN (SELECT session_id FROM chat_sessions) \
             OR a.session_id NOT IN (SELECT session_id FROM chat_sessions)"
        ),
        vec!["0".to_string()],
        "aliases stay one hop and never shadow a row"
    );
    assert!(
        device
            .column("SELECT snapshot_id FROM chat_fts_snapshots")
            .iter()
            .all(|s| s != "sentinel"),
        "the FTS snapshot was cleared"
    );
    // Sync rows: all under N; conv-a links the winner, conv-b took O's session.
    assert_eq!(
        device.column(
            "SELECT account_key || '|' || provider_conversation_id || '|' || COALESCE(session_id, '-') \
             FROM chat_sync_conversations ORDER BY provider_conversation_id"
        ),
        vec![
            format!("{new_key}|{conv_a}|chatgpt:old:{conv_a}"),
            format!("{new_key}|{conv_b}|chatgpt:old:{conv_b}"),
            format!("{new_key}|conv-0003|chatgpt:old:conv-0003"),
        ]
    );
    // O's listing rows moved onto N's; for (new, default) the later one.
    assert_eq!(
        device.column(&format!(
            "SELECT COUNT(*) FROM chat_sync_listings WHERE account_key = '{old_key}'"
        )),
        vec!["0".to_string()]
    );
    assert_eq!(listed_at(&new_key, "new", conv_a), Some(new_listed_under_o));
    assert_eq!(listed_at(&new_key, "old", conv_a), Some(old_listed));
    assert!(listed_at(&new_key, "old", conv_b).is_some());
    // Account and throttle rows combined.
    assert_eq!(
        device.column("SELECT account_key || '|' || provider_user_id FROM chat_sync_accounts"),
        vec![format!("{new_key}|{AVERY_ID}")]
    );
    assert_eq!(watermark(&new_key), earlier);
    assert_eq!(
        device.column(
            "SELECT account_key || '|' || throttled_until || '|' || deferred_count || '|' || updated_at \
             FROM chat_sync_account_throttle"
        ),
        vec![format!("{new_key}|{open_until}|4|2026-10-02T00:00:00.000Z")]
    );
    assert_eq!(
        device.column("SELECT COUNT(*) FROM chat_account_rekeys"),
        vec!["1".to_string()]
    );
}

/// Spec §9 test 21: an ambiguous match does not re-key. Three stores: the
/// user id recorded under two keys; `O` recorded for a second user id; `N`
/// recorded for another user id. Each sweep ends `account-email-changed`,
/// its message names the failed condition, the profile's outcome (§7.1) is
/// the only change to the store (the FTS snapshot every backfill run
/// rebuilds aside), and `status` shows kind 1 with its new remedy.
///
/// The first store's state (one user id under two keys) is set with SQL: no
/// release in this tree writes it (each stops or re-keys first), but a store
/// may hold it, and the re-key must refuse it.
#[test]
fn e2e_sync_state_ambiguous_user_id_does_not_rekey() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_ambiguous_user_id_does_not_rekey");
    let items = convs("conv-amb", 2, base(), 20);
    let cases: [(&str, &str); 3] = [
        ("two-keys", "recorded under more than one email"),
        (
            "old-key-shared",
            "is also recorded for another provider user id",
        ),
        (
            "new-key-taken",
            "the new email is already recorded for another provider user id",
        ),
    ];
    for (case, condition) in cases {
        let device = Device::new();
        let host = SyncHost::new(device.root.path());
        device.write_profile("main", None);
        identity_listing(
            &host,
            "chatgpt",
            "main",
            Some(AVERY),
            Some(AVERY_ID),
            &["default"],
            &items,
        );
        device.sweep(
            &mut log,
            &format!("{case}: main as O"),
            &host,
            "chatgpt",
            "main",
            &[],
        );
        match case {
            "two-keys" => device.exec(&format!(
                "INSERT INTO chat_sync_accounts (provider, account_key, account_context, provider_user_id) \
                 VALUES ('chatgpt', 'email:{BLAKE}', 'default', '{AVERY_ID}')"
            )),
            "old-key-shared" => {
                // Another account listed under O in another context.
                device.write_profile("shared", None);
                let mut theirs = convs("conv-shared", 1, base(), 20);
                theirs[0].context = "acct-other".to_string();
                identity_listing(&host, "chatgpt", "shared", Some(AVERY), Some("user-invented-other"), &["acct-other"], &theirs);
                device.sweep(&mut log, "shared as O", &host, "chatgpt", "shared", &[]);
            }
            _ => {
                device.write_profile("taken", None);
                identity_listing(&host, "chatgpt", "taken", Some(RENAMED), Some("user-invented-other"), &["default"], &convs("conv-taken", 1, base(), 20));
                device.sweep(&mut log, "taken as N", &host, "chatgpt", "taken", &[]);
            }
        }
        let skip = ["chat_backfill_cursors", "chat_fts_snapshots"];
        let before = device.dump_except(&skip);
        let cursors_before = device.rows(
            "SELECT * FROM chat_backfill_cursors WHERE profile_name <> 'main' ORDER BY provider, profile_name",
        );
        identity_listing(
            &host,
            "chatgpt",
            "main",
            Some(RENAMED),
            Some(AVERY_ID),
            &["default"],
            &items,
        );
        let output = device.backfill(
            &mut log,
            &format!("{case}: main as N"),
            &host,
            "chatgpt",
            "main",
            &[],
        );
        assert!(
            !output.status.success(),
            "{case}: the sweep fails (see the test log)"
        );
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
        let swept = &report["sweeps"][0];
        assert_eq!(swept["reason"], "account-email-changed", "{case}: {report}");
        assert_eq!(swept["accountRekeyed"], Value::Null, "{case}: {report}");
        let message = swept["error"].as_str().unwrap_or_default();
        assert!(message.contains(condition), "{case}: {message}");
        assert!(!message.contains("question 5"), "{case}: {message}");
        assert!(host.fetched_ids().is_empty(), "{case}: nothing is read");
        assert_eq!(
            device.dump_except(&skip),
            before,
            "{case}: the store changed"
        );
        assert_eq!(
            device.rows("SELECT * FROM chat_backfill_cursors WHERE profile_name <> 'main' ORDER BY provider, profile_name"),
            cursors_before,
            "{case}: another profile's outcome changed"
        );
        assert_eq!(
            device
                .scalar("SELECT last_reason FROM chat_backfill_cursors WHERE profile_name = 'main'")
                .as_deref(),
            Some("account-email-changed"),
            "{case}"
        );
        let text = device.status_text(&mut log, &format!("{case}: status"));
        assert!(
            text.contains(&format!(
                "ChatGPT account {AVERY} now reports the email {RENAMED} (main); nothing is synced for it\n     \
                 It could not be moved to {RENAMED} automatically: the store's records of this account are \
                 ambiguous; see ah chat-history status --details\n"
            )),
            "{case}:\n{text}"
        );
    }
}

/// Spec §9 test 22: Gemini and Grok report no user id, so a login label that
/// changes from `O` to `N` makes `N` a new account: no re-key, no
/// `account-email-changed`, no `chat_account_rekeys` row, and `O`'s rows are
/// unchanged.
#[test]
fn e2e_sync_state_gemini_and_grok_email_change_is_a_new_account() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_sync_state_gemini_and_grok_email_change_is_a_new_account",
    );
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for provider in ["gemini", "grok"] {
        let profile = format!("{provider}-label");
        device.write_profile(&profile, None);
        identity_listing(
            &host,
            provider,
            &profile,
            Some(AVERY),
            None,
            &["default"],
            &convs(&format!("{provider}-old"), 2, base(), 20),
        );
        device.sweep(
            &mut log,
            &format!("{provider} as O"),
            &host,
            provider,
            &profile,
            &[],
        );
        let old_rows = |device: &Device| {
            let mut out = Vec::new();
            for table in [
                "chat_sync_conversations",
                "chat_sync_listings",
                "chat_sync_accounts",
            ] {
                out.extend(device.rows(&format!(
                    "SELECT * FROM {table} WHERE provider = '{provider}' AND account_key = 'email:{AVERY}' \
                     ORDER BY 1, 2, 3"
                )));
            }
            out.extend(device.rows(&format!(
                "SELECT session_id, account_email, hex(content_hash) FROM chat_sessions \
                 WHERE provider = '{provider}' AND account_email = '{AVERY}' ORDER BY session_id"
            )));
            out
        };
        let before = old_rows(&device);
        // The new account's own conversations (§4.1.2 "Gemini and Grok").
        identity_listing(
            &host,
            provider,
            &profile,
            Some(RENAMED),
            None,
            &["default"],
            &convs(&format!("{provider}-new"), 2, base(), 20),
        );
        let swept = device.sweep(
            &mut log,
            &format!("{provider} as N"),
            &host,
            provider,
            &profile,
            &[],
        );
        assert_eq!(swept["outcome"], "ok", "{swept}");
        assert_eq!(swept["reason"], Value::Null, "{swept}");
        assert_eq!(swept["accountRekeyed"], Value::Null, "{swept}");
        assert_eq!(old_rows(&device), before, "{provider}: O's rows changed");
        assert_eq!(
            device.column(&format!(
                "SELECT COUNT(*) FROM chat_sync_conversations WHERE provider = '{provider}' AND account_key = 'email:{RENAMED}'"
            )),
            vec!["2".to_string()]
        );
        assert_eq!(
            device.metadata(&profile)["providerEmails"][provider],
            RENAMED
        );
    }
    assert_eq!(
        device.column("SELECT COUNT(*) FROM chat_account_rekeys"),
        vec!["0".to_string()]
    );
}

/// Spec §9 test 23: a store write refused by a trigger during the re-key
/// rolls all of it back (`store-error`), and the next sweep re-keys
/// completely; a sweep after a re-key changes nothing and writes no second
/// record; two sweeps of the account through two profiles, the second
/// started while the first holds the write lock, re-key once.
///
/// The write lock is held by the test itself (`BEGIN IMMEDIATE` on its own
/// connection) while both sweeps are between their first listing request
/// and the re-key; the stand-in host's gate holds both first answers until
/// the lock is taken.
#[test]
fn e2e_sync_state_rekey_is_atomic_and_idempotent() {
    let mut log = FailureLog::new(SUITE, "e2e_sync_state_rekey_is_atomic_and_idempotent");
    let items = convs("conv-at", 3, base(), 20);

    // A refused write rolls the whole re-key back.
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    device.write_profile("main", None);
    identity_listing(
        &host,
        "chatgpt",
        "main",
        Some(AVERY),
        Some(AVERY_ID),
        &["default"],
        &items,
    );
    device.sweep(&mut log, "main as O", &host, "chatgpt", "main", &[]);
    device.exec(
        "CREATE TRIGGER invented_refusal BEFORE INSERT ON chat_account_rekeys \
         BEGIN SELECT RAISE(ABORT, 'invented store refusal'); END;",
    );
    let skip = ["chat_backfill_cursors", "chat_fts_snapshots"];
    let before = device.dump_except(&skip);
    identity_listing(
        &host,
        "chatgpt",
        "main",
        Some(RENAMED),
        Some(AVERY_ID),
        &["default"],
        &items,
    );
    let output = device.backfill(&mut log, "refused re-key", &host, "chatgpt", "main", &[]);
    assert!(
        !output.status.success(),
        "a refused re-key fails the sweep (see the test log)"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    assert_eq!(report["sweeps"][0]["reason"], "store-error", "{report}");
    assert_eq!(
        device.dump_except(&skip),
        before,
        "the re-key was rolled back"
    );
    device.exec("DROP TRIGGER invented_refusal;");
    let swept = device.sweep(&mut log, "re-key", &host, "chatgpt", "main", &[]);
    assert_eq!(swept["accountRekeyed"]["sessionsMoved"], 3, "{swept}");
    assert_eq!(swept["accountRekeyed"]["conversationsMoved"], 3, "{swept}");
    assert_eq!(
        device.column("SELECT DISTINCT account_email FROM chat_sessions"),
        vec![RENAMED.to_string()]
    );
    let keys_sql = "SELECT 'c|' || account_key || '|' || provider_conversation_id || '|' || COALESCE(session_id, '-') \
                    FROM chat_sync_conversations UNION ALL SELECT 'a|' || account_key || '|' || account_context \
                    FROM chat_sync_accounts UNION ALL SELECT 's|' || session_id || '|' || account_email \
                    FROM chat_sessions ORDER BY 1";
    let rekeyed = device.column(keys_sql);
    let again = device.sweep(&mut log, "after the re-key", &host, "chatgpt", "main", &[]);
    assert_eq!(again["accountRekeyed"], Value::Null, "{again}");
    assert_eq!(
        device.column(keys_sql),
        rekeyed,
        "a second sweep moves nothing"
    );
    assert_eq!(
        device.column("SELECT COUNT(*) FROM chat_account_rekeys"),
        vec!["1".to_string()]
    );

    // Two profiles of the account, both past their first listing request
    // while the test holds the write lock: one re-keys, the other finds it
    // done and goes on.
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for profile in ["p1", "p2"] {
        device.write_profile(profile, None);
        identity_listing(
            &host,
            "chatgpt",
            profile,
            Some(AVERY),
            Some(AVERY_ID),
            &["default"],
            &items,
        );
        device.sweep(
            &mut log,
            &format!("{profile} as O"),
            &host,
            "chatgpt",
            profile,
            &[],
        );
        identity_listing(
            &host,
            "chatgpt",
            profile,
            Some(RENAMED),
            Some(AVERY_ID),
            &["default"],
            &items,
        );
        host.close_gate(profile);
    }
    host.new_run();
    let spawn = |profile: &str| {
        let mut command = device.command(&[
            "chat-history",
            "backfill",
            "--timeout",
            "120",
            "--request-spacing-ms",
            "0",
            "--service",
            "chatgpt",
            "--browser-profile",
            profile,
            "--json",
        ]);
        command
            .env("AH_ELECTRON_PATH", &host.path)
            .env("WAYLAND_DISPLAY", "ah-test-wayland")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command.spawn().expect("spawn ah backfill")
    };
    let children = [spawn("p1"), spawn("p2")];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while host.list_requests().len() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "both sweeps request their first page"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let lock = rusqlite::Connection::open(device.db_path()).expect("open the store");
    lock.execute_batch("BEGIN IMMEDIATE;").expect("take the write lock");
    host.open_gate("p1");
    host.open_gate("p2");
    // Both sweeps now check the change (a read) and wait for the lock.
    std::thread::sleep(std::time::Duration::from_secs(2));
    lock.execute_batch("COMMIT;").expect("release the write lock");
    let mut rekeyed = 0;
    for (profile, child) in ["p1", "p2"].iter().zip(children) {
        let output = child.wait_with_output().expect("wait for ah backfill");
        log.output(&format!("concurrent {profile}"), &output);
        assert!(
            output.status.success(),
            "{profile} failed (see the test log)"
        );
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
        let swept = &report["sweeps"][0];
        assert_eq!(swept["outcome"], "ok", "{profile}: {report}");
        assert_eq!(swept["accountEmail"], RENAMED, "{profile}: {report}");
        if !swept["accountRekeyed"].is_null() {
            rekeyed += 1;
        }
    }
    assert_eq!(rekeyed, 1, "exactly one sweep re-keyed");
    assert_eq!(
        device.column("SELECT COUNT(*) FROM chat_account_rekeys"),
        vec!["1".to_string()]
    );
    assert_eq!(
        device.column("SELECT DISTINCT account_key FROM chat_sync_conversations"),
        vec![format!("email:{RENAMED}")]
    );
}
