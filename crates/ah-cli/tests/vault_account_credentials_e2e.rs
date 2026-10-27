// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault as the one registry of accounts and the credentials minted in
//! them (`specs/Vault-Account-Credentials.md`, VAR-AREQ1 and VAR-AREQ2 of
//! `specs/Credentials-Management.md`; phase 1: the two-level objects, the
//! local view, `list` and `status`, and the custodian's first sync of
//! migration step 4).
//!
//! Three simulated devices of one vault, each its own `AH_HOME` / `HOME` in a
//! temporary directory, run the real `ah` binary: the **custodian** (the store
//! `serve-remote` serves, marked as such, the vault's first device) and
//! **workstations A and B**, each enrolled with a grant the custodian
//! approved, so each has a device identity of its own. Nothing reads or
//! writes this machine's own registry, agent homes or daemon.
//!
//! # Mocks
//!
//! - **Vault relay** (`common/mock_vault_relay.rs`): the blind object store
//!   the sync client speaks. Justification: the real relay lives in the
//!   commercial platform behind Postgres and platform auth; the assertions
//!   read exactly what it stored.
//!
//! No provider is contacted: no step refreshes a login. Every token is an
//! invented test value; the ChatGPT and Google identities are unsigned JWTs
//! built here.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_credentials::{
    Account, AgentSoftware, CredentialKind, CredentialsConfig, HolderRecord, RegistryVaultPayload,
};
use ah_vault::{EnrollmentGrant, Vault, generate_device, new_enrollment_request};
use ah_vault_sync_client::objectkind::{WireObject, decode, encode};
use base64::Engine as _;
use mock_vault_relay::{MockVaultRelay, write_session};
use serde_json::{Value, json};

const PASSPHRASE: &str = "vault-account-credentials-passphrase";

/// The custodian's two held Codex logins (refresh tokens).
const CUSTODIAN_WORK_A: &str = "fake-refresh-custodian-work-a-0001";
const CUSTODIAN_WORK_B: &str = "fake-refresh-custodian-work-b-0001";
/// Workstation A's own sign-in to `work-a`, and its own `solo` login.
const A_WORK_A: &str = "fake-refresh-workstation-a-work-a-0001";
const A_SOLO: &str = "fake-refresh-workstation-a-solo-0001";
/// The agy (Google) login's refresh token: reusable, so it is sealed for
/// every device.
const AGY_REFRESH: &str = "fake-google-refresh-agy-0001";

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
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open log");
        writeln!(file, "{}", text.as_ref()).expect("append log");
    }

    #[track_caller]
    fn check(&self, ok: bool, what: impl AsRef<str>) {
        self.line(format!(
            "check {}: {}",
            if ok { "ok" } else { "FAILED" },
            what.as_ref()
        ));
        assert!(ok, "{} (log: {})", what.as_ref(), self.path.display());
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

/// One simulated device: its `AH_HOME` (credentials under `credentials/`)
/// and its `HOME`. Short paths under `/tmp`, so the daemon socket paths a
/// command derives fit `SUN_LEN`.
struct Host {
    _dir: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
}

impl Host {
    fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").expect("tempdir");
        let ah_home = dir.path().join("a");
        let home = dir.path().join("h");
        std::fs::create_dir_all(ah_home.join("credentials")).expect("credentials dir");
        std::fs::create_dir_all(&home).expect("home");
        Self {
            _dir: dir,
            ah_home,
            home,
        }
    }

    fn credentials(&self) -> PathBuf {
        self.ah_home.join("credentials")
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(self.credentials()),
            ..Default::default()
        }
    }

    /// Run `ah <args>` in this device's namespace, with no daemon (one is
    /// never started: `AH_DAEMON_INPROC`); `(success, stdout, stderr)`.
    fn ah(&self, log: &TestLog, args: &[&str]) -> (bool, String, String) {
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"));
        private_daemon::PrivateDaemon::new(&self.ah_home).configure(&mut command);
        command
            .args(args)
            .env("HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.ah_home.join("browser-profiles"),
            )
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("AH_DAEMON_INPROC", "1")
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .env_remove("TMUX")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("OPENCODE_AUTH_CONTENT")
            .stdin(std::process::Stdio::null());
        let output = command.output().expect("spawn ah");
        let result = (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        );
        log.line(format!(
            "[{}] ah {}: success={}\nstdout:\n{}\nstderr:\n{}",
            self.ah_home.display(),
            args.join(" "),
            result.0,
            result.1,
            result.2
        ));
        result
    }

    /// `ah credentials --json <args>`, parsed.
    fn ah_json(&self, log: &TestLog, args: &[&str]) -> Value {
        let mut full = vec!["credentials", "--json"];
        full.extend_from_slice(args);
        let (ok, stdout, _) = self.ah(log, &full);
        log.check(ok, format!("`ah {}` succeeds", full.join(" ")));
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("JSON of {full:?}: {error}"))
    }

    /// The daemon database `ah credentials status` reads with no daemon
    /// running, created and migrated as a daemon would.
    async fn create_daemon_database(&self) {
        ah_local_db::Database::open_sqlite_path(
            &self.ah_home.join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("create the daemon database");
    }

    /// Every byte of every file under this device's `AH_HOME` and `HOME`.
    fn all_files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        for root in [&self.ah_home, &self.home] {
            collect_files(root, &mut files);
        }
        files
    }
}

fn collect_files(dir: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, files);
        } else if let Ok(bytes) = std::fs::read(&path) {
            files.push((path, bytes));
        }
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

/// The custodian and two workstations of one vault.
struct Fleet {
    relay: MockVaultRelay,
    custodian: Host,
    custodian_device: String,
    a: Host,
    a_device: String,
    b: Host,
    b_device: String,
}

impl Fleet {
    async fn new() -> Self {
        let relay = MockVaultRelay::start().await;
        let custodian = Host::new("vac-c");
        let mut vault = Vault::open(custodian.credentials());
        vault.create_first_device(PASSPHRASE, "proxy-host").expect("custodian vault");
        let custodian_device = vault.read_this_device().expect("this device").id;
        ah_credentials::proxy_store::mark(&custodian.credentials(), &custodian_device)
            .await
            .expect("mark the proxy store");
        let mut enroll = |prefix: &str, name: &str| {
            let host = Host::new(prefix);
            let generated = generate_device();
            let id = generated.id.clone();
            let request = new_enrollment_request(&generated, name);
            let grant = vault
                .approve_enrollment_grant(&request, &request.computed_fingerprint())
                .expect("approve");
            // The relay carries the grant as JSON.
            let grant: EnrollmentGrant =
                serde_json::from_slice(&serde_json::to_vec(&grant).expect("ser")).expect("de");
            let mut joined = Vault::open(host.credentials());
            joined.join_with_grant(generated, &grant, PASSPHRASE).expect("join");
            joined.lock();
            (host, id)
        };
        let (a, a_device) = enroll("vac-a", "laptop-a");
        let (b, b_device) = enroll("vac-b", "laptop-b");
        vault.lock();
        for host in [&custodian, &a, &b] {
            write_session(&host.ah_home, &relay.base_url);
        }
        Self {
            relay,
            custodian,
            custodian_device,
            a,
            a_device,
            b,
            b_device,
        }
    }

    /// Every relay object opened with the vault key: id to plaintext.
    fn opened_relay_objects(&self) -> BTreeMap<String, Vec<u8>> {
        let mut vault = Vault::open(self.custodian.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        self.relay
            .stored_objects()
            .into_iter()
            .filter_map(
                |(id, (_, ciphertext))| match decode(&ciphertext).expect("decode") {
                    WireObject::Personal(object) => {
                        Some((id, vault.open_sealed_object(&object).ok()?))
                    }
                    WireObject::Shared(_) => None,
                },
            )
            .collect()
    }
}

/// An unsigned JWT carrying `claims` (decoded by the code under test, never
/// verified).
fn jwt(claims: &Value) -> String {
    let encode = |value: &Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(value).expect("claims"))
    };
    format!(
        "{}.{}.fake-signature",
        encode(&json!({"alg": "none"})),
        encode(claims)
    )
}

/// A Codex ChatGPT login of the ChatGPT account `account` and user `user`.
fn codex_login(account: &str, user: &str, refresh: &str) -> Value {
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": jwt(&json!({
                "exp": 4_102_444_800_i64,
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": account,
                    "chatgpt_user_id": user,
                    "chatgpt_plan_type": "plus",
                },
            })),
            "access_token": jwt(&json!({"exp": 4_102_444_800_i64})),
            "refresh_token": refresh,
            "account_id": account,
        },
        "last_refresh": "2026-10-20T08:00:00Z",
    })
}

/// An agy Google login (its refresh token does not rotate), with its OAuth
/// client recorded (an invented one), so no step reads it from an agy
/// installed on this machine.
fn agy_login() -> Value {
    json!({
        "google_oauth_client": {
            "client_id": "fixture-agy-client.apps.googleusercontent.com",
            "client_secret": ["fixture-agy-client-secret"],
        },
        "auth_method": "consumer",
        "token": {
            "access_token": "fake-google-access-agy",
            "token_type": "Bearer",
            "refresh_token": AGY_REFRESH,
            "expiry": "2026-10-20T09:00:00Z",
            "id_token": jwt(&json!({"sub": "google-subject-fixture"})),
        },
    })
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

/// Store `login` as `name` in `host`'s registry, as an import would, with
/// `holder` as its holder record (written by hand or by adoption).
async fn store(
    host: &Host,
    name: &str,
    agent: AgentSoftware,
    login: &Value,
    kind: Option<CredentialKind>,
    holder: Option<HolderRecord>,
) -> Account {
    let config = host.config();
    let mut account = Account::new(name.to_string(), agent);
    account.credential_kind = kind;
    account.holder = holder;
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.retain(|entry| !(entry.name == name && entry.agent == agent));
    registry.accounts.push(account.clone());
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    ah_credentials::storage::write_account_credentials(&config, &account, login, None, None)
        .await
        .expect("write login");
    account
}

/// The account `name` of `agent` (the registry's serde spelling, `Codex`,
/// `AntiGravity`) in a `list --json` report.
fn listed<'a>(report: &'a Value, agent: &str, name: &str) -> Option<&'a Value> {
    report["accounts"]
        .as_array()?
        .iter()
        .find(|account| account["name"] == name && account["agent"] == agent)
}

/// The credentials of a listed account, by label.
fn credentials_by_label(account: &Value, field: &str) -> BTreeMap<String, Value> {
    account[field]
        .as_array()
        .map(|credentials| {
            credentials
                .iter()
                .map(|credential| {
                    (
                        credential["label"].as_str().unwrap_or_default().to_string(),
                        credential.clone(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// VAR-AREQ1 and VAR-AREQ2, phase 1: the custodian's first sync publishes a
/// held entry for each login it holds (a hand-written holder record, and an
/// adoption's holder record whose vault object is an older release's holder
/// tombstone), and its agy login as a reusable credential; workstation A
/// records its own sign-in to one of those accounts as a second credential,
/// and a login of its own as an account held by A; after the pulls, `list
/// --json` and `status --json` on every device show every account with its
/// credentials, holder, served flag, state and `secret_here`, and no device
/// but a credential's holder has its refresh token. The custodian's sync run
/// again changes nothing on the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_device_lists_every_account_with_its_credentials_and_no_held_secret_moves() {
    let log = TestLog::new(
        "every_device_lists_every_account_with_its_credentials_and_no_held_secret_moves",
    );
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);

    // The custodian: `work-a` held through a holder record written by hand
    // (FC8: `device` and `since` only); `work-b` adopted by an earlier
    // build, whose vault object is that build's holder tombstone; the agy
    // login, never pushed.
    let mut hand_written = HolderRecord::new(fleet.custodian_device.clone(), "");
    hand_written.since = "2026-10-20T08:00:00Z".parse().expect("time");
    store(
        &fleet.custodian,
        "work-a",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-a", "user-fixture-a", CUSTODIAN_WORK_A),
        rotating,
        Some(hand_written),
    )
    .await;
    let adopted = HolderRecord::new(fleet.custodian_device.clone(), sha256_hex(CUSTODIAN_WORK_B));
    let work_b = store(
        &fleet.custodian,
        "work-b",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-b", "user-fixture-b", CUSTODIAN_WORK_B),
        rotating,
        Some(adopted.clone()),
    )
    .await;
    {
        let mut vault = Vault::open(fleet.custodian.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let id = vault
            .seal_registry_credential(
                "work-b",
                "codex",
                &RegistryVaultPayload::tombstone(&work_b, adopted).to_bytes().expect("bytes"),
            )
            .expect("seal the older build's holder tombstone");
        let sealed = vault.read_sealed_object(&id).expect("read").expect("sealed");
        fleet
            .relay
            .replay_object(&id, encode(&WireObject::Personal(sealed)).expect("encode"));
        vault.lock();
    }
    store(
        &fleet.custodian,
        "agy-main",
        AgentSoftware::AntiGravity,
        &agy_login(),
        None,
        None,
    )
    .await;

    // Migration step 4: the custodian's first sync.
    let first = fleet.custodian.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    let published = first["registry"]["published"].to_string();
    log.check(
        ["codex:work-a/", "codex:work-b/", "agy:agy-main/"]
            .iter()
            .all(|label| published.contains(label)),
        format!("the custodian records every account it holds: {published}"),
    );
    let relay = fleet.opened_relay_objects();
    let entry =
        |id: &str| relay.get(id).and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
    for name in ["work-a", "work-b"] {
        let account = entry(&format!("acct_{name}_codex")).expect("account entry");
        log.check(
            account["tombstone"] == true
                && account["credential"].is_null()
                && account["holder"]["device"] == fleet.custodian_device.as_str()
                && account["holder"]["serves"] == "llm-proxy"
                && account["entry"]["state"] == "active"
                && account["entry"]["identity"]["source"] == "claims",
            format!("{name}: a held entry with a compatibility holder, no secret: {account}"),
        );
    }
    let agy = entry("acct_agy-main_agy").expect("agy entry");
    log.check(
        agy["tombstone"].is_null()
            && agy["credential"]["token"]["refresh_token"] == AGY_REFRESH
            && agy["entry"]["primary_credential"].is_string(),
        "the agy login stays its sealed envelope, with a primary reusable credential",
    );
    let credential_entries: Vec<Value> = relay
        .iter()
        .filter(|(id, _)| id.starts_with("cred_"))
        .filter_map(|(_, bytes)| serde_json::from_slice(bytes).ok())
        .collect();
    log.check(
        credential_entries.len() == 3,
        format!("three credential entries: {credential_entries:?}"),
    );
    log.check(
        relay.keys().filter(|id| id.starts_with("credstatus_")).count() == 2,
        "a status object per non-reusable credential",
    );

    // Idempotent: running it again writes nothing.
    let versions_before = fleet.relay.stored_objects();
    let again = fleet.custodian.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    log.check(
        again["registry"]["published"].as_array().is_none_or(Vec::is_empty),
        format!(
            "the second sync records nothing: {}",
            again["registry"]["published"]
        ),
    );
    let versions_after = fleet.relay.stored_objects();
    log.check(
        versions_before
            .iter()
            .all(|(id, (version, _))| versions_after.get(id).map(|(v, _)| v) == Some(version)),
        format!(
            "no relay object changed version: {:?}",
            versions_after
                .iter()
                .filter(
                    |(id, (version, _))| versions_before.get(*id).map(|(v, _)| v) != Some(version)
                )
                .map(|(id, (version, _))| (id, version))
                .collect::<Vec<_>>()
        ),
    );

    // Workstation A: its own sign-in to `work-a` (the same ChatGPT account
    // and user, a token family of its own) and a login of its own.
    store(
        &fleet.a,
        "work-a",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-a", "user-fixture-a", A_WORK_A),
        rotating,
        None,
    )
    .await;
    store(
        &fleet.a,
        "solo",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-s", "user-fixture-s", A_SOLO),
        rotating,
        None,
    )
    .await;
    let a_sync = fleet.a.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    let published = a_sync["registry"]["published"].to_string();
    log.check(
        published.contains("codex:work-a/") && published.contains("codex:solo/"),
        format!("A records its own logins: {published}"),
    );
    // A read the custodian's entry from the relay before it wrote (it had
    // not pulled yet), so its credential joined the custodian's account
    // rather than starting another one, and the compatibility holder older
    // releases read is still the credential the proxy serves (Q83).
    let relay = fleet.opened_relay_objects();
    let work_a: Value = serde_json::from_slice(&relay["acct_work-a_codex"]).expect("entry");
    log.check(
        work_a["holder"]["device"] == fleet.custodian_device.as_str()
            && work_a["tombstone"] == true
            && work_a["entry"]["state"] == "active",
        format!(
            "work-a keeps one account entry, held for older releases by the custodian: {work_a}"
        ),
    );
    let a_credentials: Vec<Value> = relay
        .iter()
        .filter(|(id, _)| id.starts_with("cred_work-a_codex_"))
        .filter_map(|(_, bytes)| serde_json::from_slice(bytes).ok())
        .collect();
    log.check(
        a_credentials.len() == 2
            && a_credentials
                .iter()
                .all(|credential| credential["account"]["created"] == work_a["account"]["created"]),
        format!("work-a's two credentials belong to its one generation: {a_credentials:?}"),
    );

    // The others pull.
    fleet.b.ah_json(&log, &["pull", "--server", &fleet.relay.base_url]);
    fleet.custodian.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    fleet.a.ah_json(&log, &["pull", "--server", &fleet.relay.base_url]);

    // Every device lists every account, with its credentials.
    let devices = [
        (
            "custodian",
            &fleet.custodian,
            fleet.custodian_device.as_str(),
        ),
        ("A", &fleet.a, fleet.a_device.as_str()),
        ("B", &fleet.b, fleet.b_device.as_str()),
    ];
    for (device, host, device_id) in devices {
        let report = host.ah_json(&log, &["list"]);
        for (agent, name) in [
            ("Codex", "work-a"),
            ("Codex", "work-b"),
            ("Codex", "solo"),
            ("AntiGravity", "agy-main"),
        ] {
            log.check(
                listed(&report, agent, name).is_some(),
                format!("{device} lists {agent}:{name}"),
            );
        }
        let work_a = listed(&report, "Codex", "work-a").expect("work-a");
        log.check(
            work_a["state"] == "active" && work_a["in_vault"] == true,
            format!("{device}: work-a active, in the vault"),
        );
        log.check(
            work_a["identity"] == "claims",
            format!("{device}: work-a's identity from claims, never the hash"),
        );
        let credentials = credentials_by_label(work_a, "credentials");
        log.check(
            credentials.len() == 2,
            format!("{device}: work-a has two credentials: {credentials:?}"),
        );
        let proxy = credentials.get("proxy-host").expect("the custodian's credential");
        let laptop = credentials.get("laptop-a").expect("A's credential");
        log.check(
            proxy["kind"] == "non-reusable"
                && proxy["holder"]["device"] == fleet.custodian_device.as_str()
                && proxy["holder"]["serves"] == "llm-proxy"
                && proxy["holder"]["this_device"] == (device == "custodian")
                && proxy["state"] == "active"
                && proxy["secret_here"] == (device == "custodian")
                && proxy["minted_by"] == "migration"
                && proxy["holder_state"]["state"] == "ok",
            format!("{device}: the custodian's work-a credential: {proxy}"),
        );
        log.check(
            laptop["holder"]["device"] == fleet.a_device.as_str()
                && laptop["holder"]["serves"] == "device"
                && laptop["secret_here"] == (device == "A")
                && laptop["active_here"] == (device == "A"),
            format!("{device}: A's work-a credential: {laptop}"),
        );
        let work_b = listed(&report, "Codex", "work-b").expect("work-b");
        let work_b_credentials = credentials_by_label(work_b, "credentials");
        log.check(
            work_b_credentials.len() == 1
                && work_b_credentials.values().all(|credential| {
                    credential["holder"]["device"] == fleet.custodian_device.as_str()
                        && credential["secret_here"] == (device == "custodian")
                }),
            format!("{device}: work-b held by the custodian: {work_b}"),
        );
        let solo = listed(&report, "Codex", "solo").expect("solo");
        log.check(
            credentials_by_label(solo, "credentials").values().all(|credential| {
                credential["holder"]["device"] == fleet.a_device.as_str()
                    && credential["holder"]["serves"] == "device"
                    && credential["secret_here"] == (device == "A")
            }),
            format!("{device}: solo held by A: {solo}"),
        );
        let agy = listed(&report, "AntiGravity", "agy-main").expect("agy");
        let agy_credentials = credentials_by_label(agy, "credentials");
        log.check(
            agy_credentials.len() == 1
                && agy_credentials.values().all(|credential| {
                    credential["kind"] == "reusable"
                        && credential["holder"].is_null()
                        && credential["secret_here"] == true
                }),
            format!("{device}: agy is one reusable credential on every device: {agy}"),
        );
        log.check(
            report["accounts"].as_array().is_some_and(|accounts| {
                accounts
                    .iter()
                    .flat_map(|account| account["credentials"].as_array().into_iter().flatten())
                    .all(|credential| {
                        credential["holder"].is_null()
                            || credential["holder"]["this_device"]
                                == (credential["holder"]["device"] == device_id)
                    })
            }),
            format!("{device}: `this_device` marks exactly its own holdings"),
        );

        // `status --json` (the REST list shape) carries the same array.
        host.create_daemon_database().await;
        let (ok, stdout, _) = host.ah(&log, &["credentials", "status", "--json"]);
        log.check(ok, format!("{device}: `status --json` succeeds offline"));
        let status: Value = serde_json::from_str(&stdout).expect("status JSON");
        let status_work_a = status["accounts"]
            .as_array()
            .and_then(|accounts| {
                accounts.iter().find(|account| account["account_id"] == "codex:work-a")
            })
            .expect("status lists work-a");
        let status_credentials = credentials_by_label(status_work_a, "vault_credentials");
        log.check(
            status_credentials.len() == 2
                && status_credentials["proxy-host"]["secret_here"] == (device == "custodian"),
            format!("{device}: status shows work-a's credentials: {status_work_a}"),
        );
        log.check(
            status["accounts"].as_array().is_some_and(|accounts| {
                ["codex:work-b", "codex:solo", "agy:agy-main"]
                    .iter()
                    .all(|id| accounts.iter().any(|account| account["account_id"] == *id))
            }),
            format!("{device}: status lists every account"),
        );
    }

    // No refresh token of a non-reusable credential is anywhere but on its
    // holder, nor in any vault object.
    for (device, host, own) in [
        (
            "custodian",
            &fleet.custodian,
            &[CUSTODIAN_WORK_A, CUSTODIAN_WORK_B][..],
        ),
        ("A", &fleet.a, &[A_WORK_A, A_SOLO][..]),
        ("B", &fleet.b, &[][..]),
    ] {
        let files = host.all_files();
        for secret in [CUSTODIAN_WORK_A, CUSTODIAN_WORK_B, A_WORK_A, A_SOLO] {
            let found: Vec<&PathBuf> = files
                .iter()
                .filter(|(_, bytes)| contains(bytes, secret))
                .map(|(path, _)| path)
                .collect();
            if own.contains(&secret) {
                log.check(!found.is_empty(), format!("{device} keeps its own login"));
            } else {
                log.check(
                    found.is_empty(),
                    format!("{device} has no copy of another holder's login: {found:?}"),
                );
            }
        }
    }
    for (id, bytes) in fleet.opened_relay_objects() {
        for secret in [CUSTODIAN_WORK_A, CUSTODIAN_WORK_B, A_WORK_A, A_SOLO] {
            log.check(
                !contains(&bytes, secret),
                format!("vault object {id} carries no held token"),
            );
        }
    }
}

/// Every plaintext object of `host`'s own vault (what its pulls installed
/// and its publishes sealed), opened with the vault key: id to plaintext.
fn opened_local_objects(host: &Host) -> BTreeMap<String, Vec<u8>> {
    let mut vault = Vault::open(host.credentials());
    vault.unlock(PASSPHRASE).expect("unlock");
    let ids: Vec<String> =
        vault.read_sync_state().expect("sync state").objects.keys().cloned().collect();
    ids.into_iter()
        .filter_map(|id| {
            let object = vault.read_sealed_object(&id).ok()??;
            Some((id, vault.open_sealed_object(&object).ok()?))
        })
        .collect()
}

/// No refresh token of `secrets` is anywhere but on its own device: not in
/// another device's files (registry, key files, daemon database, logs), not
/// in any device's vault objects once opened, not on the relay, and not in
/// anything a command printed (the test log holds every command's output).
fn assert_held_secrets_stay_home(
    log: &TestLog,
    fleet: &Fleet,
    secrets: &[(&str, &str)],
    plaintext_identifiers: &[&str],
) {
    let devices = [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ];
    for (device, host) in devices {
        let files = host.all_files();
        for (owner, secret) in secrets {
            let found: Vec<&PathBuf> = files
                .iter()
                .filter(|(_, bytes)| contains(bytes, secret))
                .map(|(path, _)| path)
                .collect();
            if *owner == device {
                log.check(!found.is_empty(), format!("{device} keeps its own login"));
            } else {
                log.check(
                    found.is_empty(),
                    format!("{device} has no copy of {owner}'s login: {found:?}"),
                );
            }
        }
        for (id, bytes) in opened_local_objects(host) {
            for (_, secret) in secrets {
                log.check(
                    !contains(&bytes, secret),
                    format!("{device}'s vault object {id} carries no held token"),
                );
            }
        }
    }
    for (id, bytes) in fleet.opened_relay_objects() {
        for secret in secrets.iter().map(|(_, secret)| secret).chain(plaintext_identifiers) {
            log.check(
                !contains(&bytes, secret),
                format!("vault object {id} carries no held token or plain identifier"),
            );
        }
    }
    let printed = std::fs::read(&log.path).expect("read the test log");
    for (_, secret) in secrets {
        log.check(
            !contains(&printed, secret),
            "no command printed a held token",
        );
    }
}

/// A Claude Code claude.ai login: its stored form carries no account id, so
/// its identity is unknown (Q82).
fn claude_login(refresh: &str) -> Value {
    json!({
        "claudeAiOauth": {
            "accessToken": format!("fake-access-for-{refresh}"),
            "refreshToken": refresh,
            "expiresAt": 4_102_444_800_000_i64,
            "scopes": ["user:inference"],
            "subscriptionType": "max",
        }
    })
}

/// The test VAR-AREQ1 asks of the pull rule for unknown identities: a
/// workstation's own Claude login, whose identity is always unknown, is
/// never retired because another device recorded an account of the same
/// name first. Its sync ledger records no sealed copy it could have come
/// from, so it is this device's own sign-in: kept, used as before, listed
/// beside the other device's credential, and reported
/// `identity_assertion_required` (never attached without the operator).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workstations_own_claude_login_is_never_retired_for_an_unknown_identity() {
    let log =
        TestLog::new("a_workstations_own_claude_login_is_never_retired_for_an_unknown_identity");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    const A_DESK: &str = "fake-claude-refresh-workstation-a-0001";
    const B_DESK: &str = "fake-claude-refresh-workstation-b-0001";

    store(
        &fleet.a,
        "desk",
        AgentSoftware::Claude,
        &claude_login(A_DESK),
        rotating,
        None,
    )
    .await;
    let a_sync = fleet.a.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    log.check(
        a_sync["registry"]["published"].to_string().contains("claude:desk/"),
        format!("A records its Claude login: {}", a_sync["registry"]),
    );

    store(
        &fleet.b,
        "desk",
        AgentSoftware::Claude,
        &claude_login(B_DESK),
        rotating,
        None,
    )
    .await;
    let b_sync = fleet.b.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    log.check(
        b_sync.to_string().contains("identity_assertion_required"),
        format!("B is told its login needs the operator's assertion: {b_sync}"),
    );
    // Its second pass (the background sync's next one) changes nothing.
    fleet.b.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);

    let b_config = fleet.b.config();
    let registry = ah_credentials::storage::load_registry(&b_config).await.expect("registry");
    let desk = registry
        .find_account_by_name_and_agent("desk", &AgentSoftware::Claude)
        .expect("B keeps its account")
        .clone();
    log.check(
        desk.status != ah_credentials::AccountStatus::Retired
            && desk.holder.is_none()
            && !desk.is_metadata_entry(),
        format!("B's own login is neither retired nor turned into a listing: {desk:?}"),
    );
    log.check(
        ah_credentials::custody::retired_key_files(&b_config, &desk).is_empty(),
        "no key file of B's was renamed",
    );
    let stored = ah_credentials::storage::read_account_credentials(&b_config, &desk, None)
        .await
        .expect("read");
    log.check(
        stored["claudeAiOauth"]["refreshToken"] == B_DESK,
        "B's key file still holds its own login",
    );
    log.check(
        retired_files_under(&fleet.b.credentials()).is_empty(),
        "nothing under B's credentials was retired",
    );

    // B lists the account with A's credential and its own login beside it.
    let report = fleet.b.ah_json(&log, &["list"]);
    let listed_desk = listed(&report, "Claude", "desk").expect("B lists desk");
    let credentials = listed_desk["credentials"].as_array().cloned().unwrap_or_default();
    log.check(
        credentials.iter().any(|credential| {
            credential["holder"]["device"] == fleet.a_device.as_str()
                && credential["secret_here"] == false
        }) && credentials
            .iter()
            .any(|credential| credential["secret_here"] == true && credential["in_vault"] == false),
        format!("B lists A's credential and its own unrecorded login: {listed_desk}"),
    );
    // A still lists its own credential, held here.
    fleet.a.ah_json(&log, &["sync", "--server", &fleet.relay.base_url]);
    let report = fleet.a.ah_json(&log, &["list"]);
    let a_desk = listed(&report, "Claude", "desk").expect("A lists desk");
    log.check(
        a_desk["credentials"].as_array().is_some_and(|credentials| {
            credentials.len() == 1
                && credentials[0]["holder"]["this_device"] == true
                && credentials[0]["secret_here"] == true
        }),
        format!("A's listing is its own credential: {a_desk}"),
    );

    assert_held_secrets_stay_home(&log, &fleet, &[("A", A_DESK), ("B", B_DESK)], &[]);
}

/// Every `*.retired-*` file under `dir`.
fn retired_files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    files
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| path.to_string_lossy().contains(".retired-"))
        .collect()
}

/// VAR-AREQ1, regression: two workstations record one account name
/// independently, each before it saw the other's entry (staged here by
/// hiding A's account entry from the relay while B syncs, then delivering
/// B's as a later version). Neither creation replaces the other: the
/// entries merge into one account, the earlier creation's, whose listing on
/// every device has both credentials, B's flagged `concurrent_creation`;
/// neither device's own login is retired as a copy of its own credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_independent_creations_of_one_name_keep_every_credential_listed() {
    let log = TestLog::new("two_independent_creations_of_one_name_keep_every_credential_listed");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    const A_TWIN: &str = "fake-refresh-workstation-a-twin-0001";
    const B_TWIN: &str = "fake-refresh-workstation-b-twin-0001";
    let server = fleet.relay.base_url.clone();

    store(
        &fleet.a,
        "twin",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-t", "user-fixture-t", A_TWIN),
        rotating,
        None,
    )
    .await;
    fleet.a.ah_json(&log, &["sync", "--server", &server]);
    let hidden = fleet.relay.remove_object("acct_twin_codex").expect("A's account entry");

    store(
        &fleet.b,
        "twin",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-t", "user-fixture-t", B_TWIN),
        rotating,
        None,
    )
    .await;
    fleet.b.ah_json(&log, &["sync", "--server", &server]);
    let relay = fleet.opened_relay_objects();
    let b_entry: Value = serde_json::from_slice(&relay["acct_twin_codex"]).expect("B's entry");
    let a_entry: Value = {
        let mut vault = Vault::open(fleet.a.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let object = vault.read_sealed_object("acct_twin_codex").expect("read").expect("A's");
        serde_json::from_slice(&vault.open_sealed_object(&object).expect("open")).expect("json")
    };
    log.check(
        b_entry["account"]["created"] != a_entry["account"]["created"],
        format!(
            "two creations of the name: {} and {}",
            a_entry["account"], b_entry["account"]
        ),
    );
    drop(hidden);
    // The relay delivers B's creation to A as a later version.
    let (_, b_ciphertext) = fleet.relay.stored_objects()["acct_twin_codex"].clone();
    fleet.relay.replay_object("acct_twin_codex", b_ciphertext);

    for _ in 0..2 {
        fleet.a.ah_json(&log, &["sync", "--server", &server]);
        fleet.b.ah_json(&log, &["sync", "--server", &server]);
    }
    fleet.custodian.ah_json(&log, &["pull", "--server", &server]);

    let merged: Value =
        serde_json::from_slice(&fleet.opened_relay_objects()["acct_twin_codex"]).expect("merged");
    log.check(
        merged["account"]["created"] == a_entry["account"]["created"]
            && merged["entry"]["state"] == "active",
        format!("one account, the earlier creation's: {merged}"),
    );
    for (device, host) in [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ] {
        let report = host.ah_json(&log, &["list"]);
        let twin = listed(&report, "Codex", "twin").expect("twin listed");
        let credentials = credentials_by_label(twin, "credentials");
        log.check(
            credentials.len() == 2,
            format!("{device}: both creations' credentials are listed: {twin}"),
        );
        let a = credentials.get("laptop-a").expect("A's credential");
        let b = credentials.get("laptop-b").expect("B's credential");
        log.check(
            a["holder"]["device"] == fleet.a_device.as_str()
                && a["conflict"].is_null()
                && a["secret_here"] == (device == "A"),
            format!("{device}: A's credential: {a}"),
        );
        log.check(
            b["holder"]["device"] == fleet.b_device.as_str()
                && b["conflict"] == "concurrent_creation"
                && b["secret_here"] == (device == "B"),
            format!("{device}: B's credential, flagged: {b}"),
        );
    }
    for (device, host) in [("A", &fleet.a), ("B", &fleet.b)] {
        log.check(
            retired_files_under(&host.credentials()).is_empty(),
            format!("{device}'s own login was not retired"),
        );
    }
    assert_held_secrets_stay_home(
        &log,
        &fleet,
        &[("A", A_TWIN), ("B", B_TWIN)],
        &["acct-fixture-t", "user-fixture-t"],
    );
}
