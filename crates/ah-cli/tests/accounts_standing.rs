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
