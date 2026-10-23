// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR7 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! the rehearsal of the one-time attribution repair procedure,
//! `specs/Chat-History-Attribution-Repair.md`, on a store written by the real
//! `ah`. It is removed when the procedure is retired (its §7).
//!
//! **The script is the spec's.** The test extracts the `sh` block of the
//! spec's §8 at run time and runs it verbatim with `sqlite3` and `jq`, so
//! the spec stays the single source of the script. Both come from the
//! development shell (`flake.nix`); the test finds them on `PATH` and fails,
//! naming the missing tool, when one is absent: a rehearsal that silently
//! skipped would not show the procedure works.
//!
//! **The store.** Every session and sync row is written by the real `ah`
//! (`ah chat-history backfill`) through the scripted automation host of
//! `common/sync_host.rs`, the one stand-in (that file says why it is needed):
//! a conversation listed by two accounts (`wrong@example.org` and
//! `right@example.test`) leaves the kind 2 group, and the wrong account's own
//! conversations, read and unread, its kind 3 rows. The one direct change is
//! the wrong account's confirmation: a release before HBR6 recorded no
//! listing state for the sessions it stored, so the test deletes that
//! account's `chat_sync_accounts` and throttle rows and clears its profiles'
//! `last_account_email` with SQL, which is exactly the state such a release
//! leaves after the HBR6 seeding. No code in this tree writes it any more.
//!
//! Fixtures use invented identities only (`example.test`, `example.org`).

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/sync_host.rs"]
mod sync_host;
use sync_host::{Conv, SyncHost, failure_answer, thread_answer, whole_page};

const SUITE: &str = "chat-history-attribution-repair";
const WRONG: &str = "wrong@example.org";
const RIGHT: &str = "right@example.test";
const RIGHT_ID: &str = "user-invented-right";
const KEY: [u8; 32] = [9u8; 32];

/// The `sh` block of §8 of the repair procedure, verbatim.
fn repair_script() -> String {
    let spec = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Chat-History-Attribution-Repair.md");
    let text = std::fs::read_to_string(&spec).expect("read the repair procedure");
    let mut lines = text.lines().skip_while(|l| *l != "## 8. The script");
    assert!(lines.next().is_some(), "the spec has no §8");
    let mut lines = lines.skip_while(|l| *l != "```sh");
    assert!(lines.next().is_some(), "§8 has no sh block");
    let body: Vec<&str> = lines.take_while(|l| *l != "```").collect();
    assert!(
        body.first() == Some(&"#!/bin/sh"),
        "§8's block is the script"
    );
    format!("{}\n", body.join("\n"))
}

/// `tool` on `PATH`, or a failure that names it.
fn require_tool(tool: &str) {
    let found = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
        .unwrap_or(false);
    assert!(
        found,
        "{tool} is not on PATH: the repair rehearsal runs the spec's script with sqlite3 and jq \
         from the development shell (flake.nix)"
    );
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

    fn run_json(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Value {
        let output = self.command(args).output().expect("spawn ah");
        log.output(label, &output);
        assert!(output.status.success(), "{label} failed (see the test log)");
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    fn write_profile(&self, name: &str) {
        let dir = self.profiles_dir().join(name);
        std::fs::create_dir_all(dir.join("browsers/chromium/Default")).expect("mkdir profile");
        let now = Utc::now();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: name.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["hbr7-repair-test".to_string()],
            ..Default::default()
        }
        .write_to(dir.join("metadata.json"))
        .expect("write metadata");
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
        let output = command.output().expect("spawn ah backfill");
        log.output(&format!("backfill {profile}"), &output);
        let report: Value = serde_json::from_slice(&output.stdout).expect("JSON report");
        report["sweeps"][0].clone()
    }

    fn exec(&self, sql: &str) {
        rusqlite::Connection::open(self.db_path())
            .expect("open the store for writing")
            .execute_batch(sql)
            .expect("alter the store");
    }

    fn column(&self, sql: &str) -> Vec<String> {
        let db = rusqlite::Connection::open_with_flags(
            self.db_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open the store");
        let mut statement = db.prepare(sql).expect("prepare");
        statement
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .expect("query")
            .map(|r| r.expect("row").unwrap_or_default())
            .collect()
    }

    /// Every row of every table, for "apply wrote nothing".
    fn dump(&self) -> Vec<String> {
        let tables = self.column(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        );
        let mut out = Vec::new();
        for table in tables {
            let columns = self.column(&format!("SELECT name FROM pragma_table_info('{table}')"));
            let row = columns
                .iter()
                .map(|c| format!("quote(\"{c}\")"))
                .collect::<Vec<_>>()
                .join(" || '|' || ");
            out.push(format!("== {table}"));
            out.extend(self.column(&format!("SELECT {row} AS r FROM {table} ORDER BY r")));
        }
        out
    }
}

/// `profile` lists `ids` as `email` (with the session's user id when given);
/// every read is captured unless `failing` names it (a 404).
fn listing(
    host: &SyncHost,
    profile: &str,
    email: &str,
    user_id: Option<&str>,
    ids: &[&str],
    failing: &[&str],
) {
    host.clear_listing(profile);
    let newest = DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .expect("time")
        .with_timezone(&Utc);
    let convs: Vec<Conv> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| Conv::new(id, newest - chrono::Duration::minutes(20 * i as i64)))
        .collect();
    let mut first = whole_page(&convs);
    first["accountEmail"] = json!(email);
    first["contexts"] = json!(["default"]);
    if let Some(user_id) = user_id {
        first["providerUserId"] = json!(user_id);
    }
    host.answer_list(profile, "first", &first);
    host.answer_list(profile, "default-0-start", &whole_page(&convs));
    host.answer_list(profile, "default-1-start", &whole_page(&[]));
    host.answer_fetch_default(
        profile,
        &thread_answer("chatgpt", "__ID__", "an answer", true),
    );
    for id in failing {
        host.answer_fetch(profile, id, &failure_answer(id, 404, "not-found"));
    }
}

/// Run `sh repair.sh <args>` (the spec's script) in `dir`.
fn repair(log: &mut FailureLog, dir: &Path, label: &str, args: &[&str]) -> Output {
    let output = Command::new("sh")
        .arg(dir.join("repair.sh"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run the repair script");
    log.output(label, &output);
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The rehearsal of `specs/Chat-History-Attribution-Repair.md` (§3 steps 1
/// to 5) on a store written by the real `ah`: `backup`, `d1`, `d2`, `d3` and
/// `counts` are read-only (the copy is byte-identical); `apply` with a wrong
/// `--expected`, and on a pair with a recorded user id, refuses and writes
/// nothing; `apply` with the decided values moves exactly the selection and
/// drops the wrong account's session-less rows that only the selected
/// profile listed. The next `status --json` merges the group, lists neither
/// kind 2 nor kind 3 for the pair, and a `--full-listing` backfill of the
/// right account re-reads the moved rows and seals the right email into
/// their payloads.
#[test]
fn e2e_attribution_repair_procedure_repairs_a_store_written_by_ah() {
    let mut log = FailureLog::new(
        SUITE,
        "e2e_attribution_repair_procedure_repairs_a_store_written_by_ah",
    );
    require_tool("sqlite3");
    require_tool("jq");
    let device = Device::new();
    let host = SyncHost::new(device.root.path());
    for profile in ["right-profile", "wrong-profile", "wrong-other"] {
        device.write_profile(profile);
    }

    // The store, written by `ah`: the right account (with its user id)
    // lists conv-shared and conv-r1; the wrong account lists conv-shared,
    // conv-w1, conv-w2 and conv-w4 through wrong-profile (the last two never
    // read) and conv-w4 through wrong-other too.
    listing(
        &host,
        "right-profile",
        RIGHT,
        Some(RIGHT_ID),
        &["conv-shared", "conv-r1"],
        &[],
    );
    assert_eq!(
        device.backfill(&mut log, &host, "right-profile", &[])["outcome"],
        "ok"
    );
    listing(
        &host,
        "wrong-profile",
        WRONG,
        None,
        &["conv-shared", "conv-w1", "conv-w2", "conv-w4"],
        &["conv-w2", "conv-w4"],
    );
    device.backfill(&mut log, &host, "wrong-profile", &[]);
    listing(
        &host,
        "wrong-other",
        WRONG,
        None,
        &["conv-w4"],
        &["conv-w4"],
    );
    device.backfill(&mut log, &host, "wrong-other", &[]);
    // As a release before HBR6 left it: nothing confirms the wrong account.
    device.exec(&format!(
        "DELETE FROM chat_sync_accounts WHERE account_key = 'email:{WRONG}'; \
         DELETE FROM chat_sync_account_throttle WHERE account_key = 'email:{WRONG}'; \
         UPDATE chat_backfill_cursors SET last_account_email = NULL WHERE last_account_email = '{WRONG}';"
    ));
    let status = device.run_json(
        &mut log,
        "status before",
        &["chat-history", "status", "--json"],
    );
    let kinds: Vec<String> = status["attention"]
        .as_array()
        .expect("attention")
        .iter()
        .map(|g| g["kind"].as_str().unwrap_or_default().to_string())
        .collect();
    // The two-email group names the unconfirmed email, so the CLI page lists
    // it under kind 3 and not again under kind 2; the JSON lists the group.
    assert_eq!(kinds, ["unconfirmed-account"], "{status}");
    assert_eq!(status["conflictingAccountGroups"], 1, "{status}");
    assert_eq!(
        status["conflictingAccounts"].as_array().map(Vec::len),
        Some(1),
        "{status}"
    );

    let scratch = TempDir::new().expect("scratch dir");
    let dir = scratch.path();
    std::fs::write(dir.join("repair.sh"), repair_script()).expect("write repair.sh");
    let db = device.db_path();
    let db = db.to_str().expect("UTF-8 path");
    let backup = dir.join("backup.sqlite");
    let backup = backup.to_str().expect("UTF-8 path");
    let copy = dir.join("copy.sqlite");
    let copy_path = copy.to_str().expect("UTF-8 path");
    let metadata = device.metadata_path("wrong-profile");
    let metadata = metadata.to_str().expect("UTF-8 path");
    let p = ["--provider", "chatgpt"];

    // 1. Back up; a second backup to the same file is refused.
    let output = repair(
        &mut log,
        dir,
        "backup",
        &["backup", "--db", db, "--out", backup],
    );
    assert!(output.status.success(), "backup failed (see the test log)");
    assert!(
        stdout(&output).contains("chat_sessions: 4 rows"),
        "{}",
        stdout(&output)
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(backup).expect("backup").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the backup is private");
    }
    let again = repair(
        &mut log,
        dir,
        "backup again",
        &["backup", "--db", db, "--out", backup],
    );
    assert!(!again.status.success(), "an existing --out is refused");
    std::fs::copy(backup, &copy).expect("copy the backup");

    // 2. The read-only checks on the copy leave it byte-identical.
    let bytes = std::fs::read(&copy).expect("copy bytes");
    let selection = ["--wrong", WRONG, "--profile", "wrong-profile"];
    let d1_args = [&["d1", "--db", copy_path][..], &p, &selection].concat();
    let d1 = repair(&mut log, dir, "d1", &d1_args);
    assert!(d1.status.success(), "d1 failed (see the test log)");
    let d1_text = stdout(&d1);
    for line in [
        "selected sessions | 2",
        "with a copy under another email | 1",
        "with no copy under another email | 1",
        &format!("{RIGHT} | 1"),
    ] {
        assert!(
            d1_text.lines().any(|l| l == line),
            "d1 lacks {line:?}:\n{d1_text}"
        );
    }
    let d2_args = [
        &["d2", "--db", copy_path, "--right", RIGHT][..],
        &p,
        &selection,
    ]
    .concat();
    let d2 = repair(&mut log, dir, "d2", &d2_args);
    assert!(d2.status.success(), "d2 failed (see the test log)");
    assert!(stdout(&d2).contains("wrong-profile | "), "{}", stdout(&d2));
    let d3 = repair(
        &mut log,
        dir,
        "d3",
        &[
            "d3",
            "--metadata",
            metadata,
            "--wrong",
            WRONG,
            "--right",
            RIGHT,
        ],
    );
    assert!(d3.status.success(), "d3 failed (see the test log)");
    assert!(
        stdout(&d3).lines().any(|l| l == "providerEmails.chatgpt: wrong"),
        "{}",
        stdout(&d3)
    );
    assert!(!stdout(&d3).contains(WRONG), "d3 never prints a value");
    let counts_args = [
        &[
            "counts", "--db", copy_path, "--wrong", WRONG, "--right", RIGHT,
        ][..],
        &p,
    ]
    .concat();
    let counts = repair(&mut log, dir, "counts (copy)", &counts_args);
    assert!(counts.status.success(), "counts failed (see the test log)");
    assert_eq!(
        std::fs::read(&copy).expect("copy bytes"),
        bytes,
        "the checks wrote to the copy"
    );

    // 4. Apply on the live store: refusals first, each writing nothing.
    let live_d1 = repair(
        &mut log,
        dir,
        "d1 (live)",
        &[&["d1", "--db", db][..], &p, &selection].concat(),
    );
    assert_eq!(
        stdout(&live_d1),
        d1_text,
        "the live store is the one checked"
    );
    let before_dump = device.dump();
    let wrong_expected = repair(
        &mut log,
        dir,
        "apply (wrong --expected)",
        &[
            &["apply", "--db", db, "--right", RIGHT, "--expected", "3"][..],
            &p,
            &selection,
        ]
        .concat(),
    );
    assert!(
        !wrong_expected.status.success(),
        "a wrong --expected is refused"
    );
    assert!(
        stdout(&wrong_expected).contains("FAILS: the selection is the one decided"),
        "{}",
        stdout(&wrong_expected)
    );
    assert_eq!(
        device.dump(),
        before_dump,
        "a refused apply wrote something"
    );
    let with_user_id = repair(
        &mut log,
        dir,
        "apply (pair with a user id)",
        &[
            &[
                "apply",
                "--db",
                db,
                "--wrong",
                RIGHT,
                "--right",
                WRONG,
                "--expected",
                "2",
            ][..],
            &p,
        ]
        .concat(),
    );
    assert!(
        !with_user_id.status.success(),
        "a pair with a recorded user id is refused"
    );
    assert!(
        stdout(&with_user_id).contains(
            "FAILS: no user id is recorded for the wrong email (re-keyed automatically instead)"
        ),
        "{}",
        stdout(&with_user_id)
    );
    assert_eq!(
        device.dump(),
        before_dump,
        "a refused apply wrote something"
    );

    let before = repair(
        &mut log,
        dir,
        "counts before",
        &[
            &["counts", "--db", db, "--wrong", WRONG, "--right", RIGHT][..],
            &p,
        ]
        .concat(),
    );
    let applied = repair(
        &mut log,
        dir,
        "apply",
        &[
            &["apply", "--db", db, "--right", RIGHT, "--expected", "2"][..],
            &p,
            &selection,
        ]
        .concat(),
    );
    assert!(applied.status.success(), "apply failed (see the test log)");
    let applied_text = stdout(&applied);
    for line in [
        "sessions moved | 2",
        "sync rows moved | 1",
        "sync rows joined to the right account's row | 1",
        "sync rows without a session dropped | 1",
    ] {
        assert!(
            applied_text.lines().any(|l| l == line),
            "apply lacks {line:?}:\n{applied_text}"
        );
    }
    let after = repair(
        &mut log,
        dir,
        "counts after",
        &[
            &["counts", "--db", db, "--wrong", WRONG, "--right", RIGHT][..],
            &p,
        ]
        .concat(),
    );
    let (before, after) = (stdout(&before), stdout(&after));
    assert!(
        before.lines().any(|l| l == format!("sessions | {WRONG} | 2")),
        "{before}"
    );
    assert!(
        before.lines().any(|l| l == format!("sessions | {RIGHT} | 2")),
        "{before}"
    );
    assert!(!after.contains(&format!("sessions | {WRONG}")), "{after}");
    assert!(
        after.lines().any(|l| l == format!("sessions | {RIGHT} | 4")),
        "{after}"
    );
    assert!(
        before.lines().any(|l| l == "groups under two or more emails | 1"),
        "{before}"
    );
    assert!(
        after.lines().any(|l| l == "groups under two or more emails | 0"),
        "{after}"
    );
    // conv-w2 (listed only by the selected profile) is dropped; conv-w4,
    // which wrong-other listed too, stays.
    assert_eq!(
        device.column(&format!(
            "SELECT provider_conversation_id FROM chat_sync_conversations WHERE account_key = 'email:{WRONG}'"
        )),
        vec!["conv-w4".to_string()]
    );
    assert_eq!(
        device.column(&format!(
            "SELECT provider_conversation_id || '|' || body_state FROM chat_sync_conversations \
             WHERE account_key = 'email:{RIGHT}' ORDER BY provider_conversation_id"
        )),
        vec!["conv-r1|fetched", "conv-shared|stale", "conv-w1|stale"]
    );
    // The metadata step of §3 step 4 (D3 classified the entry `wrong`).
    let jq = Command::new("sh")
        .arg("-c")
        .arg(
            "jq --arg p \"$P\" 'del(.providerEmails[$p])' \"$M\" > \"$M.new\" \
             && chmod --reference=\"$M\" \"$M.new\" && mv \"$M.new\" \"$M\"",
        )
        .env("P", "chatgpt")
        .env("M", metadata)
        .output()
        .expect("run jq");
    assert!(jq.status.success(), "the metadata step failed");

    // 5. Verify: the first open merges the group.
    let status = device.run_json(
        &mut log,
        "status after",
        &["chat-history", "status", "--json"],
    );
    assert_eq!(
        status["mergedDuplicates"]["chatgpt"]["rowsRemoved"], 1,
        "{status}"
    );
    assert_eq!(status["conflictingAccounts"], json!([]), "{status}");
    assert_eq!(status["conflictingAccountGroups"], 0, "{status}");
    for group in status["attention"].as_array().expect("attention") {
        assert!(
            group["kind"] != "conflicting-accounts"
                && !(group["kind"] == "unconfirmed-account"
                    && group["accounts"].as_array().is_some_and(|a| a.contains(&json!(WRONG)))),
            "{group}"
        );
    }
    // The right account's full listing re-reads the moved rows and seals
    // the right email into their payloads.
    listing(
        &host,
        "right-profile",
        RIGHT,
        Some(RIGHT_ID),
        &["conv-shared", "conv-r1", "conv-w1"],
        &[],
    );
    let swept = device.backfill(&mut log, &host, "right-profile", &["--full-listing"]);
    assert_eq!(swept["outcome"], "ok", "{swept}");
    let mut read = host.fetched_ids();
    read.sort();
    assert_eq!(
        read,
        ["conv-shared", "conv-w1"],
        "the moved rows, and only they, are read"
    );
    for session in [
        "chatgpt:wrong-profile:conv-w1",
        "chatgpt:wrong-profile:conv-shared",
        "chatgpt:right-profile:conv-shared",
    ] {
        let shown = device.run_json(
            &mut log,
            session,
            &["chat-history", "show", session, "--json"],
        );
        assert_eq!(shown["accountEmail"], RIGHT, "{session}: {shown}");
    }
}
