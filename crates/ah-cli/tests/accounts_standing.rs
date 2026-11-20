// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah accounts disable|enable`, their `ah credentials` aliases, and the
//! standing on `ah accounts list|show` and `ah credentials list|status`
//! (milestone ASC3 of
//! `milestones/2026-11-15-Account-Standing-Commands.milestones.org`;
//! `specs/Account-Onboarding.md` § "`ah accounts disable` and `ah accounts
//! enable`", tests ASC-T-1, -2, -3, -4, -6 and -7; `specs/CLI/credentials.md`
//! § "ah credentials disable / enable").
//!
//! Every test runs the real `ah` binary in a namespace of its own
//! (`common/private_daemon.rs`: `AH_HOME`, the sockets, the daemon database,
//! `HOME` and the XDG directories under one temporary directory), with
//! `AH_DAEMON_INPROC` so that no command starts a daemon, and with
//! `AH_DEVICE_NAME` and `USER` fixed so the operator's actor is known. The
//! registry, the credential files, the vault and the event log are the real
//! files under that root, read back through the crates' own readers.
//!
//! The vault and hub test runs a real hub: `ah server start` on loopback with
//! SQLite and a named per-client API key (`common/account_limits_fleet.rs`'s
//! [`Hub`]), cataloged in the device's user configuration as its
//! `credentials.account-limits.sync-server`, so the standing route and its
//! database table are the production ones. A hub that cannot be reached is a
//! closed loopback port (`127.0.0.1:9`).
//!
//! # Mocks
//!
//! One, in the vault and hub test only: the vault relay
//! (`common/mock_vault_relay.rs`), the blind ciphertext store
//! `ah credentials sync` uploads to. Justification: the real relay lives in
//! the commercial platform workspace behind Postgres and platform auth, and is
//! not what the test is about; the test opens what it stored with the vault
//! key and asserts the standing record is in the account object `sync`
//! uploaded. Nothing else is replaced.
//!
//! No provider is contacted. Every account, device, key and token is an
//! invented fixture; the "secrets" in the credential files are markers that
//! the tests assert never reach any output or the event log.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/account_limits_fleet.rs"]
mod account_limits_fleet;
#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use account_limits_fleet::Hub;
use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_credentials::standing::{
    AccountStanding, StandingChange, StandingSource, StandingState, account_events_path,
    set_standing, standing_of,
};
use ah_credentials::{Account, AccountStatus, AgentSoftware, CredentialsConfig};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use private_daemon::PrivateDaemon;
use serde_json::{Value, json};

const MINUTE_MS: i64 = 60_000;
/// How long one `ah` command may take on a loaded host.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);
/// The device name and OS user the operator's actor is made of.
const DEVICE_NAME: &str = "asc-device";
const OS_USER: &str = "asc-user";
const ACTOR: &str = "asc-device/asc-user";
/// The marker "secret" in the credential files.
const SECRET_MARKER: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e";
/// Detail texts: they must reach the record and never the event log.
const DETAIL: &str = "card expired";
const DETAIL_2: &str = "card expired, owner renews by the 20th";
/// A detail in the shape of an Anthropic key (an invented one).
const SECRET_DETAIL: &str = "key sk-ant-api03-ASC3AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
/// A hub that cannot be reached: the discard port, closed on loopback.
const UNREACHABLE_HUB: &str = "[servers.hub]\nurl = \"http://127.0.0.1:9\"\nauth_mode = \
                               \"api_key\"\napi_key = \"asc3-unreachable-key\"\n\n\
                               [credentials.account-limits]\nsync-server = \"hub\"\n";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A retained per-test log; its path and size are printed when the test
/// fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!(
            "accounts-standing-{name}-{}-{}.log",
            std::process::id(),
            now_ms()
        ));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open log");
        writeln!(file, "{}", text.as_ref()).expect("append log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A finished `ah` command.
#[derive(Debug, Clone)]
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The one JSON object on stdout.
    #[track_caller]
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or_else(|error| {
            panic!(
                "stdout is not exactly one JSON value ({error}):\n{}",
                self.stdout
            )
        })
    }

    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// One device: a namespace of its own.
struct Device {
    daemon: PrivateDaemon,
    _root: tempfile::TempDir,
}

impl Device {
    fn new(prefix: &str) -> Self {
        // Short, under /tmp: socket paths must fit `SUN_LEN`.
        let root = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .expect("create the namespace directory");
        for dir in [
            "h",
            "xdg-config",
            "xdg-state",
            "xdg-data",
            "xdg-cache",
            "credentials",
        ] {
            std::fs::create_dir_all(root.path().join(dir)).expect("create a directory");
        }
        Self {
            daemon: PrivateDaemon::new(root.path()),
            _root: root,
        }
    }

    fn home(&self) -> &Path {
        self.daemon.home()
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home().join("credentials")
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(self.home().to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    /// Replace the user configuration (`$AH_HOME/config.toml`).
    fn set_user_config(&self, text: &str) {
        std::fs::write(self.home().join("config.toml"), text).expect("write the user config");
    }

    /// `ah <args>` to completion, with `env` added and `stdin` fed.
    async fn ah_with(
        &self,
        log: &TestLog,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Run {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        let home = self.home();
        for variable in ah_account_limits::api_collectors::BASE_URL_OVERRIDE_ENVS {
            command.env_remove(variable);
        }
        command
            .env("HOME", home.join("h"))
            .env("_AH_TEST_HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env("AGENT_BROWSER_PROFILES_DIR", home.join("browser-profiles"))
            .env("AH_DAEMON_INPROC", "1")
            .env("AH_DEVICE_NAME", DEVICE_NAME)
            .env("USER", OS_USER)
            .env_remove("USERNAME")
            .env_remove("AH_VAULT_PASSPHRASE")
            .env_remove("CREDENTIALS_DIRECTORY")
            .env_remove("RUST_LOG")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in env {
            command.env(name, value);
        }
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let mut child = command.spawn().expect("spawn ah");
        if let Some(text) = stdin {
            use tokio::io::AsyncWriteExt as _;
            let mut pipe = child.stdin.take().expect("stdin");
            pipe.write_all(text.as_bytes()).await.expect("write stdin");
            drop(pipe);
        }
        let output = tokio::time::timeout(COMMAND_TIMEOUT, child.wait_with_output())
            .await
            .unwrap_or_else(|_| panic!("`ah {args:?}` did not finish"))
            .expect("wait for ah");
        let run = Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah {} -> {:?}\n--- stdout\n{}--- stderr\n{}",
            args.join(" "),
            run.code,
            run.stdout,
            run.stderr
        ));
        // No output of any command ever carries the marker secret.
        assert!(
            !run.all().contains(SECRET_MARKER),
            "`ah {args:?}` printed a secret; see {}",
            log.path.display()
        );
        run
    }

    async fn ah(&self, log: &TestLog, args: &[&str]) -> Run {
        self.ah_with(log, args, &[], None).await
    }

    /// The registry's record of `claude:<name>`.
    async fn standing(&self, name: &str) -> AccountStanding {
        let registry =
            ah_credentials::storage::load_registry(&self.config()).await.expect("registry");
        let account = registry
            .find_account_by_name_and_agent(name, &AgentSoftware::Claude)
            .unwrap_or_else(|| panic!("claude:{name} is in the registry"));
        standing_of(account)
    }

    /// The event log's lines, parsed; empty when it does not exist yet. It
    /// is read where the library writes it (`account_events_path`).
    fn events(&self) -> Vec<Value> {
        let path = account_events_path(&self.config()).expect("event log path");
        assert!(
            path.starts_with(self.credentials_dir()),
            "{} is under the namespace's credentials directory",
            path.display()
        );
        match std::fs::read_to_string(&path) {
            Ok(text) => text
                .lines()
                .map(|line| serde_json::from_str(line).expect("an event line is JSON"))
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("read {}: {error}", path.display()),
        }
    }

    fn event_log_bytes(&self) -> Vec<u8> {
        std::fs::read(account_events_path(&self.config()).expect("path")).unwrap_or_default()
    }

    fn registry_bytes(&self) -> Vec<u8> {
        std::fs::read(self.credentials_dir().join("accounts.toml")).expect("read accounts.toml")
    }

    /// Every credential file (`keys/…`) of the namespace, by path.
    fn credential_files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        files_under(&self.credentials_dir().join("keys"))
    }

    /// Every vault object other than account entries (`acct_…`): the
    /// credential objects and their status, which hold or describe secrets.
    fn non_account_vault_objects(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        files_under(&self.credentials_dir().join("vault").join("objects"))
            .into_iter()
            .filter(|(path, _)| {
                !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("acct_"))
            })
            .collect()
    }
}

/// Assert that `after` holds exactly the files of `before`, byte for byte,
/// naming the paths that differ (never their content: the files hold
/// secrets).
#[track_caller]
fn assert_unchanged(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
    what: &str,
) {
    let differing: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    assert!(
        differing.is_empty(),
        "every {what} stays byte-identical; these changed: {differing:?}"
    );
}

fn files_under(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                found.insert(path, bytes);
            }
        }
    }
    found
}

/// Write the registry of `device`: `accounts`, each with a credential file
/// holding the marker (a Claude login).
async fn seed_accounts(device: &Device, accounts: &[Account]) {
    let config = device.config();
    let mut registry = ah_credentials::types::AccountRegistry::new();
    for account in accounts {
        registry.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save the registry");
    for account in accounts {
        ah_credentials::storage::write_account_credentials(
            &config,
            account,
            &json!({ "claudeAiOauth": {
                "accessToken": SECRET_MARKER,
                "refreshToken": format!("{SECRET_MARKER}-refresh"),
                "expiresAt": now_ms() + 6 * 60 * MINUTE_MS,
            }}),
            None,
            None,
        )
        .await
        .expect("write a credential file");
    }
}

fn claude(name: &str) -> Account {
    Account::new(name.to_string(), AgentSoftware::Claude)
}

/// The JSON `standing` object, checked field by field.
#[track_caller]
fn assert_standing_json(value: &Value, state: &str, detail: Option<&str>, source: Option<&str>) {
    assert_eq!(value["state"], state, "{value}");
    assert_eq!(value["detail"].as_str(), detail, "{value}");
    assert_eq!(value["source"].as_str(), source, "{value}");
    for key in ["state", "detail", "since_ms", "source", "actor"] {
        assert!(value.get(key).is_some(), "`{key}` is present: {value}");
    }
}

/// The events of `account` in `events`.
fn events_of<'a>(events: &'a [Value], account: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| event["account"] == account).collect()
}

// ---------------------------------------------------------------------------
// ASC-T-1, -2, -3, -4, -7
// ---------------------------------------------------------------------------

/// ASC-T-1 (disable records every field, enable clears it), ASC-T-2 (the
/// idempotent repeats change nothing and log nothing), ASC-T-3 (`active`,
/// `unknown` and a secret-looking detail are refused, changing nothing),
/// ASC-T-4 (enable refuses over a live automatic `suspended` and `--force`
/// overrides it with its own detail), ASC-T-7 (one audit event per change,
/// none for a no-op, never the detail text), the exit codes (`0`, `1`, `2`,
/// `3` with a hub that cannot be reached), the `ah credentials` aliases, and
/// no credential file touched by any of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_accounts_disable_enable_records_and_clears() {
    let log = TestLog::new("disable_enable");
    let device = Device::new("asc3-d-");
    let mut retired = claude("old");
    retired.status = AccountStatus::Retired;
    seed_accounts(&device, &[claude("work"), claude("spare"), retired]).await;
    let credential_files = device.credential_files();
    assert!(
        credential_files
            .values()
            .any(|bytes| String::from_utf8_lossy(bytes).contains(SECRET_MARKER)),
        "the fixture's credential files hold the marker: {:?}",
        credential_files.keys()
    );
    assert!(device.events().is_empty(), "no event before any change");

    // ASC-T-1: disable records every field.
    let before = now_ms();
    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work",
                "--reason",
                "payment_expired",
                "--detail",
                DETAIL,
                "--json",
            ],
        )
        .await;
    let after = now_ms();
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["account"], "claude:work", "{out}");
    assert_eq!(out["action"], "disable", "{out}");
    assert_eq!(out["changed"], true, "{out}");
    assert_standing_json(
        &out["standing"],
        "payment_expired",
        Some(DETAIL),
        Some("operator"),
    );
    assert_eq!(out["standing"]["actor"], ACTOR, "{out}");
    assert_standing_json(&out["previous"], "active", None, None);
    // No vault, no hub configured: nothing to seal or share, and no exit 3.
    assert_eq!(out["vault"], "no_vault", "{out}");
    assert_eq!(out["hub"], "no_hub", "{out}");
    let disabled = device.standing("work").await;
    assert_eq!(disabled.state, StandingState::PaymentExpired);
    assert_eq!(disabled.detail, DETAIL);
    assert_eq!(disabled.source, Some(StandingSource::Operator));
    assert_eq!(disabled.actor, ACTOR);
    assert!(
        (before..=after).contains(&disabled.since_ms),
        "since {} in {before}..={after}",
        disabled.since_ms
    );
    assert_eq!(out["standing"]["since_ms"], disabled.since_ms, "{out}");
    let events = device.events();
    assert_eq!(events.len(), 1, "one event for the change: {events:?}");
    let event = &events[0];
    assert_eq!(
        event,
        &json!({
            "event": "account.standing.changed",
            "account": "claude:work",
            "from": "active",
            "to": "payment_expired",
            "source": "operator",
            "actor": ACTOR,
            "at": event["at"],
        }),
        "the event's fields, and nothing else"
    );
    assert!(
        (before..=after).contains(&event["at"].as_i64().expect("at is Unix ms")),
        "{event}"
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(account_events_path(&device.config()).expect("path"))
            .expect("the event log exists")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the event log is private: {mode:o}");
    }

    // ASC-T-2: the same disable again changes nothing and logs nothing.
    let registry = device.registry_bytes();
    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work",
                "--reason",
                "payment_expired",
                "--detail",
                DETAIL,
                "--json",
            ],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], false, "{out}");
    assert_eq!(
        out["standing"]["since_ms"], disabled.since_ms,
        "no new since: {out}"
    );
    assert_eq!(device.registry_bytes(), registry, "a no-op writes nothing");
    assert_eq!(device.events().len(), 1, "a no-op appends no event");
    // Its text form says so.
    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work",
                "--reason",
                "payment_expired",
                "--detail",
                DETAIL,
            ],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(
        run.stdout.contains("already payment_expired"),
        "{}",
        run.stdout
    );
    assert_eq!(device.events().len(), 1);

    // A different detail replaces the record and keeps one history line.
    let run = device
        .ah(
            &log,
            &[
                "credentials",
                "--json",
                "disable",
                "claude:work",
                "--reason",
                "payment_expired",
                "--detail",
                DETAIL_2,
            ],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert_eq!(run.json()["changed"], true);
    let replaced = device.standing("work").await;
    assert_eq!(replaced.detail, DETAIL_2);
    assert!(
        replaced.since_ms > disabled.since_ms,
        "a replacement is a new since"
    );
    let events = device.events();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1]["from"], "payment_expired");
    assert_eq!(events[1]["to"], "payment_expired");

    // ASC-T-3: refused reasons and a secret-looking detail change nothing
    // (exit 1); an unknown account is exit 1; a retired one is refused (2).
    let registry = device.registry_bytes();
    let event_log = device.event_log_bytes();
    for (args, code, says) in [
        (
            vec![
                "accounts", "disable", "work", "--reason", "active", "--json",
            ],
            1,
            "not a reason",
        ),
        (
            vec![
                "accounts", "disable", "work", "--reason", "unknown", "--json",
            ],
            1,
            "not a reason",
        ),
        (
            vec![
                "credentials",
                "disable",
                "work",
                "--reason",
                "paused",
                "--json",
            ],
            1,
            "the reasons are",
        ),
        (
            vec![
                "accounts",
                "disable",
                "work",
                "--detail",
                SECRET_DETAIL,
                "--json",
            ],
            1,
            "must not hold a secret",
        ),
        (
            vec!["accounts", "disable", "nobody", "--json"],
            1,
            "not found",
        ),
        (vec!["accounts", "disable", "old", "--json"], 2, "retired"),
        (vec!["accounts", "enable", "old", "--json"], 2, "retired"),
    ] {
        let run = device.ah(&log, &args).await;
        assert_eq!(run.code, Some(code), "{args:?}: {}", run.all());
        assert!(run.stderr.contains(says), "{args:?}: {}", run.stderr);
        let out = run.json();
        assert_eq!(out["changed"], false, "{args:?}: {out}");
        assert_eq!(out["error"]["code"], code, "{args:?}: {out}");
        assert!(
            !run.all().contains("ASC3AAAA"),
            "a refused detail is never echoed: {}",
            run.all()
        );
        assert_eq!(
            device.registry_bytes(),
            registry,
            "{args:?} changed the registry"
        );
        assert_eq!(
            device.event_log_bytes(),
            event_log,
            "{args:?} appended an event"
        );
    }

    // ASC-T-1: enable clears the state and the detail.
    let run = device.ah(&log, &["accounts", "enable", "work", "--json"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], true, "{out}");
    assert_standing_json(&out["standing"], "active", None, Some("operator"));
    let enabled = device.standing("work").await;
    assert!(enabled.is_active());
    assert!(enabled.detail.is_empty());
    assert!(enabled.since_ms > replaced.since_ms);
    // ASC-T-2: enabling an active account is a no-op.
    let registry = device.registry_bytes();
    let run = device.ah(&log, &["credentials", "enable", "work", "--json"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert_eq!(run.json()["changed"], false);
    assert_eq!(device.registry_bytes(), registry);
    assert_eq!(
        device.events().len(),
        3,
        "the enable and nothing for the no-op"
    );

    // ASC-T-4: an automatic source's live `suspended` (as MRP16's sources
    // write it, through the library) refuses a plain enable, naming the
    // source; `--force` overrides it and records why.
    let read_at = now_ms() - 5 * MINUTE_MS;
    let write = set_standing(
        &device.config(),
        "work",
        AgentSoftware::Claude,
        StandingChange {
            state: StandingState::Suspended,
            detail: String::new(),
            source: StandingSource::UsageBody,
            actor: String::new(),
        },
        read_at,
    )
    .await
    .expect("record an automatic read");
    assert!(write.changed);
    let automatic = device.standing("work").await;
    assert_eq!(automatic.source, Some(StandingSource::UsageBody));
    assert!(automatic.since_ms >= read_at && automatic.since_ms > now_ms() - 60 * MINUTE_MS);
    let registry = device.registry_bytes();
    let event_log = device.event_log_bytes();
    let run = device.ah(&log, &["credentials", "enable", "work", "--json"]).await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    assert!(
        run.stderr.contains("usage_body") && run.stderr.contains("suspended"),
        "the refusal names the source and the state: {}",
        run.stderr
    );
    assert!(run.stderr.contains("--force"), "{}", run.stderr);
    assert_eq!(
        device.registry_bytes(),
        registry,
        "a refused enable writes nothing"
    );
    assert_eq!(device.event_log_bytes(), event_log);
    let run = device.ah(&log, &["accounts", "enable", "work", "--force", "--json"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], true);
    assert_standing_json(
        &out["standing"],
        "active",
        Some("forced over suspended"),
        Some("operator"),
    );
    let forced = device.standing("work").await;
    assert!(forced.is_active());
    assert_eq!(forced.detail, "forced over suspended");
    assert_eq!(forced.actor, ACTOR);

    // An automatic read older than one health window is not live: a plain
    // enable clears it (`spare` has no record yet, so the old `since` is kept).
    set_standing(
        &device.config(),
        "spare",
        AgentSoftware::Claude,
        StandingChange {
            state: StandingState::Suspended,
            detail: String::new(),
            source: StandingSource::Fault403,
            actor: String::new(),
        },
        now_ms() - 2 * 60 * MINUTE_MS,
    )
    .await
    .expect("record an old automatic read");
    let run = device.ah(&log, &["accounts", "enable", "spare", "--json"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert_standing_json(&run.json()["standing"], "active", None, Some("operator"));

    // ASC-T-7: one event per change, with the right transitions, and no
    // detail text anywhere in the log.
    let events = device.events();
    let transitions: Vec<(String, String, String)> = events
        .iter()
        .map(|event| {
            (
                event["account"].as_str().unwrap_or_default().to_string(),
                event["from"].as_str().unwrap_or_default().to_string(),
                event["to"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let expected: Vec<(String, String, String)> = [
        ("claude:work", "active", "payment_expired"),
        ("claude:work", "payment_expired", "payment_expired"),
        ("claude:work", "payment_expired", "active"),
        ("claude:work", "active", "suspended"),
        ("claude:work", "suspended", "active"),
        ("claude:spare", "active", "suspended"),
        ("claude:spare", "suspended", "active"),
    ]
    .iter()
    .map(|(a, f, t)| (a.to_string(), f.to_string(), t.to_string()))
    .collect();
    assert_eq!(transitions, expected, "{events:?}");
    assert_eq!(events[3]["source"], "usage_body");
    assert_eq!(events[3]["actor"], "");
    for event in &events {
        let mut keys: Vec<&str> =
            event.as_object().expect("an object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["account", "actor", "at", "event", "from", "source", "to"],
            "{event}"
        );
    }
    let text = String::from_utf8(device.event_log_bytes()).expect("UTF-8 log");
    for detail in [DETAIL, DETAIL_2, "forced over", "ASC3AAAA", SECRET_MARKER] {
        assert!(
            !text.contains(detail),
            "the event log holds {detail:?}:\n{text}"
        );
    }
    assert_eq!(events_of(&events, "claude:old").len(), 0);

    // Exit 3: a configured hub that cannot be reached. The change is applied
    // here and reported as not yet shared.
    device.set_user_config(UNREACHABLE_HUB);
    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work",
                "--reason",
                "suspended",
                "--json",
            ],
        )
        .await;
    assert_eq!(run.code, Some(3), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], true, "{out}");
    assert_eq!(out["hub"], "not_yet_shared", "{out}");
    assert!(run.stderr.contains("not yet shared"), "{}", run.stderr);
    assert_eq!(
        device.standing("work").await.state,
        StandingState::Suspended
    );
    assert_eq!(
        device.events().len(),
        events.len() + 1,
        "the change is logged"
    );
    // The same request again is a no-op, which contacts no hub: exit 0.
    let run = device
        .ah(
            &log,
            &["credentials", "disable", "work", "--reason", "suspended"],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    // The text form of exit 3.
    let run = device.ah(&log, &["accounts", "enable", "work"]).await;
    assert_eq!(run.code, Some(3), "{}", run.all());
    assert!(run.stdout.contains("Enabled claude:work"), "{}", run.stdout);
    assert!(run.stdout.contains("not yet shared"), "{}", run.stdout);

    // Nothing of it touched a credential file.
    assert_unchanged(
        &credential_files,
        &device.credential_files(),
        "credential file",
    );
}

// ---------------------------------------------------------------------------
// ASC-T-6
// ---------------------------------------------------------------------------

/// One window as the proxy's sink writes it.
async fn record_window(
    database: &Database,
    account_id: &str,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: f64,
    reset_at_ms: i64,
) {
    let observed_at_ms = now_ms() - 2 * MINUTE_MS;
    let observation = WindowObservation {
        values: WindowValues {
            account_id: account_id.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms: Some(reset_at_ms),
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "dev-asc3-proxy-fixture".into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    };
    AccountLimitStore::new(database.pool())
        .record_observation(DEFAULT_TENANT_ID, &observation, None, now_ms())
        .await
        .expect("record a window");
}

/// The line of `account_id` in a table or list on `stdout`.
#[track_caller]
fn line_of<'a>(stdout: &'a str, needle: &str) -> &'a str {
    stdout
        .lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle:?} in\n{stdout}"))
}

/// Where the first `count` space-separated cells of `row` start (in
/// characters): a cell starts at the row's first character and at every
/// non-space character after a space.
fn column_starts(row: &str, count: usize) -> Vec<usize> {
    let mut previous = ' ';
    let mut starts = Vec::new();
    for (index, character) in row.chars().enumerate() {
        if character != ' ' && previous == ' ' {
            starts.push(index);
        }
        previous = character;
    }
    starts.truncate(count);
    starts
}

/// The `accounts` entry of `account_id` in `ah credentials status --json`.
#[track_caller]
fn status_entry<'a>(list: &'a Value, account_id: &str) -> &'a Value {
    list["accounts"]
        .as_array()
        .and_then(|accounts| accounts.iter().find(|account| account["account_id"] == account_id))
        .unwrap_or_else(|| panic!("{account_id} in {list}"))
}

/// ASC-T-6: `ah accounts list|show` and `ah credentials list|status` show the
/// state and its reason, `--json` adds `standing`, and a non-active account
/// never reads as available and has no "available in" time, while the same
/// views show the active account as available.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_standing_shown_by_list_show_and_json() {
    let log = TestLog::new("shown");
    let device = Device::new("asc3-s-");
    seed_accounts(
        &device,
        &[claude("work-a"), claude("work-b"), claude("work-c")],
    )
    .await;
    // Both accounts have windows: work-a is held at its weekly limit for 22
    // minutes (so "in 22m"), work-b is free ("now").
    let database =
        Database::open_sqlite_path(&device.home().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("create the daemon database");
    let now = now_ms();
    record_window(
        &database,
        "claude:work-a",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        30.0,
        now + 60 * MINUTE_MS,
    )
    .await;
    record_window(
        &database,
        "claude:work-a",
        WindowKind::Weekly,
        WindowStatus::Limited,
        100.0,
        now + 22 * MINUTE_MS,
    )
    .await;
    record_window(
        &database,
        "claude:work-b",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        10.0,
        now + 60 * MINUTE_MS,
    )
    .await;

    // Before: work-a is available in 22 minutes, work-b now. This is what
    // the assertions below must not see for a disabled account.
    let run = device.ah(&log, &["credentials", "status"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let row = line_of(&run.stdout, "work-a");
    assert!(
        row.contains("in 2"),
        "work-a is available in ~22m before: {row}"
    );
    assert!(
        line_of(&run.stdout, "work-b").contains("now"),
        "{}",
        run.stdout
    );

    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work-a",
                "--reason",
                "payment_expired",
                "--detail",
                DETAIL,
            ],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let line = format!(
        "payment_expired since {}",
        chrono::Utc::now().format("%b %-d")
    );
    let full = format!("{line}, by operator: {DETAIL}");

    // The widest state, so the list's columns must make room for it.
    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work-c",
                "--reason",
                "credential_revoked",
            ],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());

    // `ah accounts list`, text and JSON.
    let run = device.ah(&log, &["accounts", "list"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let row = line_of(&run.stdout, "claude:work-a");
    assert!(row.contains(&full), "{row}");
    assert!(!row.contains(" active "), "never `active`: {row}");
    assert!(
        line_of(&run.stdout, "claude:work-b").contains("active"),
        "{}",
        run.stdout
    );
    assert!(
        line_of(&run.stdout, "claude:work-c").contains(" credential_revoked "),
        "{}",
        run.stdout
    );
    // The account, status and kind columns start at the same place on every
    // row, `payment_expired` and `credential_revoked` included.
    let columns: Vec<Vec<usize>> = ["claude:work-a", "claude:work-b", "claude:work-c"]
        .iter()
        .map(|account| column_starts(line_of(&run.stdout, account), 3))
        .collect();
    assert!(
        columns.iter().all(|starts| starts.len() == 3 && *starts == columns[0]),
        "misaligned columns {columns:?} in\n{}",
        run.stdout
    );
    let run = device.ah(&log, &["accounts", "list", "--json"]).await;
    let list = run.json();
    let entry = list
        .as_array()
        .and_then(|accounts| {
            accounts.iter().find(|account| account["accountId"] == "claude:work-a")
        })
        .expect("work-a listed");
    assert_eq!(entry["status"], "payment_expired", "{entry}");
    assert_standing_json(
        &entry["standing"],
        "payment_expired",
        Some(DETAIL),
        Some("operator"),
    );
    assert_eq!(entry["standing"]["actor"], ACTOR);
    assert!(entry["standing"]["since_ms"].as_i64().is_some(), "{entry}");
    let other = list
        .as_array()
        .and_then(|accounts| {
            accounts.iter().find(|account| account["accountId"] == "claude:work-b")
        })
        .expect("work-b listed");
    assert_eq!(other["status"], "active", "{other}");
    assert_standing_json(&other["standing"], "active", None, None);

    // `ah accounts show`.
    let run = device.ah(&log, &["accounts", "show", "work-a", "--json"]).await;
    let shown = run.json();
    assert_eq!(shown["status"], "payment_expired", "{shown}");
    assert_eq!(shown["standingLine"], full.as_str(), "{shown}");
    assert_standing_json(
        &shown["standing"],
        "payment_expired",
        Some(DETAIL),
        Some("operator"),
    );
    let run = device.ah(&log, &["accounts", "show", "claude:work-a"]).await;
    assert!(run.stdout.contains(&full), "{}", run.stdout);

    // `ah credentials list`, text, compact and JSON.
    let run = device.ah(&log, &["credentials", "list"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let row = line_of(&run.stdout, "work-a ");
    assert!(row.contains(&full), "{row}");
    assert!(!row.contains("active"), "{row}");
    assert!(
        line_of(&run.stdout, "work-b ").contains("active"),
        "{}",
        run.stdout
    );
    let run = device.ah(&log, &["credentials", "--compact", "list"]).await;
    assert!(
        line_of(&run.stdout, "work-a").contains("[payment_expired"),
        "{}",
        run.stdout
    );
    let run = device.ah(&log, &["credentials", "--json", "list"]).await;
    let list = run.json();
    let entry = list["accounts"]
        .as_array()
        .and_then(|accounts| accounts.iter().find(|account| account["name"] == "work-a"))
        .expect("work-a listed");
    assert_standing_json(
        &entry["standing"],
        "payment_expired",
        Some(DETAIL),
        Some("operator"),
    );
    let other = list["accounts"]
        .as_array()
        .and_then(|accounts| accounts.iter().find(|account| account["name"] == "work-b"))
        .expect("work-b listed");
    assert_standing_json(&other["standing"], "active", None, None);

    // `ah credentials status`: the table, the single view and JSON.
    let run = device.ah(&log, &["credentials", "status"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let row = line_of(&run.stdout, "work-a");
    assert!(row.contains("no: payment_expired since"), "{row}");
    assert!(
        !row.contains("in 2") && !row.contains("now"),
        "no availability: {row}"
    );
    assert!(
        line_of(&run.stdout, "work-b").contains("now"),
        "{}",
        run.stdout
    );
    let run = device.ah(&log, &["credentials", "status", "claude:work-a"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let available = line_of(&run.stdout, "Available");
    assert!(available.contains(&format!("no: {full}")), "{available}");
    assert!(
        line_of(&run.stdout, "Standing").contains(&full),
        "{}",
        run.stdout
    );
    let run = device.ah(&log, &["credentials", "status", "--json"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let list = run.json();
    let entry = status_entry(&list, "claude:work-a");
    assert_standing_json(
        &entry["standing"],
        "payment_expired",
        Some(DETAIL),
        Some("operator"),
    );
    assert_eq!(entry["availability"]["state"], "unavailable", "{entry}");
    assert!(
        entry["availability"]["available_at_ms"].is_null(),
        "{entry}"
    );
    assert_eq!(
        entry["availability"]["reason"], "payment_expired",
        "{entry}"
    );
    let other = status_entry(&list, "claude:work-b");
    assert_eq!(other["availability"]["state"], "now", "{other}");
    assert_standing_json(&other["standing"], "active", None, None);
}

// ---------------------------------------------------------------------------
// The vault object and the hub (the ASC2 review's gap)
// ---------------------------------------------------------------------------

const PASSPHRASE: &str = "asc3-vault-passphrase";
/// The invented setup token the vault's account object holds.
const TOKEN: &str = "sk-ant-oat01-ASC3-INVENTED-SETUP-TOKEN-0123456789abcdef";
/// The invented refresh token of a Claude login only the first device holds.
const SOLO_REFRESH: &str = "fake-claude-refresh-asc3-solo-0001";
/// The device's invented per-client API key at the hub.
const HUB_KEY: &str = "asc3-invented-hub-key-workstation-9f2c";

/// The standing the hub stores for `account_id`, read back through the
/// route (`POST /api/v1/account-limits/standings` with no records answers
/// every stored record).
async fn hub_standing(hub: &Hub, account_id: &str) -> Option<Value> {
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/account-limits/standings", hub.url()))
        .header("Authorization", format!("ApiKey {HUB_KEY}"))
        .json(&json!({ "records": [] }))
        .send()
        .await
        .expect("reach the hub");
    assert!(response.status().is_success(), "{}", response.status());
    let answer: Value = response.json().await.expect("the hub's answer");
    answer["records"]
        .as_array()
        .and_then(|records| records.iter().find(|record| record["account_id"] == account_id))
        .map(|record| record["standing"].clone())
}

/// The account object `acct_work_claude` of the device's local vault,
/// opened.
fn local_account_object(device: &Device) -> Value {
    let mut vault = ah_vault::Vault::open(device.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock the vault");
    let bytes = vault
        .open_object(&ah_vault::object_id("work", "claude"))
        .expect("open the object");
    serde_json::from_slice(&bytes).expect("the object is JSON")
}

/// The account object `acct_work_claude` the relay stores, opened with the
/// vault key.
fn relay_account_object(
    device: &Device,
    relay: &mock_vault_relay::MockVaultRelay,
) -> Option<Value> {
    relay_account_object_of(device, relay, "work")
}

/// The account object `acct_<name>_claude` the relay stores, opened with
/// the vault key of `device`.
fn relay_account_object_of(
    device: &Device,
    relay: &mock_vault_relay::MockVaultRelay,
    name: &str,
) -> Option<Value> {
    use ah_vault_sync_client::objectkind::{WireObject, decode};
    let mut vault = ah_vault::Vault::open(device.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock the vault");
    let (_, ciphertext) = relay.stored_objects().remove(&ah_vault::object_id(name, "claude"))?;
    match decode(&ciphertext).expect("decode the relay's object") {
        WireObject::Personal(object) => {
            Some(serde_json::from_slice(&vault.open_sealed_object(&object).ok()?).expect("JSON"))
        }
        WireObject::Shared(_) => None,
    }
}

/// The ASC2 review's gap, through the binary: the record reaches the
/// account's vault object and the hub's database (a) through `ah credentials
/// sync`, which seals every record into the account objects it publishes and
/// shares every record with the hub, after a `disable` made with the vault
/// locked and the hub unreachable (exit 3), and (b) through `enable` itself,
/// which seals the record into the local vault object and shares it at
/// once. No credential object of the vault and no credential file changes.
/// And (c) a record set on a second device of the vault, for an account
/// whose secret only the first device holds, reaches the account object
/// through that device's next sync (the publish's own seal).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_standing_reaches_the_vault_object_and_the_hub() {
    let log = TestLog::new("vault_hub");
    let hub = Hub::start(&[("asc3-ws", HUB_KEY)], Vec::new(), &[]).await;
    let relay = mock_vault_relay::MockVaultRelay::start().await;
    let device = Device::new("asc3-v-");
    let unlocked = [("AH_VAULT_PASSPHRASE", PASSPHRASE)];

    // A vault device with one sealed account (`claude:work`, a setup token).
    let run = device
        .ah_with(
            &log,
            &["credentials", "init", "--device-name", DEVICE_NAME],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let run = device
        .ah_with(
            &log,
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                "work",
                "--from-stdin",
            ],
            &unlocked,
            Some(&format!("{TOKEN}\n")),
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(!run.all().contains(TOKEN));
    let object = local_account_object(&device);
    assert!(
        object.to_string().contains(TOKEN),
        "the account object holds the token"
    );
    assert!(
        object["account"].get("standing").is_none_or(Value::is_null),
        "no standing before: {object}"
    );
    mock_vault_relay::write_session(device.home(), &relay.base_url);

    // (a) Disable with the vault locked and the hub unreachable: applied in
    // the registry only, exit 3.
    device.set_user_config(UNREACHABLE_HUB);
    let credential_files = device.credential_files();
    let vault_objects = device.non_account_vault_objects();
    let run = device
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "work",
                "--reason",
                "payment_expired",
                "--detail",
                DETAIL,
                "--json",
            ],
        )
        .await;
    assert_eq!(run.code, Some(3), "{}", run.all());
    let out = run.json();
    assert_eq!(out["vault"], "locked", "{out}");
    assert_eq!(out["hub"], "not_yet_shared", "{out}");
    assert!(
        local_account_object(&device)["account"]
            .get("standing")
            .is_none_or(Value::is_null),
        "a locked vault is not written"
    );
    assert_unchanged(
        &vault_objects,
        &device.non_account_vault_objects(),
        "vault credential object",
    );
    assert_unchanged(
        &credential_files,
        &device.credential_files(),
        "credential file",
    );

    // The next sync, with the vault unlocked and the hub reachable, seals the
    // record into the object it uploads and shares it with the hub.
    device.set_user_config(&account_limits_fleet::workstation_config(
        &hub.url(),
        HUB_KEY,
    ));
    assert!(
        hub_standing(&hub, "claude:work").await.is_none(),
        "the hub has nothing yet"
    );
    let run = device
        .ah_with(
            &log,
            &["credentials", "--json", "sync", "--server", &relay.base_url],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(!run.all().contains("not yet shared"), "{}", run.all());
    let shared = hub_standing(&hub, "claude:work").await.expect("the hub stores the record");
    assert_eq!(shared["state"], "payment_expired", "{shared}");
    assert_eq!(shared["detail"], DETAIL, "{shared}");
    assert_eq!(shared["source"], "operator", "{shared}");
    let uploaded = relay_account_object(&device, &relay).expect("sync uploaded the account object");
    assert_eq!(
        uploaded["account"]["standing"]["state"], "payment_expired",
        "{uploaded}"
    );
    assert_eq!(
        uploaded["account"]["standing"]["detail"], DETAIL,
        "{uploaded}"
    );
    assert!(
        uploaded.to_string().contains(TOKEN),
        "the object keeps its token"
    );

    // (b) Enable: sealed into the local vault object and shared at once.
    let vault_objects = device.non_account_vault_objects();
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "work", "--json"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["vault"], "sealed", "{out}");
    assert_eq!(out["hub"], "shared", "{out}");
    let object = local_account_object(&device);
    assert_eq!(object["account"]["standing"]["state"], "active", "{object}");
    assert_eq!(
        object["account"]["standing"]["source"], "operator",
        "{object}"
    );
    assert!(
        object.to_string().contains(TOKEN),
        "the object keeps its token"
    );
    let shared = hub_standing(&hub, "claude:work").await.expect("the hub's record");
    assert_eq!(shared["state"], "active", "{shared}");
    assert_unchanged(
        &vault_objects,
        &device.non_account_vault_objects(),
        "vault credential object",
    );
    assert_unchanged(
        &credential_files,
        &device.credential_files(),
        "credential file",
    );

    // (c) An account whose secret only the first device holds (a Claude
    // login, which rotates: its entry is sealed without the secret), disabled
    // on a second device of the vault with its vault locked: the second
    // device's next unlocked sync seals the record into the account object it
    // uploads. This reaches the object only through the seal of
    // `vault_accounts::publish`: `vault_bridge` reseals the entries of the
    // accounts a device holds a secret of, and the second device holds none.
    let config = device.config();
    let mut solo = claude("solo");
    solo.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.push(solo.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save the registry");
    ah_credentials::storage::write_account_credentials(
        &config,
        &solo,
        &json!({ "claudeAiOauth": {
            "accessToken": format!("{SOLO_REFRESH}-access"),
            "refreshToken": SOLO_REFRESH,
            "expiresAt": 4_102_444_800_000_i64,
            "scopes": ["user:inference"],
            "subscriptionType": "max",
        }}),
        None,
        None,
    )
    .await
    .expect("write the login");
    let sync = [
        "credentials",
        "--json",
        "sync",
        "--server",
        relay.base_url.as_str(),
    ];
    let run = device.ah_with(&log, &sync, &unlocked, None).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(
        relay_account_object_of(&device, &relay, "solo").is_some(),
        "the first device records the login's account: {}",
        run.stdout
    );

    let second = Device::new("asc3-w-");
    {
        let generated = ah_vault::generate_device();
        let request = ah_vault::new_enrollment_request(&generated, "asc-second");
        let mut first = ah_vault::Vault::open(device.credentials_dir());
        first.unlock(PASSPHRASE).expect("unlock the first device's vault");
        let grant = first
            .approve_enrollment_grant(&request, &request.computed_fingerprint())
            .expect("approve the second device");
        first.lock();
        let mut joined = ah_vault::Vault::open(second.credentials_dir());
        joined.join_with_grant(generated, &grant, PASSPHRASE).expect("join the vault");
        joined.lock();
    }
    mock_vault_relay::write_session(second.home(), &relay.base_url);
    let run = second.ah_with(&log, &sync, &unlocked, None).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let listed = ah_credentials::storage::load_registry(&second.config())
        .await
        .expect("the second device's registry")
        .find_account_by_name_and_agent("solo", &AgentSoftware::Claude)
        .cloned()
        .expect("the second device lists the account from the vault");
    assert!(
        listed.is_metadata_entry(),
        "the second device holds no secret of it: {listed:?}"
    );
    assert!(
        second
            .credential_files()
            .values()
            .all(|bytes| !String::from_utf8_lossy(bytes).contains(SOLO_REFRESH)),
        "the login stays on the first device"
    );
    let run = second
        .ah(
            &log,
            &[
                "accounts",
                "disable",
                "claude:solo",
                "--reason",
                "suspended",
                "--json",
            ],
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["vault"], "locked", "{out}");
    assert_eq!(out["hub"], "no_hub", "{out}");
    let run = second.ah_with(&log, &sync, &unlocked, None).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let uploaded = relay_account_object_of(&second, &relay, "solo")
        .expect("the account object is on the relay");
    assert_eq!(
        uploaded["account"]["standing"]["state"], "suspended",
        "the second device's sync sealed its record: {uploaded}"
    );
    assert_eq!(
        uploaded["account"]["standing"]["actor"], ACTOR,
        "{uploaded}"
    );
    assert!(
        !uploaded.to_string().contains(SOLO_REFRESH),
        "the entry carries no secret of the login"
    );
    relay.stop().await;
}

// ---------------------------------------------------------------------------
// ASC-T-8, ASC-T-9: `enable --from-vault` (milestone ASC4, OB11)
// ---------------------------------------------------------------------------

const RESTORE_PASSPHRASE: &str = "asc4-vault-passphrase";
/// The invented setup tokens the vault's account objects hold. Each carries
/// [`SECRET_MARKER`], so every command's output is checked for them.
const RESTORE_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-restore-me-0123456789";
const ALIAS_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-via-credentials-01234";
const RETIRED_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-retired-0123456789ab";
/// The invented access token of the Google login of the identity case.
const GOOGLE_ACCESS: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-google-access";
/// The detail every restore writes (spec § Restore).
const RESTORED: &str = "restored from vault";
/// The alias the sealed object of `via-credentials` records.
const RESTORE_ALIAS: &str = "asc4-alias";

/// An unsigned JWT whose claims name the Google subject `sub` (decoded,
/// never verified, as the identity reader does).
fn google_id_token(sub: &str) -> String {
    use base64::Engine as _;
    let encode = |value: &Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(value).expect("encode a JWT part"))
    };
    format!(
        "{}.{}.fake-signature",
        encode(&json!({ "alg": "none" })),
        encode(&json!({ "iss": "https://accounts.google.com", "sub": sub }))
    )
}

/// A Google login (the Gemini CLI's `oauth_creds.json`) of subject `sub`.
fn google_login(sub: &str) -> Value {
    json!({
        "id_token": google_id_token(sub),
        "access_token": GOOGLE_ACCESS,
        "refresh_token": format!("{GOOGLE_ACCESS}-refresh"),
        "expiry_date": 4_102_444_800_000_i64,
    })
}

/// Everything a refused or previewed restore must leave byte-identical:
/// the registry, the event log, every vault file and every key file.
#[derive(Debug, PartialEq, Eq)]
struct RestoreState {
    registry: Vec<u8>,
    events: Vec<u8>,
    vault: BTreeMap<PathBuf, Vec<u8>>,
    keys: BTreeMap<PathBuf, Vec<u8>>,
}

impl RestoreState {
    fn of(device: &Device) -> Self {
        Self {
            registry: device.registry_bytes(),
            events: device.event_log_bytes(),
            vault: files_under(&device.credentials_dir().join("vault")),
            keys: device.credential_files(),
        }
    }

    /// Assert `device` is still in this state, naming what changed.
    #[track_caller]
    fn assert_kept(&self, device: &Device, what: &str) {
        let now = Self::of(device);
        assert!(
            now.registry == self.registry,
            "{what}: the registry is unchanged"
        );
        assert!(now.events == self.events, "{what}: no event is appended");
        assert_unchanged(&self.vault, &now.vault, &format!("vault file ({what})"));
        assert_unchanged(&self.keys, &now.keys, &format!("key file ({what})"));
    }
}

/// The `ah accounts list --json` entry of `account_id`, if listed.
async fn listed_account(device: &Device, log: &TestLog, account_id: &str) -> Option<Value> {
    let run = device.ah(log, &["accounts", "list", "--json"]).await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    run.json()
        .as_array()
        .expect("the list is an array")
        .iter()
        .find(|entry| entry["accountId"] == account_id)
        .cloned()
}

/// The vault objects of `device` whose file name starts with `prefix`.
fn vault_objects_named(device: &Device, prefix: &str) -> Vec<PathBuf> {
    files_under(&device.credentials_dir().join("vault").join("objects"))
        .into_keys()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .collect()
}

/// ASC-T-8 and ASC-T-9 through the real binary, with no mock: a vault made
/// by `ah credentials init`, three Claude setup-token accounts sealed into it
/// by `ah credentials mint`, and the account and credential objects of the
/// two-level model (`acct_<name>_claude` and its `cred_<name>_claude_…`, the
/// shape of the operator's `acct_<label>_claude.json`) recorded by the
/// publish `push` runs (`vault_accounts::publish`, called here without a
/// relay: nothing is uploaded). Then the registry "loses" the entries and
/// key files of those accounts while the vault keeps their objects, the
/// state of 2026-11-15. A Google login whose key file names another subject
/// than its sealed object is the identity case.
///
/// `--from-vault` refuses (exit 2, changing nothing) a locked vault, a
/// wrong passphrase, a missing object (naming `ah credentials pull`), a
/// retired object and an identity mismatch; refuses `--force` with it and
/// `--dry-run` without it as usage errors (1); previews with `--dry-run`
/// changing nothing; and restores the account with the provider, the kind
/// and the credential its sealed object states, standing
/// `active`/`restore`/`restored from vault`, one audit event, the record
/// sealed into the vault entry. A second run is a no-op. The `ah
/// credentials enable` alias restores too, an account named by an alias its
/// sealed object records. No command prints a secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_enable_from_vault_registers_a_sealed_unlisted_account() {
    let log = TestLog::new("from_vault");
    for token in [RESTORE_TOKEN, ALIAS_TOKEN, RETIRED_TOKEN, GOOGLE_ACCESS] {
        assert!(
            token.contains(SECRET_MARKER),
            "every output is checked for it"
        );
    }
    let device = Device::new("asc4-r-");
    let config = device.config();
    let unlocked = [("AH_VAULT_PASSPHRASE", RESTORE_PASSPHRASE)];

    // --- The fixture: sealed accounts, then a registry that lost them. ---
    let run = device
        .ah_with(
            &log,
            &["credentials", "init", "--device-name", DEVICE_NAME],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    for (name, token) in [
        ("restore-me", RESTORE_TOKEN),
        ("via-credentials", ALIAS_TOKEN),
        ("retired-one", RETIRED_TOKEN),
    ] {
        let run = device
            .ah_with(
                &log,
                &[
                    "credentials",
                    "mint",
                    "--provider",
                    "claude",
                    "--account",
                    name,
                    "--from-stdin",
                ],
                &unlocked,
                Some(&format!("{token}\n")),
            )
            .await;
        assert_eq!(run.code, Some(0), "{}", run.all());
    }
    let twin = Account::new("twin".to_string(), AgentSoftware::Gemini);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.push(twin.clone());
    // `via-credentials` is restored below by an alias its sealed object
    // records, as the other verbs accept a registry entry's alias.
    let aliased = {
        let entry = registry
            .accounts
            .iter_mut()
            .find(|account| account.name == "via-credentials")
            .expect("the minted entry");
        entry.aliases.push(RESTORE_ALIAS.to_string());
        entry.clone()
    };
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    ah_credentials::storage::write_account_credentials(
        &config,
        &twin,
        &google_login("asc4-google-subject-aaaa"),
        None,
        None,
    )
    .await
    .expect("write the Google login");
    {
        let mut vault = ah_vault::Vault::open(device.credentials_dir());
        vault.unlock(RESTORE_PASSPHRASE).expect("unlock the vault");
        // The Google login is sealed as `push` seals a registry entry before
        // it publishes (the minted ones were sealed by `mint`).
        ah_cli::credentials::vault_bridge::seal_account(
            &mut vault,
            &config,
            &twin,
            Some(RESTORE_PASSPHRASE),
        )
        .await
        .expect("seal the Google login");
        ah_cli::credentials::vault_bridge::seal_account(
            &mut vault,
            &config,
            &aliased,
            Some(RESTORE_PASSPHRASE),
        )
        .await
        .expect("seal the alias of via-credentials");
        let published = ah_cli::credentials::vault_accounts::publish(
            &mut vault,
            &config,
            Some(RESTORE_PASSPHRASE),
            &|_| true,
            ah_cli::credentials::vault_accounts::PublishOptions::default(),
        )
        .await
        .expect("record the accounts in the vault");
        vault.lock();
        log.line(format!(
            "published: {:?}; warnings: {:?}",
            published.published, published.warnings
        ));
        assert_eq!(
            published.published.len(),
            4,
            "every fixture account is recorded in the vault: {:?}",
            published.warnings
        );
    }
    let run = device
        .ah_with(
            &log,
            &["credentials", "retire", "claude:retired-one"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let lost = ["restore-me", "via-credentials", "retired-one"];
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for account in registry.accounts.iter().filter(|account| lost.contains(&account.name.as_str()))
    {
        let path = ah_credentials::storage::credential_file_path(
            &config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .expect("key path");
        if path.exists() {
            std::fs::remove_file(&path).expect("lose the key file");
        }
    }
    registry.accounts.retain(|account| !lost.contains(&account.name.as_str()));
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    // The registry's Google login now names another subject than the
    // object sealed for the same name.
    ah_credentials::storage::write_account_credentials(
        &config,
        &twin,
        &google_login("asc4-google-subject-bbbb"),
        None,
        None,
    )
    .await
    .expect("rewrite the Google login");

    // Vacuity guard: the objects are in the vault, the accounts are not
    // listed.
    for name in lost {
        assert_eq!(
            vault_objects_named(&device, &format!("acct_{name}_claude")).len(),
            1,
            "the account object of {name} is sealed"
        );
        assert!(
            listed_account(&device, &log, &format!("claude:{name}")).await.is_none(),
            "claude:{name} is unlisted before the restore"
        );
    }
    assert!(
        !vault_objects_named(&device, "cred_restore-me_claude").is_empty(),
        "the credential object of restore-me is sealed"
    );
    assert!(
        listed_account(&device, &log, "gemini:twin").await.is_some(),
        "the identity case has a registry entry"
    );

    // --- ASC-T-9: a locked vault is asked for, never guessed. ---
    let kept = RestoreState::of(&device);
    for args in [
        &["accounts", "enable", "restore-me", "--from-vault", "--json"][..],
        &[
            "accounts",
            "enable",
            "restore-me",
            "--from-vault",
            "--dry-run",
        ][..],
    ] {
        let run = device.ah(&log, args).await;
        assert_eq!(run.code, Some(2), "{}", run.all());
        assert!(run.stderr.contains("the vault is locked"), "{}", run.stderr);
        assert!(run.stderr.contains("AH_VAULT_PASSPHRASE"), "{}", run.stderr);
        kept.assert_kept(&device, "a locked vault");
    }
    let out = device
        .ah(
            &log,
            &["accounts", "enable", "restore-me", "--from-vault", "--json"],
        )
        .await
        .json();
    assert_eq!(out["error"]["code"], 2, "{out}");
    assert_eq!(out["changed"], false, "{out}");
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "restore-me", "--from-vault"],
            &[("AH_VAULT_PASSPHRASE", "asc4-not-the-passphrase")],
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    assert!(run.stderr.contains("did not unlock"), "{}", run.stderr);
    kept.assert_kept(&device, "a wrong passphrase");

    // --- Flags that do not combine: usage errors. ---
    for (args, needle) in [
        (
            &[
                "accounts",
                "enable",
                "restore-me",
                "--from-vault",
                "--force",
            ][..],
            "--force does not combine with --from-vault",
        ),
        (
            &["accounts", "enable", "restore-me", "--dry-run"][..],
            "needs --from-vault",
        ),
    ] {
        let run = device.ah_with(&log, args, &unlocked, None).await;
        assert_eq!(run.code, Some(1), "{}", run.all());
        assert!(run.stderr.contains(needle), "{}", run.stderr);
        kept.assert_kept(&device, needle);
    }

    // --- ASC-T-8 refusals: missing, retired, identity mismatch. ---
    let run = device
        .ah_with(
            &log,
            &[
                "credentials",
                "enable",
                "--from-vault",
                "never-sealed",
                "--json",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    let out = run.json();
    let message = out["error"]["message"].as_str().expect("a message");
    assert!(message.contains("no account object"), "{message}");
    assert!(message.contains("ah credentials pull"), "{message}");
    kept.assert_kept(&device, "a missing object");

    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "retired-one", "--from-vault"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    assert!(run.stderr.contains("retired"), "{}", run.stderr);
    kept.assert_kept(&device, "a retired object");

    let run = device
        .ah_with(
            &log,
            &[
                "accounts",
                "enable",
                "gemini:twin",
                "--from-vault",
                "--json",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    let out = run.json();
    let message = out["error"]["message"].as_str().expect("a message");
    assert!(message.contains("identities"), "{message}");
    kept.assert_kept(&device, "an identity mismatch");

    // --- --dry-run: prints what it would register, changes nothing. ---
    let run = device
        .ah_with(
            &log,
            &[
                "credentials",
                "--json",
                "enable",
                "--from-vault",
                "--dry-run",
                "restore-me",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["account"], "claude:restore-me", "{out}");
    assert_eq!(out["action"], "restore", "{out}");
    assert_eq!(out["changed"], false, "{out}");
    assert_standing_json(&out["standing"], "active", Some(RESTORED), Some("restore"));
    let preview = &out["restore"];
    assert_eq!(preview["dryRun"], true, "{out}");
    assert_eq!(preview["registered"], false, "{out}");
    assert_eq!(preview["object"], "acct_restore-me_claude", "{out}");
    assert_eq!(preview["provider"], "claude", "{out}");
    assert_eq!(
        preview["credentialKind"], "long-lived-issued-token",
        "{out}"
    );
    assert_eq!(preview["entry"], "credential", "{out}");
    assert_eq!(preview["credentialObjects"], 1, "{out}");
    kept.assert_kept(&device, "--dry-run --json");
    let run = device
        .ah_with(
            &log,
            &[
                "accounts",
                "enable",
                "restore-me",
                "--from-vault",
                "--dry-run",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(
        run.stdout.contains("Would restore claude:restore-me")
            && run.stdout.contains("long-lived-issued-token")
            && run.stdout.contains("nothing was changed"),
        "{}",
        run.stdout
    );
    kept.assert_kept(&device, "--dry-run");
    assert!(listed_account(&device, &log, "claude:restore-me").await.is_none());

    // --- The restore. ---
    let events_before = device.events();
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "restore-me", "--from-vault", "--json"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["account"], "claude:restore-me", "{out}");
    assert_eq!(out["action"], "restore", "{out}");
    assert_eq!(out["changed"], true, "{out}");
    assert_standing_json(&out["standing"], "active", Some(RESTORED), Some("restore"));
    assert_eq!(out["restore"]["registered"], true, "{out}");
    assert_eq!(out["restore"]["provider"], "claude", "{out}");
    assert_eq!(out["vault"], "sealed", "{out}");
    assert_eq!(out["hub"], "no_hub", "{out}");

    let entry = listed_account(&device, &log, "claude:restore-me")
        .await
        .expect("listed after the restore");
    assert_eq!(entry["agent"], "claude", "{entry}");
    assert_eq!(
        entry["credentialKind"], "long-lived-issued-token",
        "{entry}"
    );
    assert_eq!(entry["status"], "active", "{entry}");
    assert_standing_json(
        &entry["standing"],
        "active",
        Some(RESTORED),
        Some("restore"),
    );
    assert!(entry["standing"]["actor"].is_null(), "{entry}");
    let standing = device.standing("restore-me").await;
    assert_eq!(standing.source, Some(StandingSource::Restore));
    assert!(
        (now_ms() - standing.since_ms).abs() < 10 * MINUTE_MS,
        "since is now: {standing:?}"
    );
    // Usable as a pull leaves it: the credential is back in its key file.
    let restored = ah_credentials::storage::load_registry(&config)
        .await
        .expect("registry")
        .find_account_by_name_and_agent("restore-me", &AgentSoftware::Claude)
        .cloned()
        .expect("the entry");
    assert!(!restored.is_metadata_entry(), "{restored:?}");
    let credential = ah_credentials::storage::read_account_credentials(&config, &restored, None)
        .await
        .expect("the restored key file reads");
    assert!(
        credential.to_string().contains(RESTORE_TOKEN),
        "the key file holds the sealed token"
    );
    // One audit event, never the detail or a secret.
    let events = device.events();
    assert_eq!(events.len(), events_before.len() + 1, "{events:?}");
    let event = events.last().expect("the event");
    assert_eq!(event["event"], "account.standing.changed", "{event}");
    assert_eq!(event["account"], "claude:restore-me", "{event}");
    assert_eq!(event["to"], "active", "{event}");
    assert_eq!(event["source"], "restore", "{event}");
    assert!(event.get("detail").is_none(), "{event}");
    let event_log = String::from_utf8(device.event_log_bytes()).expect("utf-8");
    assert!(!event_log.contains(SECRET_MARKER) && !event_log.contains(RESTORED));
    // The record is sealed into the account's vault entry.
    {
        let mut vault = ah_vault::Vault::open(device.credentials_dir());
        vault.unlock(RESTORE_PASSPHRASE).expect("unlock");
        let bytes = vault
            .open_object(&ah_vault::object_id("restore-me", "claude"))
            .expect("open the account object");
        vault.lock();
        let object: Value = serde_json::from_slice(&bytes).expect("JSON");
        assert_eq!(
            object["account"]["standing"]["source"], "restore",
            "the vault entry carries the record"
        );
    }

    // A second run has nothing to restore.
    let registry_after = device.registry_bytes();
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "restore-me", "--from-vault", "--json"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], false, "{out}");
    assert_eq!(out["restore"]["registered"], false, "{out}");
    assert_eq!(
        device.registry_bytes(),
        registry_after,
        "the repeat writes nothing"
    );
    assert_eq!(device.events().len(), events.len(), "and logs nothing");

    // The `ah credentials` alias restores, in text, an account named by an
    // alias its sealed object records.
    let run = device
        .ah_with(
            &log,
            &["credentials", "enable", RESTORE_ALIAS, "--from-vault"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(
        run.stdout.contains("Restored claude:via-credentials")
            && run.stdout.contains(RESTORED)
            && run.stdout.contains("acct_via-credentials_claude"),
        "{}",
        run.stdout
    );
    let entry = listed_account(&device, &log, "claude:via-credentials")
        .await
        .expect("listed after the alias's restore");
    assert_eq!(
        entry["credentialKind"], "long-lived-issued-token",
        "{entry}"
    );
    let restored = ah_credentials::storage::load_registry(&config)
        .await
        .expect("registry")
        .find_account_by_name_and_agent("via-credentials", &AgentSoftware::Claude)
        .cloned()
        .expect("the entry");
    assert!(
        restored.has_alias(RESTORE_ALIAS),
        "the restored entry keeps the sealed alias: {restored:?}"
    );

    // A retired object stays refused after the registry's view of the vault
    // was recomputed by the restores.
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "retired-one", "--from-vault"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    assert!(run.stderr.contains("retired"), "{}", run.stderr);
}

/// The invented setup tokens of the lifecycle test's accounts (each carries
/// [`SECRET_MARKER`]).
const LIVE_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-live-one-0123456789";
const STALE_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-stale-envelope-01234";
const CRED_RETIRED_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-cred-retired-0123";
const REMOVED_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-removed-one-012345";
const MERGED_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-merged-away-012345";
const TARGET_TOKEN: &str = "sk-ant-oat01-ASC3MARKER-work-access-7d1e-asc4-merge-target-01234";

/// The id of the one credential entry the vault records for `claude:<name>`,
/// after checking that the account entry names it as the credential whose
/// secret it carries.
fn primary_credential_id(
    snapshot: &ah_credentials::vault_account::VaultSnapshot,
    name: &str,
) -> String {
    let account = snapshot.account(name, AgentSoftware::Claude).expect("the account entry");
    let credentials = snapshot.credentials_of(account);
    assert_eq!(credentials.len(), 1, "one credential of {name}");
    let id = credentials[0].credential.id.clone();
    assert_eq!(
        account.entry.as_ref().and_then(|meta| meta.primary_credential.as_deref()),
        Some(id.as_str()),
        "the account entry of {name} carries its credential's secret"
    );
    id
}

/// Every key file of `device` whose content holds `token`.
fn key_files_holding(device: &Device, token: &str) -> Vec<PathBuf> {
    device
        .credential_files()
        .into_iter()
        .filter(|(_, bytes)| String::from_utf8_lossy(bytes).contains(token))
        .map(|(path, _)| path)
        .collect()
}

/// The registry entry of `claude:<name>`, which must exist.
async fn registry_entry(device: &Device, name: &str) -> Account {
    ah_credentials::storage::load_registry(&device.config())
        .await
        .expect("registry")
        .find_account_by_name_and_agent(name, &AgentSoftware::Claude)
        .cloned()
        .unwrap_or_else(|| panic!("claude:{name} is in the registry"))
}

/// The ASC4 review's residuals, through the real binary: `--from-vault`
/// honours the vault's lifecycle of the account it restores and says what it
/// did not restore.
///
/// - A credential the vault retired is never written to a key file, both
///   when the account entry was re-derived by the retirement (`active, no
///   credential`) and when the account entry still carries the retired
///   secret (sealed again from its version before the retirement, the
///   disagreement a sync can deliver). The account is listed without a
///   secret, the report names the credential and `credential_not_active`,
///   and the way back (`ah credentials mint`).
/// - A sealed copy of a rotating login (Q60) is never materialized: listed
///   without a secret, reported `single_holder_login_not_distributed` with
///   the path the spec gives (`ah credentials add`), in text and `--json`.
/// - A removed and a merged object are refused (`2`), naming the removal and
///   the account it was merged into, changing nothing byte for byte.
/// - A hub that cannot be reached: the restore is applied here and exits
///   `3`, reported not yet shared.
/// - A credentials root with no vault: refused (`2`), changing nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_enable_from_vault_honours_the_vault_lifecycle() {
    let log = TestLog::new("from_vault_lifecycle");
    for token in [
        LIVE_TOKEN,
        STALE_TOKEN,
        CRED_RETIRED_TOKEN,
        REMOVED_TOKEN,
        MERGED_TOKEN,
        TARGET_TOKEN,
    ] {
        assert!(
            token.contains(SECRET_MARKER),
            "every output is checked for it"
        );
    }

    // --- No vault at all: refused, nothing changes. ---
    {
        let bare = Device::new("asc4-n-");
        seed_accounts(&bare, &[claude("local")]).await;
        let kept = RestoreState::of(&bare);
        assert!(kept.vault.is_empty(), "the store has no vault");
        let run = bare
            .ah_with(
                &log,
                &["accounts", "enable", "lost", "--from-vault", "--json"],
                &[("AH_VAULT_PASSPHRASE", RESTORE_PASSPHRASE)],
                None,
            )
            .await;
        assert_eq!(run.code, Some(2), "{}", run.all());
        let out = run.json();
        let message = out["error"]["message"].as_str().expect("a message");
        assert!(message.contains("has no vault"), "{message}");
        assert!(message.contains("nothing was changed"), "{message}");
        kept.assert_kept(&bare, "a store with no vault");
    }

    let device = Device::new("asc4-l-");
    let config = device.config();
    let unlocked = [("AH_VAULT_PASSPHRASE", RESTORE_PASSPHRASE)];

    // --- The fixture. ---
    let run = device
        .ah_with(
            &log,
            &["credentials", "init", "--device-name", DEVICE_NAME],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let minted = [
        ("live-one", LIVE_TOKEN),
        ("stale-envelope", STALE_TOKEN),
        ("cred-retired", CRED_RETIRED_TOKEN),
        ("removed-one", REMOVED_TOKEN),
        ("merged-away", MERGED_TOKEN),
        ("merge-target", TARGET_TOKEN),
    ];
    for (name, token) in minted {
        let run = device
            .ah_with(
                &log,
                &[
                    "credentials",
                    "mint",
                    "--provider",
                    "claude",
                    "--account",
                    name,
                    "--from-stdin",
                ],
                &unlocked,
                Some(&format!("{token}\n")),
            )
            .await;
        assert_eq!(run.code, Some(0), "{}", run.all());
    }
    // The two-level objects (what `push` publishes), and the version of
    // stale-envelope's account entry before its credential is retired.
    let (stale_id, retired_id, stale_before) = {
        let mut vault = ah_vault::Vault::open(device.credentials_dir());
        vault.unlock(RESTORE_PASSPHRASE).expect("unlock the vault");
        let published = ah_cli::credentials::vault_accounts::publish(
            &mut vault,
            &config,
            Some(RESTORE_PASSPHRASE),
            &|_| true,
            ah_cli::credentials::vault_accounts::PublishOptions::default(),
        )
        .await
        .expect("record the accounts in the vault");
        assert_eq!(
            published.published.len(),
            minted.len(),
            "every fixture account is recorded: {:?}",
            published.warnings
        );
        let snapshot =
            ah_cli::credentials::vault_accounts::read_snapshot(&mut vault).expect("snapshot");
        let stale_id = primary_credential_id(&snapshot, "stale-envelope");
        let retired_id = primary_credential_id(&snapshot, "cred-retired");
        let stale_before = vault
            .open_object(&ah_vault::object_id("stale-envelope", "claude"))
            .expect("open the account entry");
        vault.lock();
        (stale_id, retired_id, stale_before)
    };
    for (args, what) in [
        (
            vec![
                "credentials".to_string(),
                "retire".to_string(),
                format!("claude:stale-envelope/{stale_id}"),
            ],
            "retire stale-envelope's credential",
        ),
        (
            vec![
                "credentials".to_string(),
                "retire".to_string(),
                format!("claude:cred-retired/{retired_id}"),
            ],
            "retire cred-retired's credential",
        ),
        (
            vec![
                "credentials".to_string(),
                "remove".to_string(),
                "claude:removed-one".to_string(),
            ],
            "remove removed-one",
        ),
        (
            vec![
                "credentials".to_string(),
                "merge".to_string(),
                "claude:merged-away".to_string(),
                "--into".to_string(),
                "claude:merge-target".to_string(),
                "--same-account".to_string(),
            ],
            "merge merged-away",
        ),
    ] {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let run = device.ah_with(&log, &args, &unlocked, None).await;
        assert_eq!(run.code, Some(0), "{what}: {}", run.all());
    }
    {
        let mut vault = ah_vault::Vault::open(device.credentials_dir());
        vault.unlock(RESTORE_PASSPHRASE).expect("unlock the vault");
        // stale-envelope's account entry is sealed again from its version
        // before the retirement: live, carrying the retired secret, while
        // its credential entry says retired.
        vault
            .seal_personal_with_id(
                &ah_vault::object_id("stale-envelope", "claude"),
                &stale_before,
            )
            .expect("seal the earlier account entry");
        // A copy of a rotating login sealed for every device, as an `add`
        // before Q59 sealed one (no current command writes it).
        let mut rotating = Account::new("rotating-login".to_string(), AgentSoftware::Claude);
        rotating.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
        let payload = ah_credentials::RegistryVaultPayload::from_account(
            &rotating,
            json!({ "claudeAiOauth": {
                "accessToken": format!("{SECRET_MARKER}-rotating"),
                "refreshToken": format!("{SECRET_MARKER}-rotating-refresh"),
                "expiresAt": now_ms() + 6 * 60 * MINUTE_MS,
            }}),
            None,
        );
        assert!(payload.is_rotating(), "a single-holder login");
        vault
            .seal_personal_with_id(
                &ah_vault::object_id("rotating-login", "claude"),
                &payload.to_bytes().expect("encode"),
            )
            .expect("seal the rotating login");
        // Vacuity guard: the vault holds the disagreement the restore must
        // honour.
        let snapshot =
            ah_cli::credentials::vault_accounts::read_snapshot(&mut vault).expect("snapshot");
        vault.lock();
        let stale = snapshot.account("stale-envelope", AgentSoftware::Claude).expect("stale");
        assert!(
            !stale.tombstone && stale.credential.to_string().contains(STALE_TOKEN),
            "the account entry carries the retired secret"
        );
        let (credential, state) =
            snapshot.inactive_carried_credential(stale).expect("its credential is retired");
        assert_eq!(credential.credential.id, stale_id);
        assert_eq!(state, ah_credentials::vault_account::EntryState::Retired);
    }
    // The registry loses every fixture account.
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for account in &registry.accounts {
        for encrypted in [false, true] {
            let path = ah_credentials::storage::credential_file_path(
                &config,
                &account.name,
                &account.agent,
                encrypted,
            )
            .expect("key path");
            if path.exists() {
                std::fs::remove_file(&path).expect("lose the key file");
            }
        }
    }
    registry.accounts.clear();
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    for (name, token) in minted {
        assert!(
            listed_account(&device, &log, &format!("claude:{name}")).await.is_none(),
            "claude:{name} is unlisted before the restore"
        );
        assert!(key_files_holding(&device, token).is_empty());
    }

    // --- A removed and a merged object: refused, nothing changes. ---
    let kept = RestoreState::of(&device);
    let run = device
        .ah_with(
            &log,
            &[
                "accounts",
                "enable",
                "removed-one",
                "--from-vault",
                "--json",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    let message = run.json()["error"]["message"].as_str().expect("a message").to_string();
    assert!(message.contains("as removed (it was removed)"), "{message}");
    assert!(message.contains("nothing was changed"), "{message}");
    kept.assert_kept(&device, "a removed object");
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "claude:merged-away", "--from-vault"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(2), "{}", run.all());
    assert!(
        run.stderr.contains("merged into claude:merge-target"),
        "{}",
        run.stderr
    );
    kept.assert_kept(&device, "a merged object");

    // --- The account entry still carries a retired credential's secret. ---
    let run = device
        .ah_with(
            &log,
            &[
                "accounts",
                "enable",
                "stale-envelope",
                "--from-vault",
                "--json",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], true, "{out}");
    assert_eq!(out["restore"]["registered"], true, "{out}");
    assert_eq!(out["restore"]["entry"], "metadata", "{out}");
    let why = &out["restore"]["noCredential"];
    assert_eq!(why["code"], "credential_not_active", "{out}");
    let message = why["message"].as_str().expect("a message");
    assert!(message.contains("is retired in the vault"), "{message}");
    assert!(
        message.contains("ah credentials mint --provider claude --account stale-envelope"),
        "{message}"
    );
    assert!(
        key_files_holding(&device, STALE_TOKEN).is_empty(),
        "the retired secret is not written to any key file"
    );
    let entry = registry_entry(&device, "stale-envelope").await;
    assert!(
        entry.is_metadata_entry(),
        "listed without a secret: {entry:?}"
    );
    assert_eq!(
        device.standing("stale-envelope").await.source,
        Some(StandingSource::Restore)
    );

    // --- Retired and re-derived: `active, no credential`, in text. ---
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "cred-retired", "--from-vault"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(
        run.stdout.contains("Restored claude:cred-retired")
            && run.stdout.contains("metadata entry")
            && run
                .stdout
                .contains("no credential is restored on this device (credential_not_active)")
            && run.stdout.contains("is retired in the vault"),
        "{}",
        run.stdout
    );
    assert!(key_files_holding(&device, CRED_RETIRED_TOKEN).is_empty());
    assert!(registry_entry(&device, "cred-retired").await.is_metadata_entry());

    // --- A sealed copy of a rotating login (Q60). ---
    let run = device
        .ah_with(
            &log,
            &[
                "accounts",
                "enable",
                "rotating-login",
                "--from-vault",
                "--dry-run",
                "--json",
            ],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    let out = run.json();
    assert_eq!(out["restore"]["entry"], "metadata", "{out}");
    assert_eq!(
        out["restore"]["noCredential"]["code"], "single_holder_login_not_distributed",
        "{out}"
    );
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "rotating-login", "--from-vault"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(0), "{}", run.all());
    assert!(
        run.stdout.contains("Restored claude:rotating-login")
            && run.stdout.contains(
                "no credential is restored on this device (single_holder_login_not_distributed)"
            )
            && run.stdout.contains("ah credentials add"),
        "{}",
        run.stdout
    );
    assert!(
        key_files_holding(&device, &format!("{SECRET_MARKER}-rotating")).is_empty(),
        "the rotating login is not materialized"
    );
    assert!(registry_entry(&device, "rotating-login").await.is_metadata_entry());

    // --- Exit 3: a hub that cannot be reached; applied here. ---
    device.set_user_config(UNREACHABLE_HUB);
    let run = device
        .ah_with(
            &log,
            &["accounts", "enable", "live-one", "--from-vault", "--json"],
            &unlocked,
            None,
        )
        .await;
    assert_eq!(run.code, Some(3), "{}", run.all());
    let out = run.json();
    assert_eq!(out["changed"], true, "{out}");
    assert_eq!(out["hub"], "not_yet_shared", "{out}");
    assert_eq!(out["restore"]["registered"], true, "{out}");
    assert_eq!(out["restore"]["entry"], "credential", "{out}");
    assert!(out["restore"]["noCredential"].is_null(), "{out}");
    assert!(run.stderr.contains("not yet shared"), "{}", run.stderr);
    let entry = registry_entry(&device, "live-one").await;
    assert!(!entry.is_metadata_entry(), "{entry:?}");
    assert_eq!(
        key_files_holding(&device, LIVE_TOKEN).len(),
        1,
        "the live credential is restored to its key file"
    );
    assert_eq!(
        device.standing("live-one").await.source,
        Some(StandingSource::Restore)
    );
}
