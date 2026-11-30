// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print diagnostics on failure.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! `push --account <ACCOUNT>` limits the push direction to those registry
//! accounts, and `--dry-run` and `--status` apply the same limit to what they
//! show in the push direction, as pushed, withheld, in conflict or unchanged
//! (`specs/CLI/credentials.md` § ah credentials sync / push / pull). The pull
//! direction is not limited.
//!
//! Regression tests for VP3, defect 3, of
//! `milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`: on the
//! remote LLM proxy's store, `push --dry-run --account simeon-paunov` reported
//! 126 conflicts across every account of the store, to be resolved
//! last-writer-wins. The preview limited what it showed as pushed and
//! withheld, but not its conflicts or its unchanged objects.
//!
//! # The store
//!
//! Device A has two accounts, `acct-a` and `acct-b`, each with a Claude setup
//! token and a Gemini (Google) login: all four sync by default. A pushes them
//! all. Device B starts as a copy of A's store (the same vault and device, as
//! a restored backup), re-mints both Claude tokens twice and pushes after each
//! mint, so the relay holds them two versions ahead. A then re-mints both
//! Claude tokens once (a conflict: changed here, and the relay is ahead) and
//! both Gemini logins (changed here only: pushed).
//!
//! # What runs for real
//!
//! The real `ah` binary against temporary `AH_HOME` stores: vaults created by
//! `ah credentials init`, credentials stored by `mint --from-stdin`, and
//! `push` / `sync` against a real single-user `ah-rest-server` blind relay
//! started in process and registered with `ah servers add`.
//!
//! # Mocks
//!
//! None. The tokens and logins are invented markers in the real shapes;
//! nothing contacts Anthropic or Google, because `mint --from-stdin` stores
//! what it reads.

use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};

const PASSPHRASE: &str = "push-account-limit-test-passphrase";
const RELAY_NAME: &str = "vp3-limit-relay";
/// Every invented secret starts with this, so one check finds any of them
/// in the output.
const SECRET_MARK: &str = "INVENTED-VP3-LIMIT";

/// An isolated `AH_HOME` driving the real `ah` binary.
struct Host {
    root: tempfile::TempDir,
}

impl Host {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("host tempdir");
        std::fs::create_dir_all(root.path().join("home")).expect("mkdir home");
        Self { root }
    }

    /// A new device whose store is a copy of `other`'s, as a restored backup.
    fn copy_of(other: &Host) -> Self {
        let host = Self::new();
        copy_tree(&other.home(), &host.home());
        host
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// Run `ah <args>` feeding `stdin`, with the test passphrase in
    /// `AH_VAULT_PASSPHRASE` and every ambient credential source removed.
    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let home = self.home();
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        command
            .args(args)
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("_AH_TEST_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AGENT_BROWSER_PROFILES_DIR", home.join("browser-profiles"))
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_VAULT_PASSPHRASE_FILE")
            .env_remove("CREDENTIALS_DIRECTORY")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn ah");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        let output = child.reliable_wait_with_output().expect("wait ah");
        let shown = text(&output);
        assert!(
            !shown.contains(SECRET_MARK) && !shown.contains(PASSPHRASE),
            "no secret reaches the output of `ah {}`",
            args.join(" ")
        );
        output
    }

    fn must(&self, args: &[&str], stdin: &str) -> Output {
        let output = self.run(args, stdin);
        assert!(
            output.status.success(),
            "`ah {}` failed: {}",
            args.join(" "),
            text(&output)
        );
        output
    }

    fn must_json(&self, args: &[&str]) -> Value {
        let output = self.must(args, "");
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "`ah {}` prints JSON ({e}): {}",
                args.join(" "),
                text(&output)
            )
        })
    }

    /// Store a Claude setup token as `account`, re-minting it in place when
    /// the account exists. `round` makes the token distinct.
    fn mint_claude(&self, account: &str, round: u32) {
        self.must(
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                account,
                "--from-stdin",
            ],
            &format!("sk-ant-oat01-{SECRET_MARK}-{account}-{round:04}-0123456789abcdef\n"),
        );
    }

    /// Store a Gemini (Google OAuth) login as `account`, as `mint_claude`.
    fn mint_gemini(&self, account: &str, round: u32) {
        let login = json!({
            "access_token": format!("ya29.{SECRET_MARK}-{account}-{round}"),
            "refresh_token": format!("1//{SECRET_MARK}-refresh-{account}-{round}"),
            "expiry_date": 1_791_763_200_000_i64,
        });
        self.must(
            &[
                "credentials",
                "mint",
                "--provider",
                "gemini",
                "--account",
                account,
                "--from-stdin",
            ],
            &login.to_string(),
        );
    }

    /// Register `relay` in this host's server catalog.
    fn register(&self, relay: &Relay) {
        let key_file = self.root.path().join("relay.apikey");
        std::fs::write(&key_file, format!("{}\n", relay.api_key)).expect("write relay key");
        self.must(
            &[
                "servers",
                "add",
                RELAY_NAME,
                relay.url(),
                "--api-key-file",
                &key_file.to_string_lossy(),
            ],
            "",
        );
    }

    /// `ah credentials --json push [extra...] --server <relay>`.
    fn push_json(&self, extra: &[&str]) -> Value {
        let mut args = vec!["credentials", "--json", "push", "--server", RELAY_NAME];
        args.extend_from_slice(extra);
        self.must_json(&args)
    }

    /// `ah credentials push --dry-run [extra...]`, as text.
    fn dry_run_text(&self, extra: &[&str]) -> String {
        let mut args = vec!["credentials", "push", "--dry-run", "--server", RELAY_NAME];
        args.extend_from_slice(extra);
        String::from_utf8_lossy(&self.must(&args, "").stdout).into_owned()
    }

    /// The local sync-state version of every vault object.
    fn local_versions(&self) -> BTreeMap<String, u64> {
        ah_vault::Vault::open(self.home().join("credentials"))
            .read_sync_state()
            .expect("read the sync state")
            .objects
            .into_iter()
            .map(|(id, state)| (id, state.version))
            .collect()
    }
}

/// Copy the directory tree `from` into `to` (files, directories, symlinks).
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir copy");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        let kind = entry.file_type().expect("file type");
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if kind.is_symlink() {
            let link = std::fs::read_link(entry.path()).expect("read link");
            std::os::unix::fs::symlink(link, &target).expect("copy symlink");
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}\n--- stderr\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn ids(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Whether the vault object `id` belongs to `account` under any agent: its
/// account object `acct_<account>_<agent>` or a credential entry or status
/// object `cred_<account>_<agent>_<id>` / `credstatus_...`.
fn of_account(id: &str, account: &str) -> bool {
    id.contains(&format!("_{account}_"))
}

/// The push-direction lists of a report: pushed, conflicts, unchanged and
/// withheld.
const PUSH_LISTS: [&str; 4] = ["pushed", "conflicts", "unchanged", "withheld"];

/// A real single-user `ah-rest-server` whose blind relay stores objects in a
/// per-test directory (`AH_VAULT_OBJECTS_DIR`, read per request; the tests are
/// `#[serial]`, so no two share it).
struct Relay {
    harness: RestHarness,
    api_key: String,
    _objects_dir: tempfile::TempDir,
}

impl Relay {
    async fn start() -> Self {
        let objects_dir = tempfile::tempdir().expect("relay objects dir");
        std::env::set_var("AH_VAULT_OBJECTS_DIR", objects_dir.path());
        let api_key = format!("vp3-limit-relay-key-{}", uuid::Uuid::new_v4());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!("vp3-limit-session-{}", uuid::Uuid::new_v4())),
                deployment_mode: DeploymentMode::SingleUser,
                acp: AcpConfig {
                    enabled: false,
                    bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
                    ..AcpConfig::default()
                },
                ..ah_rest_server::ServerConfig::default()
            },
        )
        .await;
        Self {
            harness,
            api_key,
            _objects_dir: objects_dir,
        }
    }

    fn url(&self) -> &str {
        &self.harness.rest_url
    }

    /// The version of every object the relay stores.
    async fn versions(&self) -> BTreeMap<String, i64> {
        let response: Value = reqwest::Client::new()
            .get(format!("{}/api/v1/vault/objects", self.url()))
            .header("Authorization", format!("ApiKey {}", self.api_key))
            .send()
            .await
            .expect("list relay objects")
            .json()
            .await
            .expect("relay listing JSON");
        response["objects"]
            .as_array()
            .expect("objects array")
            .iter()
            .map(|object| {
                (
                    object["objectId"].as_str().expect("objectId").to_string(),
                    object["version"].as_i64().expect("version"),
                )
            })
            .collect()
    }
}

/// The store of the module documentation: device A with acct-a and acct-b,
/// each a Claude setup token in conflict (changed on A, and the relay two
/// versions ahead of A's last push) and a Gemini login changed on A only.
async fn two_accounts_in_conflict() -> (env_snapshot::EnvSnapshot, Relay, Host) {
    let env = env_snapshot::EnvSnapshot::take();
    let relay = Relay::start().await;
    let a = Host::new();
    a.must(&["credentials", "init", "--device-name", "vp3-limit-a"], "");
    a.register(&relay);
    for account in ["acct-a", "acct-b"] {
        a.mint_claude(account, 1);
        a.mint_gemini(account, 1);
    }
    a.push_json(&[]);

    let b = Host::copy_of(&a);
    for round in [2, 3] {
        for account in ["acct-a", "acct-b"] {
            b.mint_claude(account, round);
        }
        b.push_json(&[]);
    }

    for account in ["acct-a", "acct-b"] {
        a.mint_claude(account, 4);
        a.mint_gemini(account, 4);
    }
    (env, relay, a)
}

/// The push-direction lists of `report` name only objects `belongs` accepts.
fn only_objects(report: &Value, belongs: impl Fn(&str) -> bool, what: &str) {
    for list in PUSH_LISTS {
        for id in ids(&report[list]) {
            assert!(
                belongs(&id),
                "{what}: `{list}` names {id}, which is not an object it selects: {report}"
            );
        }
    }
}

/// Whether `id` is the account object `acct_<account>_<agent>` or one of its
/// credential entries or status objects.
fn of_agent_account(id: &str, account: &str, agent: &str) -> bool {
    id == ah_vault::object_id(account, agent) || id.contains(&format!("_{account}_{agent}_"))
}

/// `push --dry-run --account acct-a` (JSON and text) shows only acct-a's
/// pushed, conflicting and unchanged objects; the same dry-run without
/// `--account` shows acct-b's in each list (so the limit is what removes
/// them).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_push_dry_run_with_account_shows_only_that_accounts_objects() {
    let (_env, _relay, a) = two_accounts_in_conflict().await;
    let claude_a = ah_vault::object_id("acct-a", "claude");
    let claude_b = ah_vault::object_id("acct-b", "claude");
    let gemini_a = ah_vault::object_id("acct-a", "gemini");
    let gemini_b = ah_vault::object_id("acct-b", "gemini");

    // Without --account: both accounts in conflict, both Gemini logins pushed,
    // and an unchanged object of each account.
    let all = a.push_json(&["--dry-run"]);
    let conflicts = ids(&all["conflicts"]);
    let pushed = ids(&all["pushed"]);
    let unchanged = ids(&all["unchanged"]);
    assert!(
        conflicts.contains(&claude_a) && conflicts.contains(&claude_b),
        "the store has a conflict of each account: {all}"
    );
    assert!(
        pushed.contains(&gemini_a) && pushed.contains(&gemini_b),
        "the store has a pushed object of each account: {all}"
    );
    assert!(
        unchanged.iter().any(|id| of_account(id, "acct-a"))
            && unchanged.iter().any(|id| of_account(id, "acct-b")),
        "the store has an unchanged object of each account: {all}"
    );

    // --account acct-a: acct-a's objects only, in every push-direction list.
    let limited = a.push_json(&["--dry-run", "--account", "acct-a"]);
    only_objects(
        &limited,
        |id| of_account(id, "acct-a"),
        "push --dry-run --account acct-a",
    );
    assert!(
        ids(&limited["conflicts"]).contains(&claude_a)
            && ids(&limited["pushed"]).contains(&gemini_a)
            && ids(&limited["unchanged"]).iter().any(|id| of_account(id, "acct-a")),
        "acct-a's conflict, pushed and unchanged objects are still shown: {limited}"
    );

    let shown = a.dry_run_text(&["--account", "acct-a"]);
    let conflicts_line = shown
        .lines()
        .find(|line| line.contains("conflicts resolved (last-writer-wins):"))
        .unwrap_or_else(|| panic!("the text dry-run names its conflicts:\n{shown}"));
    assert!(
        conflicts_line.contains(&claude_a) && !conflicts_line.contains("acct-b"),
        "the text dry-run names acct-a's conflicts only:\n{shown}"
    );
    let expected_counts = format!(
        "pushed: {}  pulled: 0  conflicts: {}  unchanged: {}",
        ids(&limited["pushed"]).len(),
        ids(&limited["conflicts"]).len(),
        ids(&limited["unchanged"]).len()
    );
    assert!(
        shown.contains(&expected_counts),
        "the text dry-run counts acct-a's objects only ({expected_counts}):\n{shown}"
    );
}

/// The selector `<agent>:<name>` limits the preview to that one account
/// object (and its entries); a bare `<name>` covers it under every agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_push_dry_run_account_selector_forms() {
    let (_env, _relay, a) = two_accounts_in_conflict().await;
    let claude_a = ah_vault::object_id("acct-a", "claude");
    let gemini_a = ah_vault::object_id("acct-a", "gemini");

    let one = a.push_json(&["--dry-run", "--account", "claude:acct-a"]);
    only_objects(
        &one,
        |id| of_agent_account(id, "acct-a", "claude"),
        "push --dry-run --account claude:acct-a",
    );
    assert!(
        ids(&one["conflicts"]).contains(&claude_a),
        "claude:acct-a shows its conflict: {one}"
    );
    assert!(
        !ids(&one["pushed"]).contains(&gemini_a),
        "claude:acct-a does not show acct-a's Gemini login as pushed: {one}"
    );

    let every_agent = a.push_json(&["--dry-run", "--account", "acct-a"]);
    assert!(
        ids(&every_agent["conflicts"]).contains(&claude_a)
            && ids(&every_agent["pushed"]).contains(&gemini_a),
        "a bare acct-a covers its Claude and Gemini accounts: {every_agent}"
    );
}

/// `sync --status --account acct-a` applies the same limit to the push
/// direction; the pull direction is not limited (acct-b's newer relay copy
/// is still shown as pulled).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_sync_status_with_account_limits_the_push_direction() {
    let (_env, _relay, a) = two_accounts_in_conflict().await;
    let claude_a = ah_vault::object_id("acct-a", "claude");
    let claude_b = ah_vault::object_id("acct-b", "claude");

    let all = a.must_json(&[
        "credentials",
        "--json",
        "sync",
        "--status",
        "--server",
        RELAY_NAME,
    ]);
    assert!(
        ids(&all["conflicts"]).contains(&claude_b)
            && ids(&all["unchanged"]).iter().any(|id| of_account(id, "acct-b")),
        "without --account the status shows acct-b's conflict and unchanged objects: {all}"
    );

    let status = a.must_json(&[
        "credentials",
        "--json",
        "sync",
        "--status",
        "--server",
        RELAY_NAME,
        "--account",
        "acct-a",
    ]);
    only_objects(
        &status,
        |id| of_account(id, "acct-a"),
        "sync --status --account acct-a",
    );
    assert!(
        ids(&status["conflicts"]).contains(&claude_a),
        "the status shows acct-a's conflict: {status}"
    );
    assert!(
        ids(&status["pulled"]).contains(&claude_b),
        "the pull direction is not limited: acct-b's newer copy is shown as pulled: {status}"
    );
}

/// A real `push --account` neither uploads nor resolves another account's
/// objects: `claude:acct-a` leaves acct-a's Gemini login and every acct-b
/// object as they were, on the relay and on this device; a bare `acct-a`
/// then uploads acct-a's Gemini login and still leaves acct-b alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_push_with_account_leaves_other_accounts_alone() {
    let (_env, relay, a) = two_accounts_in_conflict().await;
    let claude_a = ah_vault::object_id("acct-a", "claude");
    let gemini_a = ah_vault::object_id("acct-a", "gemini");

    let relay_before = relay.versions().await;
    let local_before = a.local_versions();
    let untouched = |id: &String| of_account(id, "acct-b") || id == &gemini_a;
    assert!(
        relay_before.keys().any(|id| of_account(id, "acct-b"))
            && local_before.contains_key(&gemini_a),
        "the relay and this device hold acct-b's objects and acct-a's Gemini login: \
         {relay_before:?}"
    );
    // acct-b's Claude account is in conflict (the relay is ahead of this
    // device), so a push that ignored the limit would resolve it: the
    // version checks below would see that.
    let claude_b = ah_vault::object_id("acct-b", "claude");
    assert!(
        relay_before.get(&claude_b).copied().unwrap_or(0)
            > local_before.get(&claude_b).map_or(0, |version| *version as i64),
        "acct-b's Claude account is in conflict before the push: relay {relay_before:?}, \
         local {local_before:?}"
    );

    let report = a.push_json(&["--account", "claude:acct-a"]);
    for list in ["pushed", "conflicts", "pulled"] {
        for id in ids(&report[list]) {
            assert!(
                !untouched(&id),
                "push --account claude:acct-a lists {id} under `{list}`: {report}"
            );
        }
    }
    assert!(
        ids(&report["conflicts"]).contains(&claude_a),
        "push --account claude:acct-a resolves acct-a's conflict: {report}"
    );
    let relay_after = relay.versions().await;
    let local_after = a.local_versions();
    for (id, version) in relay_before.iter().filter(|(id, _)| untouched(id)) {
        assert_eq!(
            relay_after.get(id),
            Some(version),
            "the relay's {id} is not replaced by push --account claude:acct-a"
        );
    }
    for (id, version) in local_before.iter().filter(|(id, _)| untouched(id)) {
        assert_eq!(
            local_after.get(id),
            Some(version),
            "this device's {id} is not resolved by push --account claude:acct-a"
        );
    }
    assert!(
        relay_after.get(&claude_a) > relay_before.get(&claude_a)
            || local_after.get(&claude_a) != local_before.get(&claude_a),
        "acct-a's Claude conflict was resolved one way or the other"
    );

    let report = a.push_json(&["--account", "acct-a"]);
    for list in ["pushed", "conflicts", "pulled"] {
        for id in ids(&report[list]) {
            assert!(
                !of_account(&id, "acct-b"),
                "push --account acct-a lists {id} under `{list}`: {report}"
            );
        }
    }
    let relay_last = relay.versions().await;
    assert!(
        relay_last.get(&gemini_a) > relay_before.get(&gemini_a),
        "push --account acct-a uploads acct-a's Gemini login: {report}"
    );
    let local_last = a.local_versions();
    for (id, version) in relay_before.iter().filter(|(id, _)| of_account(id, "acct-b")) {
        assert_eq!(
            relay_last.get(id),
            Some(version),
            "the relay's {id} is not replaced by push --account acct-a"
        );
    }
    for (id, version) in local_before.iter().filter(|(id, _)| of_account(id, "acct-b")) {
        assert_eq!(
            local_last.get(id),
            Some(version),
            "this device's {id} is not resolved by push --account acct-a"
        );
    }
}
