// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR7 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! `ah chat-history status` says whether history is syncing and what needs
//! attention (`specs/CLI/chat-history.md` § "ah chat-history status",
//! `specs/Chat-History-Sync-State.md` §7.1).
//!
//! Every test drives the real `ah` binary against the real chat history
//! store (`daemon.sqlite`, sealed under a pre-provisioned key) and real
//! profile directories. The store is filled the way a device's store is: by
//! backfill sweeps through the scripted automation host of
//! `common/sync_host.rs` (the one stand-in; that file says why it is needed),
//! plus three kinds of rows only an older release or a long history can
//! leave, written directly and each said where it is written:
//!
//! - sessions an older release stored (two emails for one conversation, an
//!   account no backfill confirms), written through the `ah-local-db`
//!   library with the HBR6 tables then dropped, as the HBR6 tests do;
//! - a pre-HBR6 cursor row (`backfill_complete` 1, `consecutive_failures` 1,
//!   a raw `last_error`), written with SQL, since no code in this tree
//!   writes those columns any more;
//! - two sync rows parked `unreadable`, set with SQL in place of five failed
//!   reads with their backoff (the HBR6 tests cover that transition).
//!
//! The fixture mirrors the operator's report: seven ChatGPT profiles signed
//! out, four Claude profiles whose browser could not start, an old cursor
//! with `complete=true` and `failures=1`, rows no listing has named, a
//! conversation under two emails. Times are compared in UTC (`TZ=UTC`).
//! Fixtures use invented identities only (`example.test`, `example.org`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSourceCapture, ChatSurface,
    ChatTurn, EncryptedChatHistoryStore, SymmetricKey, UpsertChatSessionRequest,
};
use ah_local_db::{Database, PoolConfig};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/sync_host.rs"]
mod sync_host;
use sync_host::{Conv, SyncHost, thread_answer, whole_page};

const SUITE: &str = "chat-history-status";
const AVERY: &str = "avery@example.test";
const CASEY: &str = "casey@example.test";
const BLEE: &str = "b.lee@example.org";
const KEY: [u8; 32] = [7u8; 32];

struct Device {
    root: TempDir,
}

impl Device {
    fn new() -> Self {
        let device = Self {
            root: TempDir::new().expect("device tempdir"),
        };
        std::fs::create_dir_all(device.home()).expect("mkdir home");
        std::fs::create_dir_all(device.profiles_dir()).expect("mkdir profiles");
        std::fs::create_dir_all(device.root.path().join("run")).expect("mkdir run");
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

    fn status_text(&self, log: &mut FailureLog, label: &str, extra: &[&str]) -> String {
        let mut args = vec!["chat-history", "status"];
        args.extend_from_slice(extra);
        let output = self.run(log, label, &args);
        assert!(output.status.success(), "{label} failed (see the test log)");
        String::from_utf8(output.stdout).expect("UTF-8 status")
    }

    fn status_json(&self, log: &mut FailureLog) -> Value {
        let output = self.run(log, "status --json", &["chat-history", "status", "--json"]);
        assert!(
            output.status.success(),
            "status --json failed (see the test log)"
        );
        serde_json::from_slice(&output.stdout).expect("status JSON")
    }

    /// A managed profile; `metadata` is merged into its `metadata.json`.
    fn write_profile(&self, name: &str, metadata: Value) {
        let dir = self.profiles_dir().join(name);
        std::fs::create_dir_all(dir.join("browsers/chromium/Default")).expect("mkdir profile");
        let now = Utc::now();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: name.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["hbr7-test".to_string()],
            ..Default::default()
        }
        .write_to(dir.join("metadata.json"))
        .expect("write metadata");
        let path = dir.join("metadata.json");
        let mut value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        if let (Some(obj), Some(extra)) = (value.as_object_mut(), metadata.as_object()) {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
        std::fs::write(&path, value.to_string()).expect("write metadata");
    }

    /// One `ah chat-history backfill` run through the stand-in host.
    fn backfill(
        &self,
        log: &mut FailureLog,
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
            "--json",
        ]);
        command
            .env("AH_ELECTRON_PATH", &host.path)
            .env("WAYLAND_DISPLAY", "ah-test-wayland");
        let output = command.output().expect("spawn ah backfill");
        log.output(&format!("backfill {service} {profile}"), &output);
        output
    }

    fn exec(&self, sql: &str) {
        rusqlite::Connection::open(self.db_path())
            .expect("open the store for writing")
            .execute_batch(sql)
            .expect("alter the store");
    }

    fn scalar(&self, sql: &str) -> Option<String> {
        let db = rusqlite::Connection::open(self.db_path()).expect("open the store");
        db.query_row(sql, [], |row| row.get::<_, Option<String>>(0)).expect("query")
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(future)
}

fn at(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw).expect("time").with_timezone(&Utc)
}

/// A session as an older release stored it.
fn older_session(
    provider: &str,
    profile: &str,
    conversation: &str,
    email: &str,
) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    extra_metadata.insert("account_email".to_string(), email.to_string());
    let turn = |i: u32, role, content: String| ChatTurn {
        turn_index: i,
        role,
        content,
        created_at: None,
        model: None,
        citations: Vec::new(),
    };
    UpsertChatSessionRequest {
        session_id: format!("{provider}:{profile}:{conversation}"),
        provider: provider.to_string(),
        profile_name: profile.to_string(),
        provider_conversation_id: Some(conversation.to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-10-01T08:00:00.000Z".to_string(),
        updated_at: "2026-10-01T09:00:00.000Z".to_string(),
        payload: ChatConversationPayload {
            title: format!("Invented {conversation}"),
            provider_url: None,
            model: None,
            turns: vec![
                turn(0, ChatRole::User, format!("question about {conversation}")),
                turn(1, ChatRole::Assistant, "an invented answer".to_string()),
            ],
            extra_metadata,
        },
        source: Some(ChatSourceCapture {
            provider: provider.to_string(),
            schema: format!("{provider}.invented-capture/v1"),
            captured_at: "2026-10-01T09:00:00.000Z".to_string(),
            body: "{}".to_string(),
        }),
    }
}

/// Write `sessions` as an older release left them (see the module docs).
fn write_older_release_store(device: &Device, sessions: &[UpsertChatSessionRequest]) {
    block_on(async {
        let db = Database::open_sqlite_path(&device.db_path(), &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .expect("open the store");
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
            session.provider_conversation_id.as_deref().expect("id"),
            session.session_id
        ));
    }
    device.exec(
        "DROP TABLE chat_sync_listings; DROP TABLE chat_sync_conversations; \
         DROP TABLE chat_sync_accounts; DROP TABLE chat_sync_account_throttle; \
         DROP TABLE chat_session_aliases;",
    );
}

/// `profile` lists `ids` (one page) as `email`, and every read is captured.
fn listing(host: &SyncHost, provider: &str, profile: &str, email: &str, ids: &[&str]) {
    host.clear_listing(profile);
    let newest = at("2026-10-15T12:00:00Z");
    let convs: Vec<Conv> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| Conv::new(id, newest - chrono::Duration::minutes(20 * i as i64)))
        .collect();
    let mut first = whole_page(&convs);
    first["accountEmail"] = json!(email);
    first["contexts"] = json!(["default"]);
    host.answer_list(profile, "first", &first);
    host.answer_list(profile, "default-0-start", &whole_page(&convs));
    host.answer_list(profile, "default-1-start", &whole_page(&[]));
    host.answer_fetch_default(
        profile,
        &thread_answer(provider, "__ID__", "an answer", true),
    );
}

fn this_host() -> String {
    gethostname::gethostname().to_string_lossy().trim().to_string()
}

const SIGNED_OUT: &str = "Not authenticated with the provider. Run 'ah desktop login-session \
     --service chatgpt' to sign in. (url=https://chatgpt.com/auth/login, status=not_authenticated)";

/// The operator's fixture (module docs). Returns the device; the profile
/// `profile-1`'s ChatGPT sweep is left to the caller when `sweep_profile_1`
/// is false, so a test can look at the legacy cursor before it.
fn fixture(log: &mut FailureLog, sweep_profile_1: bool) -> (Device, SyncHost) {
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    let avery_for = |providers: &[&str]| {
        let map: serde_json::Map<String, Value> =
            providers.iter().map(|p| (p.to_string(), json!(AVERY))).collect();
        json!({ "providerEmails": map })
    };

    write_older_release_store(
        &device,
        &[
            older_session("chatgpt", "profile-1", "conv-shared", AVERY),
            older_session("chatgpt", "profile-c", "conv-shared", CASEY),
            older_session("chatgpt", "profile-5", "conv-b1", BLEE),
            older_session("claude", "profile-5", "conv-b2", BLEE),
        ],
    );
    // Opening the store (the first backfill below does) re-creates the sync
    // tables and seeds rows no listing has named. The pre-HBR6 cursor of
    // profile-1: a tail reached once, then a failure, both frozen since.
    device.exec(
        "INSERT INTO chat_backfill_cursors (provider, profile_name, backfill_complete, \
         consecutive_failures, last_error, last_sync_started_at, last_outcome) VALUES \
         ('chatgpt', 'profile-1', 1, 1, 'Not authenticated with chatgpt. Run ''ah desktop \
         login-session --service chatgpt'' to sign in. (url=https://chatgpt.com/, status=unknown)', \
         '2026-10-10T08:00:00Z', 'not-authenticated')",
    );

    // ChatGPT: two accounts signed in, seven profiles signed out, one whose
    // session names no account, one signed out and then without cookies.
    device.write_profile("profile-1", avery_for(&["chatgpt", "claude", "gemini"]));
    device.write_profile("profile-c", json!({}));
    listing(
        &host,
        "chatgpt",
        "profile-c",
        CASEY,
        &["conv-shared", "conv-c1"],
    );
    assert!(device.backfill(log, &host, "chatgpt", "profile-c").status.success());
    listing(
        &host,
        "chatgpt",
        "profile-1",
        AVERY,
        &["conv-shared", "conv-a1"],
    );
    if sweep_profile_1 {
        assert!(device.backfill(log, &host, "chatgpt", "profile-1").status.success());
    }
    let recorded = ["profile-3", "profile-4", "profile-12", "profile-15"];
    for name in recorded
        .into_iter()
        .chain(["profile-8", "profile-9", "profile-11", "profile-10"])
    {
        let meta = if recorded.contains(&name) {
            avery_for(&["chatgpt"])
        } else {
            json!({})
        };
        device.write_profile(name, meta);
        host.fail_profile(name, &json!({ "code": -32003, "message": SIGNED_OUT }));
        let output = device.backfill(log, &host, "chatgpt", name);
        assert!(!output.status.success(), "{name} is signed out");
    }
    // A multi-sweep run of a profile with no cookies: `no-cookies`.
    host.heal_profile("profile-10");
    assert!(device.backfill(log, &host, "chatgpt,claude", "profile-10").status.success());
    device.write_profile(
        "profile-u",
        json!({ "email": AVERY, "providerEmails": { "claude": AVERY } }),
    );
    let mut anonymous = whole_page(&[Conv::new("conv-anon", at("2026-10-15T12:00:00Z"))]);
    anonymous["contexts"] = json!(["default"]);
    host.answer_list("profile-u", "first", &anonymous);
    assert!(!device.backfill(log, &host, "chatgpt", "profile-u").status.success());

    // Claude: one account signed in (two of its conversations unreadable),
    // four profiles whose browser could not start, one signed out whose
    // cookies came from a browser on this device.
    listing(
        &host,
        "claude",
        "profile-1",
        AVERY,
        &["conv-u1", "conv-u2", "conv-k1"],
    );
    assert!(device.backfill(log, &host, "claude", "profile-1").status.success());
    device.exec(
        "UPDATE chat_sync_conversations SET body_state = 'unreadable', attempts = 5 \
         WHERE provider = 'claude' AND provider_conversation_id IN ('conv-u1', 'conv-u2')",
    );
    for name in ["profile-2", "profile-6", "default", "profile-7"] {
        let meta = if ["profile-2", "profile-6"].contains(&name) {
            avery_for(&["claude"])
        } else {
            json!({})
        };
        device.write_profile(name, meta);
        host.fail_profile(
            name,
            &json!({
                "code": -32006,
                "message": "Not authenticated; the claude browser could not be started (url=https://claude.ai/)",
                "data": { "stage": "launch", "timeoutMs": 30_000, "provider": "claude" },
            }),
        );
        assert!(!device.backfill(log, &host, "claude", name).status.success());
    }
    device.write_profile(
        "claude-minted",
        json!({
            "providerEmails": { "claude": AVERY },
            "sourceBrowserProfile": {
                "browserId": "Google Chrome",
                "displayName": "Personal",
                "profileDir": "/invented/google-chrome/Personal",
                "browserFamily": "chromium",
                "device": this_host(),
            },
        }),
    );
    host.fail_profile(
        "claude-minted",
        &json!({ "code": -32003, "message": SIGNED_OUT.replace("chatgpt", "claude") }),
    );
    assert!(!device.backfill(log, &host, "claude", "claude-minted").status.success());

    // Gemini: the account is rate-limited for two hours.
    let mut throttled = whole_page(&[
        Conv::new("gem-1", at("2026-10-15T12:00:00Z")),
        Conv::new("gem-2", at("2026-10-15T11:00:00Z")),
    ]);
    throttled["accountEmail"] = json!(AVERY);
    throttled["end"] = json!(false);
    throttled["throttleStop"] = json!({ "status": 429, "retryAfterSecs": 7200 });
    host.answer_list("profile-1", "first", &throttled);
    assert!(device.backfill(log, &host, "gemini", "profile-1").status.success());
    // Restore profile-1's ChatGPT listing for a caller that sweeps it later.
    listing(
        &host,
        "chatgpt",
        "profile-1",
        AVERY,
        &["conv-shared", "conv-a1"],
    );
    (device, host)
}

fn numbered(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.starts_with("Needs attention ("))
        .expect("a Needs attention section");
    lines[start + 1..]
        .iter()
        .take_while(|l| l.starts_with("  "))
        .map(|l| l.to_string())
        .collect()
}

/// The default output of the operator's fixture: each problem once, in the
/// table's order, grouped by remedy, with `--profile` in every sign-in
/// remedy, and no raw error, URL or RPC code.
#[test]
fn e2e_status_summary_groups_attention_by_remedy() {
    let mut log = FailureLog::new(SUITE, "e2e_status_summary_groups_attention_by_remedy");
    let (device, _host) = fixture(&mut log, true);
    let text = device.status_text(&mut log, "status", &[]);
    log.note(&format!("status output:\n{text}"));

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0], "Chat history: 9 conversations from 5 accounts",
        "{text}"
    );
    assert!(lines[1].starts_with("Last successful sync: "), "{text}");
    assert!(lines[1].ends_with("(Claude, avery@example.test)"), "{text}");
    assert_eq!(
        lines.last().copied(),
        Some("Details: ah chat-history status --details")
    );

    // Provider blocks, with the not-yet-listed rows of the unconfirmed account.
    for expected in [
        "ChatGPT",
        "    signed in on 1 of 5 profiles · 2 up to date",
        "  b.lee@example.org   1 conversation   last synced: unknown",
        "    no profile signed in to it · 1 not yet confirmed by a listing",
        "  (account not yet known)   0 conversations   last synced: unknown",
        "    signed in on 0 of 4 profiles",
        "Claude",
        "    signed in on 1 of 4 profiles · 1 up to date · 2 unreadable",
        "    signed in on 0 of 2 profiles",
        "Gemini",
    ] {
        assert!(
            lines.contains(&expected),
            "missing {expected:?} in:\n{text}"
        );
    }
    assert!(
        lines.iter().any(|l| l.starts_with("    rate-limited until ")),
        "the Gemini account's window: {text}"
    );

    let linux = cfg!(target_os = "linux");
    let mut expected = vec![
        "1 conversation is stored under two account emails (ChatGPT 1): avery@example.test, casey@example.test".to_string(),
        "These come from an older release; see ah chat-history status --details".to_string(),
        "2 conversations are stored under b.lee@example.org, which no backfill has confirmed (ChatGPT 1, Claude 1; recorded via profile-5)".to_string(),
        "If you don't recognise it: ah chat-history list --browser-profile b.lee@example.org".to_string(),
        "7 ChatGPT profiles are signed out: avery@example.test (profile-3), avery@example.test (profile-4), avery@example.test (profile-12), avery@example.test (profile-15), profile-8, profile-9 and 1 more".to_string(),
        if linux {
            "Sign in to each: ah desktop login-session --service chatgpt --profile <profile>".to_string()
        } else {
            "Import each from a browser: ah browser-profiles import-cookies --profile <profile>".to_string()
        },
        "1 Claude profile is signed out: avery@example.test (Google Chrome \"Personal\", claude-minted)".to_string(),
        "Re-import from its browser: ah browser-profiles import-cookies --profile claude-minted --from \"Google Chrome:Personal\"".to_string(),
        "1 ChatGPT profile is signed in, but the provider did not name the account: profile-u".to_string(),
        if linux {
            "Run the backfill again; if it persists, sign in again: ah desktop login-session --service chatgpt --profile profile-u".to_string()
        } else {
            "Run the backfill again; if it persists, import from a browser: ah browser-profiles import-cookies --profile profile-u".to_string()
        },
        "4 Claude profiles: couldn't start or connect to the browser (30s limit): avery@example.test (profile-2), avery@example.test (profile-6), default, profile-7".to_string(),
        "Retry: ah chat-history backfill --service claude --browser-profile profile-2,profile-6,default,profile-7; if it persists: ah health".to_string(),
        "2 Claude conversations of avery@example.test could not be read after 5 attempts".to_string(),
        "Try them again: ah chat-history backfill --service claude --retry-unreadable".to_string(),
    ];
    let attention = numbered(&text);
    assert!(
        lines.contains(&format!("Needs attention ({})", expected.len() / 2 + 1).as_str()),
        "{text}"
    );
    // The first seven groups, in order; the eighth is the Gemini window.
    for (i, pair) in expected.chunks(2).enumerate() {
        assert_eq!(
            attention[2 * i],
            format!("  {}. {}", i + 1, pair[0]),
            "{text}"
        );
        assert_eq!(attention[2 * i + 1], format!("     {}", pair[1]), "{text}");
    }
    let throttle = &attention[14];
    assert!(
        throttle.starts_with("  8. Gemini account avery@example.test is rate-limited until ")
            && throttle.ends_with(" (profile-1); 2 conversations deferred"),
        "{text}"
    );
    assert!(
        attention[15].starts_with("     Nothing to do: the next backfill after "),
        "{text}"
    );
    assert_eq!(attention.len(), 16, "{text}");
    expected.clear();

    // Each problem once; no raw error, URL or RPC code; profile-1's frozen
    // legacy error and profile-10's no-cookies sweep form no group.
    for raw in [
        "url=",
        "http",
        "-3200",
        "RPC",
        "Not authenticated",
        "status=",
        "(profile-10)",
    ] {
        assert!(!text.contains(raw), "{raw:?} printed:\n{text}");
    }
    assert!(!attention.iter().any(|l| l.contains("(profile-1)") && !l.contains("Gemini")));
    assert!(!text.contains("reattribute"), "{text}");
}

/// `--details` prints the seven sections in order, with the legacy cursors
/// under their heading and "not yet seen in a listing" in place of
/// "(not listed)"; `--json` keeps the HBR6 field set and adds the new one.
#[test]
fn e2e_status_details_and_json_are_additive() {
    let mut log = FailureLog::new(SUITE, "e2e_status_details_and_json_are_additive");
    let (device, _host) = fixture(&mut log, true);
    let details = device.status_text(&mut log, "status --details", &["--details"]);
    log.note(&format!("status --details output:\n{details}"));
    let headings = [
        "Details",
        "Storage",
        "Search snapshot",
        "Sweeps",
        "Sync rows",
        "Conversations under two account emails",
        "Open-time maintenance",
        "Legacy backfill cursors (written by releases before HBR6; no longer updated)",
    ];
    let positions: Vec<usize> = headings
        .iter()
        .map(|h| {
            details
                .lines()
                .position(|l| l == *h)
                .unwrap_or_else(|| panic!("no {h:?} section:\n{details}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "sections out of order:\n{details}"
    );
    assert!(details.contains("not yet seen in a listing"), "{details}");
    assert!(!details.contains("(not listed)"), "{details}");
    assert!(
        details.contains("chatgpt  profile-1: tail reached once=yes failures before HBR6=1"),
        "{details}"
    );
    // Raw errors are printed only in the detail view's Sweeps section.
    let sweeps: String = details
        .lines()
        .skip(positions[3])
        .take(positions[4] - positions[3])
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        sweeps.contains("(browser-unreachable), 30s limit"),
        "{sweeps}"
    );
    assert!(sweeps.contains("error: "), "{sweeps}");
    assert!(
        details.contains("conv-shared: chatgpt:profile-1:conv-shared (avery@example.test"),
        "{details}"
    );
    assert!(!details.contains("reattribute"), "{details}");

    let status = device.status_json(&mut log);
    let keys: Vec<&str> = status.as_object().expect("object").keys().map(String::as_str).collect();
    for old in [
        "totalSessions",
        "totalUncompressedBytes",
        "totalCompressedEncryptedBytes",
        "byProvider",
        "byProfile",
        "byAccount",
        "ftsSnapshotDocuments",
        "ftsSnapshotCoveredUpTo",
        "backfillCursors",
        "storageByProvider",
        "syncState",
        "mergedDuplicates",
        "conflictingAccountGroups",
    ] {
        assert!(
            keys.contains(&old),
            "the HBR6 field {old} is gone: {keys:?}"
        );
    }
    for added in [
        "summary",
        "profiles",
        "attention",
        "conflictingAccounts",
        "accountRekeys",
    ] {
        assert!(keys.contains(&added), "{added} missing: {keys:?}");
    }
    assert_eq!(keys.len(), 18, "{keys:?}");
    assert_eq!(
        status["accountRekeys"],
        json!([]),
        "no re-key in this fixture"
    );
    // The HBR6 values: recomputed from the store's plaintext columns.
    assert_eq!(status["totalSessions"], 9);
    assert_eq!(
        status["byProvider"],
        json!({ "chatgpt": 5, "claude": 4 }),
        "{}",
        status["byProvider"]
    );
    let cursor_fields: Vec<&str> = status["backfillCursors"][0]
        .as_object()
        .expect("cursor")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        cursor_fields,
        [
            "provider",
            "profile_name",
            "high_watermark_conv_id",
            "oldest_backfilled_conv_id",
            "backfill_complete",
            "total_synced_conversations",
            "consecutive_failures",
            "last_error",
            "last_sync_started_at",
            "last_sync_completed_at",
            "next_eligible_sync_at",
        ],
        "backfillCursors keeps its pre-HBR7 shape"
    );
    let legacy = status["backfillCursors"]
        .as_array()
        .expect("cursors")
        .iter()
        .find(|c| c["provider"] == "chatgpt" && c["profile_name"] == "profile-1")
        .expect("profile-1 cursor");
    assert_eq!(legacy["backfill_complete"], true);
    assert_eq!(legacy["consecutive_failures"], 1);
    let unlisted = status["syncState"]
        .as_array()
        .expect("syncState")
        .iter()
        .filter(|b| b["accountContext"].is_null())
        .count();
    assert!(unlisted >= 1, "syncState keeps its unlisted blocks");
    assert_eq!(
        status["conflictingAccountGroups"].as_u64(),
        Some(status["conflictingAccounts"].as_array().expect("array").len() as u64)
    );
    let kinds: Vec<&str> = status["attention"]
        .as_array()
        .expect("attention")
        .iter()
        .map(|g| g["kind"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        kinds,
        [
            "conflicting-accounts",
            "unconfirmed-account",
            "signed-out",
            "signed-out",
            "account-unknown",
            "browser-unreachable",
            "unreadable",
            "throttled",
        ]
    );
    let unreachable = &status["attention"][5];
    assert_eq!(unreachable["provider"], "claude");
    assert_eq!(unreachable["timeoutSecs"], 30);
    assert_eq!(unreachable["profiles"].as_array().map(Vec::len), Some(4));
    let signed_out = &status["attention"][2];
    assert_eq!(
        signed_out["profiles"].as_array().map(Vec::len),
        Some(7),
        "all seven are in the JSON"
    );
    let profile = status["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .find(|p| p["provider"] == "claude" && p["profileName"] == "profile-2")
        .expect("claude/profile-2");
    assert_eq!(profile["lastReason"], "browser-unreachable");
    assert_eq!(profile["accountEmail"], AVERY);
    assert_eq!(profile["accountSource"], "metadata");
    assert!(profile["errorDetail"].as_str().is_some_and(|d| !d.contains('\n')));
}

/// The status follows the newest recorded outcome, never the pre-HBR6
/// cursor: profile-1's legacy `not-authenticated` puts it in the signed-out
/// group only until its first HBR7 sweep ends `ok`, after which only
/// `--details` shows the frozen values; a `no-cookies` sweep after a
/// signed-out one takes the profile out of the group although
/// `last_outcome` still says `not-authenticated`.
#[test]
fn e2e_status_outcome_follows_newest_sweep_not_legacy_cursor() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_status_outcome_follows_newest_sweep_not_legacy_cursor",
    );
    let (device, host) = fixture(&mut log, false);
    let before = device.status_text(&mut log, "status before profile-1", &[]);
    let signed_out = numbered(&before)
        .into_iter()
        .find(|l| l.contains("ChatGPT profiles are signed out"))
        .expect("the ChatGPT signed-out group");
    assert!(
        signed_out.contains("8 ChatGPT profiles"),
        "legacy mapping: {before}"
    );
    assert!(signed_out.contains("(profile-1)"), "{before}");

    assert!(device.backfill(&mut log, &host, "chatgpt", "profile-1").status.success());
    let after = device.status_text(&mut log, "status after profile-1", &[]);
    let signed_out = numbered(&after)
        .into_iter()
        .find(|l| l.contains("ChatGPT profiles are signed out"))
        .expect("the ChatGPT signed-out group");
    assert!(signed_out.contains("7 ChatGPT profiles"), "{after}");
    assert!(!signed_out.contains("(profile-1)"), "{after}");
    assert!(
        !after.contains("tail reached once"),
        "the default view never reads legacy cursors"
    );
    let details = device.status_text(&mut log, "details after profile-1", &["--details"]);
    assert!(details.contains("chatgpt  profile-1: tail reached once=yes failures before HBR6=1"));

    assert_eq!(
        device
            .scalar(
                "SELECT last_outcome FROM chat_backfill_cursors \
                 WHERE provider = 'chatgpt' AND profile_name = 'profile-10'"
            )
            .as_deref(),
        Some("not-authenticated"),
        "the window state is unchanged by the no-cookies sweep"
    );
    assert!(!after.contains("profile-10"), "{after}");
}

/// `profile` lists `ids` as `email`, and the session reports `user_id`.
fn listing_with_user(
    host: &SyncHost,
    provider: &str,
    profile: &str,
    email: &str,
    user_id: &str,
    ids: &[&str],
) {
    listing(host, provider, profile, email, ids);
    let path = host.dir.join(format!("answers/{profile}/list-first.json"));
    let mut first: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("first page")).expect("json");
    first["providerUserId"] = json!(user_id);
    host.answer_list(profile, "first", &first);
}

/// The lines of a `--details` section, from its heading to the blank line
/// that ends it.
fn section<'a>(text: &'a str, heading: &str) -> Vec<&'a str> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| *l == heading)
        .unwrap_or_else(|| panic!("no {heading:?} section:\n{text}"));
    lines[start + 1..].iter().take_while(|l| !l.is_empty()).copied().collect()
}

/// HBR7 (`specs/CLI/chat-history.md` § "ah chat-history status",
/// `specs/Chat-History-Sync-State.md` §4.1.2 and §7.1): after a recorded
/// re-key, `--details` prints section 8 with its line and `--json` lists
/// `accountRekeys`, with no attention entry for it. An email change that
/// could not be re-keyed (the new email is recorded for another user id)
/// prints kind 1 with its new remedy line. A conversation under two emails
/// prints kind 2's unchanged line, and section 5 ends with the line naming
/// the repair procedure. Every state is written by real sweeps.
#[test]
fn e2e_status_lists_rekeys_and_the_ambiguous_email_change_remedy() {
    const RENAMED: &str = "avery.renamed@example.org";
    const CASEY_NEW: &str = "casey.new@example.org";
    const DANA: &str = "dana@example.org";
    let mut log = FailureLog::new(
        SUITE,
        "e2e_status_lists_rekeys_and_the_ambiguous_email_change_remedy",
    );
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for profile in ["renamed", "amb", "taken", "dup-1", "dup-2"] {
        device.write_profile(profile, json!({}));
    }
    let sweep = |log: &mut FailureLog, profile: &str| -> Value {
        let output = device.backfill(log, &host, "chatgpt", profile);
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
        report["sweeps"][0].clone()
    };
    // A re-key: `renamed` lists AVERY with a user id, then reports RENAMED.
    listing_with_user(
        &host,
        "chatgpt",
        "renamed",
        AVERY,
        "user-invented-1",
        &["conv-r1", "conv-r2"],
    );
    assert_eq!(sweep(&mut log, "renamed")["outcome"], "ok");
    listing_with_user(
        &host,
        "chatgpt",
        "renamed",
        RENAMED,
        "user-invented-1",
        &["conv-r1", "conv-r2"],
    );
    let rekeyed = sweep(&mut log, "renamed");
    assert_eq!(rekeyed["accountRekeyed"]["to"], RENAMED, "{rekeyed}");
    // An ambiguous change: CASEY_NEW is already another user's.
    listing_with_user(
        &host,
        "chatgpt",
        "amb",
        CASEY,
        "user-invented-2",
        &["conv-a1"],
    );
    assert_eq!(sweep(&mut log, "amb")["outcome"], "ok");
    listing_with_user(
        &host,
        "chatgpt",
        "taken",
        CASEY_NEW,
        "user-invented-3",
        &["conv-t1"],
    );
    assert_eq!(sweep(&mut log, "taken")["outcome"], "ok");
    listing_with_user(
        &host,
        "chatgpt",
        "amb",
        CASEY_NEW,
        "user-invented-2",
        &["conv-a1"],
    );
    assert_eq!(sweep(&mut log, "amb")["reason"], "account-email-changed");
    // One conversation listed by two accounts (no user ids): two emails.
    listing(&host, "chatgpt", "dup-1", BLEE, &["conv-dup"]);
    assert_eq!(sweep(&mut log, "dup-1")["outcome"], "ok");
    listing(&host, "chatgpt", "dup-2", DANA, &["conv-dup"]);
    assert_eq!(sweep(&mut log, "dup-2")["outcome"], "ok");

    let text = device.status_text(&mut log, "status", &[]);
    log.note(&format!("status output:\n{text}"));
    let attention = numbered(&text);
    assert_eq!(
        attention,
        vec![
            format!(
                "  1. ChatGPT account {CASEY} now reports the email {CASEY_NEW} (amb); nothing is synced for it"
            ),
            format!(
                "     It could not be moved to {CASEY_NEW} automatically: the store's records of this account are ambiguous; see ah chat-history status --details"
            ),
            format!(
                "  2. 1 conversation is stored under two account emails (ChatGPT 1): {BLEE}, {DANA}"
            ),
            "     These come from an older release; see ah chat-history status --details"
                .to_string(),
        ],
        "{text}"
    );
    assert!(!text.contains(AVERY), "the re-keyed email is gone:\n{text}");

    let details = device.status_text(&mut log, "status --details", &["--details"]);
    log.note(&format!("status --details output:\n{details}"));
    let two = section(&details, "Conversations under two account emails");
    assert!(two[0].contains("conv-dup: "), "{details}");
    assert_eq!(
        two.last().copied(),
        Some(
            "  Repair: the one-time procedure in specs/Chat-History-Attribution-Repair.md of the Agent Harbor repository"
        ),
        "{details}"
    );
    let open = details.lines().position(|l| l == "Open-time maintenance").expect("section 6");
    let changes = details.lines().position(|l| l == "Account email changes").expect("section 8");
    assert!(open < changes, "section 8 comes last:\n{details}");
    let eight = section(&details, "Account email changes");
    assert_eq!(eight.len(), 1, "{details}");
    let line = eight[0];
    let prefix = format!("  ChatGPT {AVERY} -> {RENAMED} at ");
    assert!(line.starts_with(&prefix), "{line}");
    assert!(
        line.ends_with(" (via renamed): moved 2 conversations, 2 sessions, merged 0"),
        "{line}"
    );

    let status = device.status_json(&mut log);
    let rekeys = status["accountRekeys"].as_array().expect("accountRekeys");
    assert_eq!(rekeys.len(), 1, "{status}");
    let rekey = &rekeys[0];
    assert!(
        rekey["rekeyedAt"]
            .as_str()
            .is_some_and(|at| DateTime::parse_from_rfc3339(at).is_ok()),
        "{rekey}"
    );
    let mut fields = rekey.clone();
    fields.as_object_mut().expect("object").remove("rekeyedAt");
    assert_eq!(
        fields,
        json!({
            "provider": "chatgpt", "from": AVERY, "to": RENAMED, "profileName": "renamed",
            "sessionsMoved": 2, "conversationsMoved": 2, "sessionsMerged": 0,
        })
    );
    let groups = status["attention"].as_array().expect("attention");
    let kinds: Vec<&str> = groups.iter().map(|g| g["kind"].as_str().unwrap_or("")).collect();
    assert_eq!(kinds, ["account-email-changed", "conflicting-accounts"]);
    for group in groups {
        let profiles = group["profiles"].as_array().cloned().unwrap_or_default();
        assert!(
            profiles.iter().all(|p| p["profileName"] != "renamed"),
            "a re-key is never an attention entry: {group}"
        );
    }
    assert_eq!(
        groups[0]["remedy"]["text"],
        format!(
            "It could not be moved to {CASEY_NEW} automatically: the store's records of this account are ambiguous; see ah chat-history status --details"
        )
    );
}
