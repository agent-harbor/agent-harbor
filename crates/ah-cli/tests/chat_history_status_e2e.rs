// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR7 and HBR8 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! `ah chat-history status` says whether history is syncing and what needs
//! attention (`specs/CLI/chat-history.md` § "ah chat-history status",
//! `specs/Chat-History-Sync-State.md` §7.1), with accounts keyed by the
//! provider's account id and shown by their email label (§4.1, §4.1.3).
//!
//! Every test drives the real `ah` binary against the real chat history
//! store (`daemon.sqlite`, sealed under a pre-provisioned key) and real
//! profile directories. The store is filled the way a device's store is: by
//! backfill sweeps through the scripted automation host of
//! `common/sync_host.rs` (the one stand-in; that file says why it is needed),
//! plus rows only the one-time account-key migration or a long history can
//! leave, written directly and each said where it is written:
//!
//! - sessions of archive accounts (`archived:<n>`, §4.1.4), which only the
//!   migration creates, written through the `ah-local-db` library;
//! - a cursor row with `last_outcome` and no `last_outcome_at`, as only a
//!   release before HBR7 writes it, set with SQL;
//! - sync rows parked `unreadable`, set with SQL in place of five failed
//!   reads with their backoff (the HBR6 tests cover that transition).
//!
//! The fixture mirrors the operator's report: seven ChatGPT profiles signed
//! out, four Claude profiles whose browser could not start, a profile whose
//! session reports no account id, archive accounts whose rows no listing has
//! named, a conversation listed by two accounts. Times are compared in UTC (`TZ=UTC`).
//! Fixtures use invented identities only (`example.test`, `example.org`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSessionAccount,
    ChatSourceCapture, ChatSurface, ChatTurn, EncryptedChatHistoryStore, SymmetricKey,
    UpsertChatSessionRequest,
};
use ah_local_db::{Database, PoolConfig};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/isolated_keychain.rs"]
mod isolated_keychain;
use failure_log::FailureLog;

#[path = "common/sync_host.rs"]
mod sync_host;
use sync_host::{
    Conv, SyncHost, invented_account_id, invented_account_key, thread_answer, whole_page,
};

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
        // macOS keeps the history key in the login Keychain only; give this
        // home one of its own (see the module).
        isolated_keychain::provision(&device.home());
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

    fn run(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let output = self.command(args).reliable_output().expect("spawn ah");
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
        let output = command.reliable_output().expect("spawn ah backfill");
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

/// A session of an archive account (`archived:<n>`, labelled `label`), as
/// only the one-time account-key migration leaves one
/// (`specs/Chat-History-Sync-State.md` §4.1.4).
fn archived_session(
    provider: &str,
    profile: &str,
    conversation: &str,
    account_key: &str,
    label: Option<&str>,
) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    if let Some(label) = label {
        extra_metadata.insert("account_email".to_string(), label.to_string());
    }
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
        account: Some(ChatSessionAccount {
            account_key: account_key.to_string(),
            label: label.map(str::to_string),
        }),
    }
}

/// Write `sessions` through the store (see the module docs).
fn write_sessions(device: &Device, sessions: &[UpsertChatSessionRequest]) {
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
        for session in sessions {
            store.upsert_session(session).await.expect("write a fixture session");
        }
        db.pool().close().await;
    });
}

/// `profile` lists `ids` (one page) as the account of `email`, which the
/// session reports, and every read is captured.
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
    host.sign_in(profile, email);
}

fn this_host() -> String {
    gethostname::gethostname().to_string_lossy().trim().to_string()
}

const SIGNED_OUT: &str = "Not authenticated with the provider. Run 'ah desktop login-session \
     --service chatgpt' to sign in. (url=https://chatgpt.com/auth/login, status=not_authenticated)";

/// The operator's fixture (module docs). The profile `profile-1`'s ChatGPT
/// sweep is left to the caller when `sweep_profile_1` is false.
fn fixture(log: &mut FailureLog, sweep_profile_1: bool) -> (Device, SyncHost) {
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    let avery_for = |providers: &[&str]| {
        let map: serde_json::Map<String, Value> =
            providers.iter().map(|p| (p.to_string(), json!(AVERY))).collect();
        json!({ "providerEmails": map })
    };

    // Archive accounts of the one-time migration: one per provider, labelled
    // with the account's last email.
    write_sessions(
        &device,
        &[
            archived_session("chatgpt", "profile-5", "conv-b1", "archived:1", Some(BLEE)),
            archived_session("claude", "profile-5", "conv-b2", "archived:1", Some(BLEE)),
        ],
    );

    // ChatGPT: two accounts signed in, both listing conv-shared (one
    // conversation under two accounts), seven profiles signed out, one whose
    // session reports no account id, one signed out and then without cookies.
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
    // A session that reports no account id: `account-id-unavailable`.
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

/// Today's date as the text output prints it (`TZ=UTC`).
fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

/// The default output of the operator's fixture: each problem once, in the
/// table's order, grouped by remedy, with `--profile` in every sign-in
/// remedy, and no raw error, URL or RPC code. Accounts are shown by their
/// label; the archive accounts are listed as archived; the conversation under
/// two accounts is no attention entry (HBR8).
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

    // Provider blocks: live accounts by label, archive accounts, then the
    // profiles whose account is not known.
    let block = |heading: &str| -> Vec<&str> {
        let start = lines.iter().position(|l| *l == heading).expect("provider block");
        lines[start + 1..].iter().take_while(|l| l.starts_with("  ")).copied().collect()
    };
    let chatgpt = block("ChatGPT");
    assert_eq!(chatgpt.len(), 8, "{text}");
    assert!(
        chatgpt[0].starts_with("  avery@example.test   2 conversations   last synced "),
        "{text}"
    );
    assert_eq!(
        chatgpt[1], "    signed in on 1 of 1 profile · 2 up to date",
        "{text}"
    );
    assert!(
        chatgpt[2].starts_with("  casey@example.test   2 conversations   last synced "),
        "{text}"
    );
    assert_eq!(
        chatgpt[3], "    signed in on 1 of 1 profile · 2 up to date",
        "{text}"
    );
    assert_eq!(
        chatgpt[4],
        format!(
            "  b.lee@example.org (archived)   1 conversation   archived {}",
            today()
        ),
        "{text}"
    );
    assert_eq!(chatgpt[5], "    not synced", "{text}");
    assert_eq!(
        chatgpt[6], "  (account not yet known)   0 conversations   last synced: unknown",
        "{text}"
    );
    assert_eq!(chatgpt[7], "    signed in on 0 of 8 profiles", "{text}");
    let claude = block("Claude");
    assert_eq!(
        claude[1], "    signed in on 1 of 1 profile · 1 up to date · 2 unreadable",
        "{text}"
    );
    assert!(
        claude[2].starts_with("  b.lee@example.org (archived)   1 conversation"),
        "{text}"
    );
    assert_eq!(claude[5], "    signed in on 0 of 5 profiles", "{text}");
    let gemini = block("Gemini");
    assert_eq!(
        gemini[1], "    signed in on 1 of 1 profile · 2 waiting to be read",
        "{text}"
    );
    assert!(gemini[2].starts_with("    rate-limited until "), "{text}");

    let linux = cfg!(target_os = "linux");
    let expected = [
        "7 ChatGPT profiles are signed out: avery@example.test (profile-3), avery@example.test (profile-4), avery@example.test (profile-12), avery@example.test (profile-15), profile-8, profile-9 and 1 more".to_string(),
        if linux {
            "Sign in to each: ah desktop login-session --service chatgpt --profile <profile>".to_string()
        } else {
            "Import each from a browser: ah browser-profiles import-cookies --profile <profile>".to_string()
        },
        "1 Claude profile is signed out: avery@example.test (Google Chrome \"Personal\", claude-minted)".to_string(),
        "Re-import from its browser: ah browser-profiles import-cookies --profile claude-minted --from \"Google Chrome:Personal\"".to_string(),
        "1 ChatGPT profile is signed in, but the provider did not report the account id: profile-u".to_string(),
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
    // The first five groups, in order; the sixth is the Gemini window.
    for (i, pair) in expected.chunks(2).enumerate() {
        assert_eq!(
            attention[2 * i],
            format!("  {}. {}", i + 1, pair[0]),
            "{text}"
        );
        assert_eq!(attention[2 * i + 1], format!("     {}", pair[1]), "{text}");
    }
    let throttle = &attention[10];
    assert!(
        throttle.starts_with("  6. Gemini account avery@example.test is rate-limited until ")
            && throttle.ends_with(" (profile-1); 2 conversations deferred"),
        "{text}"
    );
    assert!(
        attention[11].starts_with("     Nothing to do: the next backfill after "),
        "{text}"
    );
    assert_eq!(attention.len(), 12, "{text}");

    // Each problem once; no raw error, URL, RPC code or account id; the
    // no-cookies sweep and the archive accounts form no group.
    for raw in [
        "url=",
        "http",
        "-3200",
        "RPC",
        "Not authenticated",
        "status=",
        "(profile-10)",
        "id:user-",
        "archived:",
        "b.lee",
    ] {
        assert!(
            !attention.iter().any(|l| l.contains(raw)),
            "{raw:?} printed in Needs attention:\n{text}"
        );
    }
    assert!(
        !text.contains("id:user-") && !text.contains("archived:"),
        "account keys are printed in the JSON only:\n{text}"
    );
    assert!(!text.contains("reattribute"), "{text}");
}

/// `--details` prints its six sections in order (HBR8: no legacy cursors, no
/// account email changes), with "not yet seen in a listing" in place of
/// "(not listed)" and the conversation under two accounts in section 5 with
/// no remedy; `--json` keeps the HBR6 fields except `backfillCursors`, and
/// adds `summary`, `profiles`, `attention` and `conflictingAccounts`, with
/// account keys.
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
        "Conversations under two accounts",
        "Open-time maintenance",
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
    for gone in [
        "Legacy backfill cursors",
        "Account email changes",
        "tail reached once",
        "Repair:",
        "Attribution-Repair",
    ] {
        assert!(
            !details.contains(gone),
            "{gone:?} is gone (HBR8):\n{details}"
        );
    }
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
    assert!(sweeps.contains("(account-id-unavailable)"), "{sweeps}");
    assert!(sweeps.contains("error: "), "{sweeps}");
    let avery_key = invented_account_key("chatgpt", AVERY);
    let two = section(&details, "Conversations under two accounts");
    assert_eq!(two.len(), 1, "{details}");
    assert!(
        two[0].contains(&format!(
            "conv-shared: chatgpt:{avery_key}:conv-shared (avery@example.test, profile-1, "
        )) && two[0].contains("(casey@example.test, profile-c, "),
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
    for added in ["summary", "profiles", "attention", "conflictingAccounts"] {
        assert!(keys.contains(&added), "{added} missing: {keys:?}");
    }
    for removed in ["backfillCursors", "accountRekeys"] {
        assert!(
            !keys.contains(&removed),
            "{removed} is removed (HBR8): {keys:?}"
        );
    }
    assert_eq!(keys.len(), 16, "{keys:?}");
    // The HBR6 values: recomputed from the store.
    assert_eq!(status["totalSessions"], 9);
    assert_eq!(
        status["byProvider"],
        json!({ "chatgpt": 5, "claude": 4 }),
        "{}",
        status["byProvider"]
    );
    let by_account = status["byAccount"].as_array().expect("byAccount");
    assert!(
        by_account.contains(&json!({
            "provider": "chatgpt", "accountKey": avery_key, "accountEmail": AVERY, "sessions": 2,
        })),
        "{}",
        status["byAccount"]
    );
    assert!(
        by_account.contains(&json!({
            "provider": "claude", "accountKey": "archived:1", "accountEmail": BLEE, "sessions": 1,
        })),
        "{}",
        status["byAccount"]
    );
    let blocks = status["syncState"].as_array().expect("syncState");
    let unlisted = blocks.iter().filter(|b| b["accountContext"].is_null()).count();
    assert!(unlisted >= 1, "syncState keeps its unlisted blocks");
    assert!(
        blocks
            .iter()
            .any(|b| b["account"] == avery_key.as_str() && b["accountEmail"] == AVERY),
        "syncState names the account key and its label: {blocks:?}"
    );
    assert_eq!(status["conflictingAccountGroups"], 1, "{status}");
    assert_eq!(
        status["conflictingAccountGroups"].as_u64(),
        Some(status["conflictingAccounts"].as_array().expect("array").len() as u64)
    );
    let sessions = status["conflictingAccounts"][0]["sessions"].as_array().expect("sessions");
    assert!(
        sessions
            .iter()
            .all(|s| s["accountKey"].as_str().is_some_and(|k| k.starts_with("id:"))),
        "{status}"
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
            "signed-out",
            "signed-out",
            "account-id-unavailable",
            "browser-unreachable",
            "unreadable",
            "throttled",
        ]
    );
    let unreachable = &status["attention"][3];
    assert_eq!(unreachable["provider"], "claude");
    assert_eq!(unreachable["timeoutSecs"], 30);
    assert_eq!(unreachable["profiles"].as_array().map(Vec::len), Some(4));
    let signed_out = &status["attention"][0];
    assert_eq!(
        signed_out["profiles"].as_array().map(Vec::len),
        Some(7),
        "all seven are in the JSON"
    );
    let unreadable = &status["attention"][4];
    assert_eq!(
        unreadable["accounts"],
        json!([{ "accountKey": invented_account_key("claude", AVERY), "accountEmail": AVERY }])
    );
    let profile = status["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .find(|p| p["provider"] == "claude" && p["profileName"] == "profile-2")
        .expect("claude/profile-2");
    assert_eq!(profile["lastReason"], "browser-unreachable");
    assert_eq!(
        profile["accountKey"],
        Value::Null,
        "no sweep obtained an id"
    );
    assert_eq!(
        profile["accountEmail"], AVERY,
        "the recorded email labels it"
    );
    assert_eq!(profile.get("accountSource"), None, "{profile}");
    assert!(profile["errorDetail"].as_str().is_some_and(|d| !d.contains('\n')));
    let swept = status["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .find(|p| p["provider"] == "chatgpt" && p["profileName"] == "profile-1")
        .expect("chatgpt/profile-1");
    assert_eq!(swept["accountKey"], avery_key.as_str(), "{swept}");
    let accounts = status["summary"]["accounts"].as_array().expect("accounts");
    let archive = accounts
        .iter()
        .find(|a| a["provider"] == "chatgpt" && a["accountKey"] == "archived:1")
        .expect("the archive account");
    assert_eq!(archive["archived"], true, "{archive}");
    assert!(archive["archivedAt"].is_string(), "{archive}");
    assert_eq!(archive.get("confirmed"), None, "{archive}");
}

/// The status follows the newest recorded outcome (§7.1): a cursor row with
/// `last_outcome` but no `last_outcome_at`, as only a release before HBR7
/// wrote it, is no recorded outcome and forms no group (HBR8 removed the
/// legacy mapping); a signed-out sweep then puts the profile in the
/// signed-out group, and its next `ok` sweep takes it out; a `no-cookies`
/// sweep after a signed-out one takes the profile out of the group although
/// `last_outcome` still says `not-authenticated`.
#[test]
fn e2e_status_outcome_follows_newest_sweep_not_legacy_cursor() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_status_outcome_follows_newest_sweep_not_legacy_cursor",
    );
    let (device, host) = fixture(&mut log, false);
    device.exec(
        "INSERT INTO chat_backfill_cursors (provider, profile_name, backfill_complete, \
         consecutive_failures, last_error, last_sync_started_at, last_outcome) VALUES \
         ('chatgpt', 'profile-1', 1, 1, 'Not authenticated with chatgpt.', \
         '2026-10-10T08:00:00Z', 'not-authenticated')",
    );
    let signed_out_line = |text: &str| -> String {
        numbered(text)
            .into_iter()
            .find(|l| l.contains("ChatGPT profiles are signed out"))
            .expect("the ChatGPT signed-out group")
    };
    let before = device.status_text(&mut log, "status before profile-1", &[]);
    let line = signed_out_line(&before);
    assert!(
        line.contains("7 ChatGPT profiles"),
        "no legacy mapping: {before}"
    );
    assert!(!line.contains("(profile-1)"), "{before}");

    host.fail_profile(
        "profile-1",
        &json!({ "code": -32003, "message": SIGNED_OUT }),
    );
    assert!(!device.backfill(&mut log, &host, "chatgpt", "profile-1").status.success());
    let signed_out = device.status_text(&mut log, "status after signed-out", &[]);
    let line = signed_out_line(&signed_out);
    assert!(line.contains("8 ChatGPT profiles"), "{signed_out}");
    assert!(line.contains("(profile-1)"), "{signed_out}");

    host.heal_profile("profile-1");
    assert!(device.backfill(&mut log, &host, "chatgpt", "profile-1").status.success());
    let after = device.status_text(&mut log, "status after ok", &[]);
    let line = signed_out_line(&after);
    assert!(line.contains("7 ChatGPT profiles"), "{after}");
    assert!(!line.contains("(profile-1)"), "{after}");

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

/// Spec §9 test 31 (CLI page § "ah chat-history status", HBR8): against a
/// store with archive accounts and two accounts of one label, the provider
/// blocks show the label, the id suffix where labels collide, and the
/// archived forms (with and without a label); `account-id-unavailable` and
/// `account-changed` form their groups, and an archive account's unreadable
/// rows form none. There is no kind for an email change, two emails or an
/// unconfirmed account, no detail section for re-keys or legacy cursors, and
/// the JSON has no `accountRekeys` or `backfillCursors`. Every live state is
/// written by real sweeps.
#[test]
fn e2e_status_lists_archive_accounts_and_no_email_key_kinds() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_status_lists_archive_accounts_and_no_email_key_kinds",
    );
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for profile in ["first", "second", "noid", "changed"] {
        device.write_profile(profile, json!({}));
    }
    write_sessions(
        &device,
        &[
            archived_session("chatgpt", "old", "conv-old", "archived:2", None),
            archived_session("claude", "old", "conv-old2", "archived:1", Some(BLEE)),
        ],
    );
    // An archive account's rows are never read, and no sweep lists them; one
    // parked `unreadable` before the migration, with a listing row (which
    // only SQL can give it), still forms no attention entry.
    device.exec(
        "UPDATE chat_sync_conversations SET body_state = 'unreadable', attempts = 5 \
         WHERE account_key = 'archived:1'; \
         INSERT INTO chat_sync_listings (provider, account_key, provider_conversation_id, \
         profile_name, account_context, context_rank, last_listed_at) \
         VALUES ('claude', 'archived:1', 'conv-old2', 'old', \
         'default', 0, '2026-10-01T09:00:00.000Z');",
    );
    // Two accounts (two ids) with one label.
    listing(&host, "chatgpt", "first", AVERY, &["conv-f1"]);
    assert!(device.backfill(&mut log, &host, "chatgpt", "first").status.success());
    listing(&host, "chatgpt", "second", AVERY, &["conv-s1"]);
    let second_id = invented_account_id("chatgpt", "second.account@example.test");
    host.sign_in_id("second", "chatgpt", &second_id);
    assert!(device.backfill(&mut log, &host, "chatgpt", "second").status.success());
    // No account id from the session.
    listing(&host, "chatgpt", "noid", AVERY, &["conv-n1"]);
    host.sign_out_ids("noid");
    assert!(!device.backfill(&mut log, &host, "chatgpt", "noid").status.success());
    // The account changed during the sweep: the host dies at the second
    // read, and its replacement reports another account.
    listing(&host, "chatgpt", "changed", CASEY, &["conv-c1", "conv-c2"]);
    host.new_run();
    let replacement_id = invented_account_id("chatgpt", "replacement@example.org");
    host.sign_in_id_from_start("changed", "chatgpt", host.starts() + 2, &replacement_id);
    host.exit_at_fetch(2);
    let mut command = device.command(&[
        "chat-history",
        "backfill",
        "--timeout",
        "30",
        "--request-spacing-ms",
        "0",
        "--service",
        "chatgpt",
        "--browser-profile",
        "changed",
        "--json",
    ]);
    command
        .env("AH_ELECTRON_PATH", &host.path)
        .env("WAYLAND_DISPLAY", "ah-test-wayland");
    let output = command.reliable_output().expect("spawn ah backfill");
    log.output("backfill chatgpt changed", &output);
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
    assert_eq!(report["sweeps"][0]["reason"], "account-changed", "{report}");

    let text = device.status_text(&mut log, "status", &[]);
    log.note(&format!("status output:\n{text}"));
    let tail = |id: &str| -> String { id.chars().skip(id.chars().count() - 6).collect() };
    let first_id = invented_account_id("chatgpt", AVERY);
    for expected in [
        format!("  {AVERY} (id \u{2026}{})", tail(&first_id)),
        format!("  {AVERY} (id \u{2026}{})", tail(&second_id)),
        "  archived account 2   1 conversation   archived ".to_string(),
        format!("  {BLEE} (archived)   1 conversation   archived "),
    ] {
        assert!(
            text.lines().any(|l| l.starts_with(&expected)),
            "missing {expected:?}:\n{text}"
        );
    }
    assert_eq!(
        text.lines().filter(|l| *l == "    not synced").count(),
        2,
        "{text}"
    );
    let attention = numbered(&text);
    assert_eq!(
        attention,
        vec![
            "  1. 1 ChatGPT profile is signed in, but the provider did not report the account id: noid"
                .to_string(),
            if cfg!(target_os = "linux") {
                "     Run the backfill again; if it persists, sign in again: ah desktop login-session --service chatgpt --profile noid".to_string()
            } else {
                "     Run the backfill again; if it persists, import from a browser: ah browser-profiles import-cookies --profile noid".to_string()
            },
            format!(
                "  2. 1 ChatGPT profile: the signed-in account changed during the backfill: {CASEY} (changed)"
            ),
            "     Run the backfill again: ah chat-history backfill --service chatgpt --browser-profile changed"
                .to_string(),
        ],
        "{text}"
    );

    let details = device.status_text(&mut log, "status --details", &["--details"]);
    for gone in ["Legacy backfill cursors", "Account email changes"] {
        assert!(!details.contains(gone), "{gone:?}:\n{details}");
    }
    let status = device.status_json(&mut log);
    for removed in ["accountRekeys", "backfillCursors"] {
        assert!(status.get(removed).is_none(), "{removed}: {status}");
    }
    let kinds: Vec<&str> = status["attention"]
        .as_array()
        .expect("attention")
        .iter()
        .map(|g| g["kind"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(kinds, ["account-id-unavailable", "account-changed"]);
    for gone in [
        "account-email-changed",
        "conflicting-accounts",
        "unconfirmed-account",
    ] {
        assert!(!status.to_string().contains(gone), "{gone}: {status}");
    }
    let archived: Vec<&Value> = status["summary"]["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .filter(|a| a["archived"] == true)
        .collect();
    assert_eq!(archived.len(), 2, "{status}");
}
