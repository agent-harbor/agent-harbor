// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault as the one registry of accounts and the credentials minted in
//! them (`specs/Vault-Account-Credentials.md`, VAR-AREQ1 and VAR-AREQ2 of
//! `specs/Credentials-Management.md`; phase 1: the two-level objects, the
//! local view, `list` and `status`, and the custodian's first sync of
//! migration step 4; phase 2: minting a credential in an existing account,
//! the claim's compare-and-set, handover per credential with its journals,
//! retire and remove at both levels, and `merge`).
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
//! - **Codex sign-in server** (`common/fake_codex_auth.rs`): the device-code
//!   endpoints and the token endpoint, with refresh-token rotation and reuse
//!   detection per token family, recording every refresh token presented.
//!   Justification: a test must never present a token to a real provider.
//!
//! No real provider is contacted. Every token is an invented test value; the
//! ChatGPT and Google identities are unsigned JWTs built here.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/fake_codex_auth.rs"]
mod fake_codex_auth;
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
        self.ah_env(log, args, &[])
    }

    /// [`Self::ah`] with `env` added.
    fn ah_env(&self, log: &TestLog, args: &[&str], env: &[(&str, &str)]) -> (bool, String, String) {
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"));
        self.configure(&mut command);
        command.args(args).stdin(std::process::Stdio::null());
        for (name, value) in env {
            command.env(name, value);
        }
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

    /// The environment of every `ah` this device runs.
    fn configure(&self, command: &mut std::process::Command) {
        private_daemon::PrivateDaemon::new(&self.ah_home).configure(command);
        command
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
            .env_remove("AH_CODEX_AUTH_ISSUER")
            .env_remove("CODEX_REFRESH_TOKEN_URL_OVERRIDE");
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

// ---------------------------------------------------------------------------
// Phase 2: minting in an existing account, claims, handover, retire and
// remove, merge
// ---------------------------------------------------------------------------

/// What `ah` run on a terminal did.
struct PtyRun {
    success: bool,
    /// What it wrote to the terminal (stdin and stderr are the pty).
    terminal: String,
    stdout: String,
    /// How many `[y/N]` prompts were answered `y`.
    prompts: usize,
}

impl Fleet {
    /// Answer the server's LLM proxy registration naming the custodian's
    /// store, as `serve-remote` registers it: devices then hand their
    /// rotating logins over to it.
    fn register(&self) {
        let fingerprint =
            ah_credentials::proxy_store::vault_fingerprint_in(&self.custodian.credentials())
                .expect("the vault's fingerprint");
        let now = chrono::Utc::now().to_rfc3339();
        self.relay.set_registration(json!({
            "url": "https://proxy.example.test:18443",
            "sha256": "0".repeat(64),
            "not_after": now,
            "rotated_at": now,
            "name_constraints": { "permitted_dns": ["chatgpt.com"] },
            "updated_at": now,
            "vault_device": self.custodian_device,
            "vault_fingerprint": fingerprint,
            "held_accounts": [],
        }));
    }
}

impl Host {
    /// Run `ah <args>` with a new pty as its stdin and stderr (stdout
    /// piped), answering `y` to every `[y/N]` prompt. Panics after 120
    /// seconds.
    fn ah_on_pty(&self, log: &TestLog, args: &[&str], env: &[(&str, &str)]) -> PtyRun {
        use std::io::Read as _;
        use std::process::Stdio;

        let pty = nix::pty::openpty(None, None).expect("openpty");
        let slave = std::fs::File::from(pty.slave);
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"));
        self.configure(&mut command);
        command
            .args(args)
            .stdin(Stdio::from(slave.try_clone().expect("dup")))
            .stderr(Stdio::from(slave.try_clone().expect("dup")))
            .stdout(Stdio::piped());
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command.spawn().expect("spawn ah on a pty");
        drop(command);
        drop(slave);
        let mut master = std::fs::File::from(pty.master);
        let collected = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let reader = {
            let collected = collected.clone();
            let mut master = master.try_clone().expect("dup");
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                // EIO once the last slave descriptor is closed.
                while let Ok(n) = master.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    collected.lock().expect("lock").extend_from_slice(&buffer[..n]);
                }
            })
        };
        let mut stdout_pipe = child.stdout.take().expect("stdout");
        let stdout_reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout_pipe.read_to_string(&mut text);
            text
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let mut prompts = 0;
        let status = loop {
            let seen = {
                let bytes = collected.lock().expect("lock");
                String::from_utf8_lossy(&bytes).matches("[y/N] ").count()
            };
            while prompts < seen {
                master.write_all(b"y\n").expect("answer the prompt");
                prompts += 1;
            }
            if let Some(status) = child.try_wait().expect("wait") {
                break status;
            }
            assert!(std::time::Instant::now() < deadline, "ah did not finish");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let stdout = stdout_reader.join().expect("stdout");
        drop(master);
        reader.join().expect("reader");
        let terminal = String::from_utf8_lossy(&collected.lock().expect("lock")).to_string();
        log.line(format!(
            "[{}] ah {} (on a pty): success={}\nstdout:\n{stdout}\nterminal:\n{terminal}",
            self.ah_home.display(),
            args.join(" "),
            status.success()
        ));
        PtyRun {
            success: status.success(),
            terminal,
            stdout,
            prompts,
        }
    }

    /// This device's key file of `(name, agent)`, parsed.
    fn key(&self, name: &str, agent: &str) -> Option<Value> {
        let bytes =
            std::fs::read(self.credentials().join(format!("keys/{name}/{agent}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Write this device's key file of `(name, agent)`.
    fn write_key(&self, name: &str, agent: &str, login: &Value) {
        std::fs::write(
            self.credentials().join(format!("keys/{name}/{agent}.json")),
            serde_json::to_vec(login).expect("login"),
        )
        .expect("write the key file");
    }

    /// The agent's own Codex login (`~/.codex/auth.json`).
    fn write_native_codex_login(&self, login: &Value) -> PathBuf {
        let path = self.home.join(".codex/auth.json");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("codex home");
        std::fs::write(&path, serde_json::to_vec(login).expect("login")).expect("auth.json");
        path
    }

    /// `ah credentials <args>` with `--server <relay>`, expected to succeed.
    fn sync(&self, log: &TestLog, relay: &MockVaultRelay, verb: &str) -> Value {
        self.ah_json(log, &[verb, "--server", &relay.base_url])
    }
}

/// The credentials of `(agent, name)` in `host`'s `list --json`, by label.
fn listed_credentials(
    log: &TestLog,
    host: &Host,
    agent: &str,
    name: &str,
) -> BTreeMap<String, Value> {
    let report = host.ah_json(log, &["list"]);
    listed(&report, agent, name)
        .map(|account| credentials_by_label(account, "credentials"))
        .unwrap_or_default()
}

/// The relay's credential entries of the account `(name, agent)`, opened.
fn relay_credentials(fleet: &Fleet, name: &str, agent: &str) -> Vec<Value> {
    fleet
        .opened_relay_objects()
        .into_iter()
        .filter(|(id, _)| id.starts_with(&format!("cred_{name}_{agent}_")))
        .filter_map(|(_, bytes)| serde_json::from_slice(&bytes).ok())
        .collect()
}

/// VAR-AREQ2, Verification 1 of the migration file: two workstations use
/// one ChatGPT account at once, each with a credential of its own minted in
/// it by the device-code flow (Q85 path 2, against the simulated Codex
/// sign-in server). The second mint finds the account in the vault, checks
/// the new login's identity against it and attaches it as a second
/// credential, never a second account. Both credentials refresh several
/// times, interleaved, and the token endpoint sees two token families, no
/// refresh token presented twice and no reuse; every device lists one
/// account with two credentials, each with its own holder; no device has
/// the other's refresh token. A copy of A's login offered as a new
/// credential is refused (`refresh_token_shared`), and the device-code flow
/// of another provider or of a server without it is refused
/// (`device_code_unavailable`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_workstations_use_one_chatgpt_account_with_a_credential_each() {
    let log = TestLog::new("two_workstations_use_one_chatgpt_account_with_a_credential_each");
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-shared", "user-shared").await;
    let issuer = [("AH_CODEX_AUTH_ISSUER", auth.base_url.as_str())];

    // A signs in with the device-code flow: a new account.
    let (ok, _, stderr) = fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "work",
            "--device-code",
        ],
        &issuer,
    );
    log.check(ok, "A's device-code mint succeeds");
    log.check(
        stderr.contains("/codex/device") && stderr.contains("CODE-"),
        "the verification URL and the code are shown to the operator",
    );
    fleet.a.sync(&log, &fleet.relay, "sync");

    // B pulls the account and mints a credential of its own in it.
    fleet.b.sync(&log, &fleet.relay, "pull");
    let (ok, stdout, _) = fleet.b.ah_env(
        &log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "work",
            "--device-code",
        ],
        &issuer,
    );
    log.check(
        ok,
        "B's device-code mint into the existing account succeeds",
    );
    log.check(
        stdout.contains("existing account work/codex"),
        format!("B minted a credential of the existing account: {stdout}"),
    );
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.custodian.sync(&log, &fleet.relay, "pull");

    let a_login = fleet.a.key("work", "codex").expect("A's key file");
    let b_login = fleet.b.key("work", "codex").expect("B's key file");
    log.check(
        a_login["tokens"]["refresh_token"] != b_login["tokens"]["refresh_token"],
        "two token families",
    );

    // Both refresh, interleaved, as their agents do.
    let mut a_login = a_login;
    let mut b_login = b_login;
    for _ in 0..3 {
        a_login = fake_codex_auth::refresh_as_the_agent(&auth.base_url, &a_login).await;
        fleet.a.write_key("work", "codex", &a_login);
        b_login = fake_codex_auth::refresh_as_the_agent(&auth.base_url, &b_login).await;
        fleet.b.write_key("work", "codex", &b_login);
    }
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.custodian.sync(&log, &fleet.relay, "pull");

    log.check(
        auth.reuse_detected() == 0,
        "the token endpoint detected no reuse",
    );
    let presented = auth.presented();
    let distinct: std::collections::BTreeSet<&String> =
        presented.iter().map(|(_, token)| token).collect();
    log.check(
        presented.len() == 6 && distinct.len() == 6,
        format!("no refresh token was presented twice: {presented:?}"),
    );
    let families = auth.families();
    log.check(
        families.len() == 2 && families.iter().all(|family| !family.revoked),
        "two families, none revoked",
    );

    for (device, host) in [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ] {
        let report = host.ah_json(&log, &["list"]);
        let codex_accounts: Vec<&Value> = report["accounts"]
            .as_array()
            .map(|accounts| accounts.iter().filter(|account| account["agent"] == "Codex").collect())
            .unwrap_or_default();
        log.check(
            codex_accounts.len() == 1,
            format!("{device}: one Codex account: {report}"),
        );
        let work = listed(&report, "Codex", "work").expect("work listed");
        log.check(
            work["identity"] == "claims",
            format!("{device}: identity from claims"),
        );
        let credentials = credentials_by_label(work, "credentials");
        log.check(
            credentials.len() == 2,
            format!("{device}: two credentials: {work}"),
        );
        let a = credentials.get("laptop-a").expect("A's credential");
        let b = credentials.get("laptop-b").expect("B's credential");
        log.check(
            a["holder"]["device"] == fleet.a_device.as_str()
                && b["holder"]["device"] == fleet.b_device.as_str()
                && a["minted_by"] == "device-code"
                && b["minted_by"] == "device-code"
                && a["secret_here"] == (device == "A")
                && b["secret_here"] == (device == "B"),
            format!("{device}: each credential has its own holder: {work}"),
        );
    }
    let b_status_hashes = fleet
        .opened_relay_objects()
        .into_iter()
        .filter(|(id, _)| id.starts_with("credstatus_work_codex_"))
        .filter_map(|(_, bytes)| serde_json::from_slice::<Value>(&bytes).ok())
        .find(|status| status["device"] == fleet.b_device.as_str())
        .expect("B's status object");
    log.check(
        b_status_hashes["recent_refresh_token_sha256"].as_array().is_some_and(|hashes| {
            hashes.first()
                == Some(&json!(sha256_hex(
                    b_login["tokens"]["refresh_token"].as_str().unwrap()
                )))
        }),
        "B's status object records its newest refresh-token hash",
    );

    // A copy of A's current login, offered on the custodian as a new
    // credential of the account, is a copy: refused before anything is
    // stored, without a terminal.
    let copy = fleet.custodian.home.join("a-copy.json");
    std::fs::write(&copy, serde_json::to_vec(&a_login).expect("login")).expect("copy");
    let (ok, _, stderr) = fleet.custodian.ah(
        &log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "work",
            "--from-file",
            copy.to_str().expect("utf-8"),
        ],
    );
    log.check(
        !ok && stderr.contains("refresh_token_shared"),
        "a copy of A's login is refused as refresh_token_shared",
    );
    log.check(
        fleet.custodian.key("work", "codex").is_none(),
        "the custodian stored nothing",
    );
    std::fs::remove_file(&copy).expect("drop the test's copy");

    // The device-code flow only for Codex, and only where the server has it.
    let (ok, _, stderr) = fleet.b.ah_env(
        &log,
        &[
            "credentials",
            "mint",
            "--provider",
            "gemini",
            "--account",
            "g",
            "--device-code",
        ],
        &issuer,
    );
    log.check(
        !ok && stderr.contains("device_code_unavailable"),
        "gemini has no device-code flow",
    );
    auth.disable_device_code();
    let (ok, _, stderr) = fleet.b.ah_env(
        &log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "other",
            "--device-code",
        ],
        &issuer,
    );
    log.check(
        !ok && stderr.contains("device_code_unavailable"),
        "a server answering 404 refuses the flow, naming the browser flow",
    );

    assert_held_secrets_stay_home(
        &log,
        &fleet,
        &[
            (
                "A",
                a_login["tokens"]["refresh_token"].as_str().expect("token"),
            ),
            (
                "B",
                b_login["tokens"]["refresh_token"].as_str().expect("token"),
            ),
        ],
        &["acct-shared", "user-shared"],
    );
}

/// Implementation note 1 of `specs/Vault-Account-Credentials.md`: a
/// credential minted in an existing account is written to the account's own
/// key path, and this release keeps one credential of an account per
/// device. A second credential of the account on a device that holds one is
/// never written over the first one's key file: `add` and `import` are
/// refused before any sign-in (naming `reauth`); `mint` re-mints the
/// credential held here in place, which stays one credential of this device.
/// A device the vault does not record as holding the account, but with a key
/// file at its key path, is refused before anything is signed in, and the
/// file is left as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_credential_of_one_account_never_overwrites_a_key_file_on_one_device() {
    let log = TestLog::new(
        "a_second_credential_of_one_account_never_overwrites_a_key_file_on_one_device",
    );
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-one", "user-one").await;
    let issuer = [("AH_CODEX_AUTH_ISSUER", auth.base_url.as_str())];
    let mint = [
        "credentials",
        "mint",
        "--provider",
        "codex",
        "--account",
        "work",
        "--device-code",
    ];

    let (ok, _, _) = fleet.a.ah_env(&log, &mint, &issuer);
    log.check(ok, "A's device-code mint of a new account succeeds");
    fleet.a.sync(&log, &fleet.relay, "sync");
    let a_first = fleet.a.key("work", "codex").expect("A's key file");
    let families = auth.families().len();

    // `add` and `import` of the account A holds: refused, nothing signed in,
    // A's key file unchanged.
    let (ok, _, stderr) = fleet.a.ah(&log, &["credentials", "add", "codex", "work"]);
    log.check(
        !ok && stderr.contains("holds a credential") && stderr.contains("reauth"),
        format!("`add` into the account A holds is refused, naming reauth: {stderr}"),
    );
    fleet.a.write_native_codex_login(&auth.new_login());
    let families = families + 1;
    let (ok, _, stderr) = fleet.a.ah(&log, &["credentials", "import", "codex", "work"]);
    log.check(
        !ok && stderr.contains("holds a credential"),
        format!("`import` into the account A holds is refused: {stderr}"),
    );
    log.check(
        fleet.a.key("work", "codex").as_ref() == Some(&a_first),
        "A's key file is unchanged",
    );
    log.check(auth.families().len() == families, "nothing was signed in");

    // `mint` re-mints A's credential in place: still one credential of A.
    let (ok, _, _) = fleet.a.ah_env(&log, &mint, &issuer);
    log.check(ok, "A's re-mint succeeds");
    let a_second = fleet.a.key("work", "codex").expect("A's key file");
    log.check(
        a_second["tokens"]["refresh_token"] != a_first["tokens"]["refresh_token"],
        "the re-mint replaced A's login in place",
    );
    fleet.a.sync(&log, &fleet.relay, "sync");
    let listed = listed_credentials(&log, &fleet.a, "Codex", "work");
    log.check(
        listed
            .values()
            .filter(|credential| credential["holder"]["device"] == fleet.a_device.as_str())
            .count()
            == 1,
        format!("A holds one credential of the account: {listed:?}"),
    );

    // B holds nothing of the account, but a key file is at its key path
    // (a copy the registry does not list): refused before any sign-in.
    fleet.b.sync(&log, &fleet.relay, "pull");
    std::fs::create_dir_all(fleet.b.credentials().join("keys/work")).expect("key dir");
    let stray = json!({"auth_mode": "chatgpt", "tokens": {"refresh_token": "fake-stray-0001"}});
    fleet.b.write_key("work", "codex", &stray);
    let families = auth.families().len();
    let (ok, _, stderr) = fleet.b.ah_env(&log, &mint, &issuer);
    log.check(
        !ok && stderr.contains("already on this device")
            && stderr.contains("nothing was signed in"),
        format!("B's mint over a key file it does not hold is refused: {stderr}"),
    );
    log.check(auth.families().len() == families, "B signed nothing in");
    log.check(
        fleet.b.key("work", "codex") == Some(stray),
        "the key file at B's key path is unchanged",
    );
}

/// Q84, Q85 path 4: importing the agent's own login into an account the
/// vault lists needs the operator's confirmation on a terminal that it was
/// signed in on this device. Without a terminal it is refused
/// (`import_into_existing_account`) and nothing is stored; on a terminal it
/// is recorded as a credential of the account (`minted_by = "import"`), and
/// the agent's own copy is retired (renamed, after the per-file
/// confirmation). A login of another provider account is refused
/// (`account_identity_mismatch`), and the same account's login under a new
/// name too (`account_exists_under_other_name`, Q82 rule 2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_into_an_existing_account_needs_the_operators_confirmation() {
    let log = TestLog::new("import_into_an_existing_account_needs_the_operators_confirmation");
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-import", "user-import").await;
    let rotating = Some(CredentialKind::RotatingToken);
    let a_login = auth.new_login();
    store(
        &fleet.a,
        "work",
        AgentSoftware::Codex,
        &a_login,
        rotating,
        None,
    )
    .await;
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");

    // B signed in with Codex itself: a token family of its own.
    let b_login = auth.new_login();
    let native = fleet.b.write_native_codex_login(&b_login);
    let (ok, _, stderr) = fleet.b.ah(&log, &["credentials", "import", "codex", "work"]);
    log.check(
        !ok && stderr.contains("import_into_existing_account")
            && stderr.contains("credentials add codex work"),
        "without a terminal the import is refused, naming `add`",
    );
    log.check(fleet.b.key("work", "codex").is_none(), "nothing was stored");
    log.check(native.is_file(), "the agent's own login is untouched");

    let run = fleet.b.ah_on_pty(&log, &["credentials", "import", "codex", "work"], &[]);
    log.check(run.success, "on a terminal the import succeeds");
    log.check(
        run.terminal.contains("signed in on this device") && run.prompts >= 2,
        "it asked whether the login was signed in here, and to move the agent's own copy",
    );
    log.check(!native.is_file(), "the agent's own copy is retired");
    log.check(
        retired_files_under(&fleet.b.home).len() == 1,
        "renamed, never deleted",
    );
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    let credentials = listed_credentials(&log, &fleet.a, "Codex", "work");
    log.check(
        credentials.len() == 2
            && credentials.get("laptop-b").is_some_and(|credential| {
                credential["minted_by"] == "import"
                    && credential["holder"]["device"] == fleet.b_device.as_str()
            }),
        format!("A lists B's imported credential: {credentials:?}"),
    );

    // Another provider account's login is never attached.
    auth.set_identity("acct-other", "user-other");
    let other = auth.new_login();
    fleet.custodian.sync(&log, &fleet.relay, "pull");
    fleet.custodian.write_native_codex_login(&other);
    let run = fleet
        .custodian
        .ah_on_pty(&log, &["credentials", "import", "codex", "work"], &[]);
    log.check(
        !run.success && run.terminal.contains("account_identity_mismatch") && run.prompts == 0,
        "a login of another account is refused before any prompt",
    );
    log.check(
        fleet.custodian.key("work", "codex").is_none(),
        "nothing was stored",
    );

    // The account's login under a new name is never a second account.
    auth.set_identity("acct-import", "user-import");
    fleet.custodian.write_native_codex_login(&auth.new_login());
    let (ok, _, stderr) =
        fleet.custodian.ah(&log, &["credentials", "import", "codex", "work-again"]);
    log.check(
        !ok && stderr.contains("account_exists_under_other_name") && stderr.contains("work"),
        "a new name for the account's identity is refused, naming the account",
    );
    log.check(
        fleet.custodian.key("work-again", "codex").is_none(),
        "nothing was stored",
    );
}

/// Q69, Q71: two devices claim one login (a copy of the same refresh token,
/// as a login materialized from a sealed copy on both would be). A records
/// it first; B claims it from a read that did not see A's claim (the relay
/// hides A's credential entry from B's listing), so B's write is refused
/// with `409` (the claim's compare-and-set): the merge keeps the earlier
/// claim, and B's copy is retired (renamed, never deleted). The vault ends
/// with one credential and one holder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_devices_claiming_one_login_end_with_one_holder() {
    let log = TestLog::new("two_devices_claiming_one_login_end_with_one_holder");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    const SHARED: &str = "fake-refresh-claimed-twice-0001";
    let login = codex_login("acct-fixture-c", "user-fixture-c", SHARED);
    store(&fleet.a, "x", AgentSoftware::Codex, &login, rotating, None).await;
    store(&fleet.b, "x", AgentSoftware::Codex, &login, rotating, None).await;

    fleet.a.sync(&log, &fleet.relay, "sync");
    let claims: Vec<String> = fleet
        .relay
        .stored_objects()
        .into_keys()
        .filter(|id| id.starts_with("cred_x_codex_"))
        .collect();
    log.check(
        claims.len() == 1,
        format!("A's claim is on the relay: {claims:?}"),
    );
    fleet.relay.hide_from_listing(&claims[0]);

    let b_sync = fleet.b.sync(&log, &fleet.relay, "sync");
    log.check(
        b_sync.to_string().contains("claimed this login first"),
        format!(
            "B is told another device claimed it first: {}",
            b_sync["registry"]
        ),
    );
    fleet.relay.show_in_listing(&claims[0]);
    log.check(
        retired_files_under(&fleet.b.credentials()).len() == 1,
        "B's copy is retired, renamed",
    );
    for host in [&fleet.a, &fleet.b, &fleet.custodian] {
        host.sync(&log, &fleet.relay, "sync");
    }
    let credentials = relay_credentials(&fleet, "x", "codex");
    log.check(
        credentials.len() == 1 && credentials[0]["holder"]["device"] == fleet.a_device.as_str(),
        format!("one credential, held by A: {credentials:?}"),
    );
    for (device, host) in [
        ("A", &fleet.a),
        ("B", &fleet.b),
        ("custodian", &fleet.custodian),
    ] {
        let listed = listed_credentials(&log, host, "Codex", "x");
        log.check(
            listed.values().filter(|credential| credential["state"] == "active").count() == 1
                && listed
                    .values()
                    .filter(|credential| credential["state"] == "active")
                    .all(|credential| credential["holder"]["device"] == fleet.a_device.as_str()),
            format!("{device}: one active credential, A's: {listed:?}"),
        );
    }
}

/// Q69 (Open Question 6, Option A): while a custodian exists, a workstation
/// does not claim a copy of a login an older release sealed for every
/// device, even when the operator names it (`push --account`) and confirms
/// on a terminal: the copy stays on the relay, unclaimed, and the
/// workstation's login is kept (not retired).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workstation_never_claims_a_sealed_copy_while_a_custodian_exists() {
    let log = TestLog::new("a_workstation_never_claims_a_sealed_copy_while_a_custodian_exists");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    // The custodian holds and serves a login: a custodian exists.
    let mut held = HolderRecord::new(fleet.custodian_device.clone(), "");
    held.since = "2026-10-20T08:00:00Z".parse().expect("time");
    store(
        &fleet.custodian,
        "served",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-s1",
            "user-fixture-s1",
            "fake-refresh-served-0001",
        ),
        rotating,
        Some(held),
    )
    .await;
    fleet.custodian.sync(&log, &fleet.relay, "sync");

    // An older release sealed `old` for every device; A has the login.
    const OLD: &str = "fake-refresh-sealed-old-0001";
    let old_login = codex_login("acct-fixture-o", "user-fixture-o", OLD);
    let old = store(
        &fleet.a,
        "old",
        AgentSoftware::Codex,
        &old_login,
        rotating,
        None,
    )
    .await;
    {
        let mut vault = Vault::open(fleet.custodian.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let id = vault
            .seal_registry_credential(
                "old",
                "codex",
                &RegistryVaultPayload::from_account(&old, old_login.clone(), None)
                    .to_bytes()
                    .expect("bytes"),
            )
            .expect("seal the older release's copy");
        let sealed = vault.read_sealed_object(&id).expect("read").expect("sealed");
        fleet
            .relay
            .replay_object(&id, encode(&WireObject::Personal(sealed)).expect("encode"));
        vault.lock();
    }
    let before = fleet.relay.stored_objects()["acct_old_codex"].clone();

    let run = fleet.a.ah_on_pty(
        &log,
        &[
            "credentials",
            "--json",
            "push",
            "--server",
            &fleet.relay.base_url,
            "--account",
            "codex:old",
        ],
        &[],
    );
    log.check(run.success, "the push succeeds");
    log.check(
        run.stdout.contains("while a custodian exists") && run.prompts == 0,
        format!(
            "A does not claim the copy, and asks nothing: {}",
            run.stdout
        ),
    );
    log.check(
        fleet.relay.stored_objects()["acct_old_codex"] == before,
        "the relay still has the older release's copy, unclaimed",
    );
    log.check(
        relay_credentials(&fleet, "old", "codex").is_empty(),
        "no credential of it is recorded",
    );
    log.check(
        fleet.a.key("old", "codex").is_some()
            && retired_files_under(&fleet.a.credentials()).is_empty(),
        "A's login is kept, not retired",
    );
}

/// Q89, Q73: retire and remove at both levels, from a device that holds
/// nothing of the account. A credential held by another device is destroyed
/// only after a confirmation on a terminal, or with `--force`; its holder
/// deletes its key file at its next sync while the account stays usable
/// through the other credential; the account's retire stops every holder;
/// a retired copy (a copy of the custodian's login B had) is kept until the
/// operator removes it, and that removal deletes only the copy; the next
/// removes the account everywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retire_and_remove_at_both_levels_from_a_device_that_holds_nothing() {
    let log = TestLog::new("retire_and_remove_at_both_levels_from_a_device_that_holds_nothing");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    let mut held = HolderRecord::new(fleet.custodian_device.clone(), "");
    held.since = "2026-10-20T08:00:00Z".parse().expect("time");
    let custodian_login = codex_login("acct-fixture-a", "user-fixture-a", CUSTODIAN_WORK_A);
    store(
        &fleet.custodian,
        "work-a",
        AgentSoftware::Codex,
        &custodian_login,
        rotating,
        Some(held),
    )
    .await;
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    store(
        &fleet.a,
        "work-a",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-a", "user-fixture-a", A_WORK_A),
        rotating,
        None,
    )
    .await;
    fleet.a.sync(&log, &fleet.relay, "sync");
    // B has a copy of the custodian's login: its sync retires it (Q76).
    store(
        &fleet.b,
        "work-a",
        AgentSoftware::Codex,
        &custodian_login,
        rotating,
        None,
    )
    .await;
    fleet.b.sync(&log, &fleet.relay, "sync");
    let b_retired = retired_files_under(&fleet.b.credentials());
    log.check(
        b_retired.len() == 1,
        "B's copy of the custodian's login is retired",
    );

    // The credential level, without a terminal: refused unless --force.
    let (ok, _, stderr) = fleet.b.ah(&log, &["credentials", "retire", "codex:work-a/laptop-a"]);
    log.check(
        !ok && stderr.contains("--force") && stderr.contains("laptop-a"),
        "retiring A's credential without a terminal is refused, naming its holder",
    );
    let retired = fleet.b.ah_json(&log, &["retire", "codex:work-a/laptop-a", "--force"]);
    log.check(
        retired["action"] == "retired",
        format!("retired: {retired}"),
    );
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    log.check(
        fleet.a.key("work-a", "codex").is_none(),
        "A deleted its key file at its sync",
    );
    log.check(
        fleet.custodian.key("work-a", "codex").is_some(),
        "the custodian keeps serving the account",
    );
    let credentials = listed_credentials(&log, &fleet.a, "Codex", "work-a");
    log.check(
        credentials["laptop-a"]["state"] == "retired"
            && credentials["laptop-a"]["secret_here"] == false
            && credentials["proxy-host"]["state"] == "active",
        format!("A lists its credential retired and the account active: {credentials:?}"),
    );

    // The account level: every holder stops.
    let (ok, _, _) = fleet.b.ah(&log, &["credentials", "retire", "codex:work-a", "--force"]);
    log.check(ok, "retiring the account succeeds");
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    log.check(
        fleet.custodian.key("work-a", "codex").is_none(),
        "the custodian deleted its key file at its sync",
    );
    for (device, host) in [("A", &fleet.a), ("custodian", &fleet.custodian)] {
        let report = host.ah_json(&log, &["list"]);
        let work = listed(&report, "Codex", "work-a").expect("still listed");
        log.check(
            work["state"] == "retired"
                && credentials_by_label(work, "credentials")
                    .values()
                    .all(|c| c["secret_here"] == false),
            format!("{device}: the account is listed retired, no secret here: {work}"),
        );
    }
    log.check(
        b_retired.iter().all(|path| path.is_file()),
        "B's retired copy is kept",
    );

    // Remove: the retired copy first, and nothing else in that run.
    let (ok, _, _) = fleet.b.ah(&log, &["credentials", "remove", "codex:work-a"]);
    log.check(ok, "the first removal succeeds");
    log.check(
        b_retired.iter().all(|path| !path.exists()),
        "B's retired copy is deleted",
    );
    fleet.b.sync(&log, &fleet.relay, "sync");
    let entry: Value = serde_json::from_slice(&fleet.opened_relay_objects()["acct_work-a_codex"])
        .expect("account entry");
    log.check(
        entry["entry"]["state"] == "retired",
        format!("the account is not removed in the same run: {entry}"),
    );
    let (ok, _, _) = fleet.b.ah(&log, &["credentials", "remove", "codex:work-a", "--force"]);
    log.check(ok, "the second removal succeeds");
    fleet.b.sync(&log, &fleet.relay, "sync");
    for host in [&fleet.a, &fleet.custodian] {
        host.sync(&log, &fleet.relay, "sync");
    }
    for (device, host) in [
        ("A", &fleet.a),
        ("B", &fleet.b),
        ("custodian", &fleet.custodian),
    ] {
        let report = host.ah_json(&log, &["list"]);
        log.check(
            listed(&report, "Codex", "work-a").is_none(),
            format!("{device}: the removed account is not listed: {report}"),
        );
    }
}

/// Q89, Q88: removing one credential settles a `concurrent_creation` flag.
/// Two workstations recorded one name independently (as in
/// `two_independent_creations_of_one_name_keep_every_credential_listed`);
/// A removes B's credential: B deletes its key file at its next sync, and
/// every device lists the account with A's credential alone, unflagged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_one_credential_settles_a_concurrent_creation() {
    let log = TestLog::new("removing_one_credential_settles_a_concurrent_creation");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    let server = fleet.relay.base_url.clone();
    store(
        &fleet.a,
        "twin",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-t",
            "user-fixture-t",
            "fake-refresh-twin-a-0001",
        ),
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
        &codex_login(
            "acct-fixture-t",
            "user-fixture-t",
            "fake-refresh-twin-b-0001",
        ),
        rotating,
        None,
    )
    .await;
    fleet.b.ah_json(&log, &["sync", "--server", &server]);
    drop(hidden);
    let (_, b_ciphertext) = fleet.relay.stored_objects()["acct_twin_codex"].clone();
    fleet.relay.replay_object("acct_twin_codex", b_ciphertext);
    for _ in 0..2 {
        fleet.a.ah_json(&log, &["sync", "--server", &server]);
        fleet.b.ah_json(&log, &["sync", "--server", &server]);
    }
    let before = listed_credentials(&log, &fleet.a, "Codex", "twin");
    log.check(
        before.get("laptop-b").is_some_and(|c| c["conflict"] == "concurrent_creation"),
        format!("B's credential is flagged: {before:?}"),
    );

    let (ok, _, _) = fleet.a.ah(
        &log,
        &["credentials", "remove", "codex:twin/laptop-b", "--force"],
    );
    log.check(ok, "A removes B's credential");
    fleet.a.ah_json(&log, &["sync", "--server", &server]);
    fleet.b.ah_json(&log, &["sync", "--server", &server]);
    fleet.custodian.ah_json(&log, &["pull", "--server", &server]);
    log.check(
        fleet.b.key("twin", "codex").is_none(),
        "B deleted its key file",
    );
    for (device, host) in [
        ("A", &fleet.a),
        ("B", &fleet.b),
        ("custodian", &fleet.custodian),
    ] {
        let credentials = listed_credentials(&log, host, "Codex", "twin");
        log.check(
            credentials.len() == 1
                && credentials.get("laptop-a").is_some_and(|c| c["conflict"].is_null()),
            format!("{device}: A's credential alone, unflagged: {credentials:?}"),
        );
    }
}

/// Q82 rule 5: accounts found to share an identity are reported, never
/// merged, until the operator runs `merge`; a merge of two different claimed
/// identities is refused; a merge re-records the absorbed account's
/// credential under the target (id and holder kept, label suffixed), makes
/// the old name an alias, keeps the key file where it is, and running it
/// again changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_joins_two_accounts_of_one_identity_and_refuses_two_identities() {
    let log = TestLog::new("merge_joins_two_accounts_of_one_identity_and_refuses_two_identities");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    let held = || {
        let mut held = HolderRecord::new(fleet.custodian_device.clone(), "");
        held.since = "2026-10-20T08:00:00Z".parse().expect("time");
        Some(held)
    };
    store(
        &fleet.custodian,
        "work-a",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-m",
            "user-fixture-m",
            "fake-refresh-merge-a-0001",
        ),
        rotating,
        held(),
    )
    .await;
    store(
        &fleet.custodian,
        "work-a2",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-m",
            "user-fixture-m",
            "fake-refresh-merge-a2-0001",
        ),
        rotating,
        held(),
    )
    .await;
    store(
        &fleet.custodian,
        "work-b",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-n",
            "user-fixture-n",
            "fake-refresh-merge-b-0001",
        ),
        rotating,
        held(),
    )
    .await;
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "pull");
    let report = fleet.a.ah_json(&log, &["list"]);
    log.check(
        listed(&report, "Codex", "work-a")
            .is_some_and(|a| a["identity_shared_with"] == json!(["work-a2"])),
        "the shared identity is reported, nothing merged",
    );
    let key_before =
        std::fs::read(fleet.custodian.credentials().join("keys/work-a2/codex.json")).expect("key");

    let (ok, _, stderr) = fleet.a.ah(
        &log,
        &[
            "credentials",
            "merge",
            "codex:work-a2",
            "--into",
            "codex:work-b",
        ],
    );
    log.check(
        !ok && stderr.contains("account_identity_mismatch"),
        "two identities are never merged",
    );

    let merged = fleet.a.ah_json(&log, &["merge", "codex:work-a2", "--into", "codex:work-a"]);
    log.check(merged["action"] == "merged", format!("merged: {merged}"));
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");
    let versions = fleet.relay.stored_objects();
    let again = fleet.a.ah_json(&log, &["merge", "codex:work-a2", "--into", "codex:work-a"]);
    log.check(
        again["credentials"] == json!([]),
        format!("a second run re-records nothing: {again}"),
    );
    fleet.a.sync(&log, &fleet.relay, "sync");
    log.check(
        fleet
            .relay
            .stored_objects()
            .iter()
            .filter(|(id, _)| id.starts_with("acct_") || id.starts_with("cred_"))
            .all(|(id, (version, _))| versions.get(id).map(|(v, _)| v) == Some(version)),
        "the second run wrote nothing",
    );

    for (device, host) in [
        ("A", &fleet.a),
        ("B", &fleet.b),
        ("custodian", &fleet.custodian),
    ] {
        let report = host.ah_json(&log, &["list"]);
        log.check(
            listed(&report, "Codex", "work-a2").is_none(),
            format!("{device}: work-a2 is not listed"),
        );
        let work_a = listed(&report, "Codex", "work-a").expect("work-a");
        let credentials = credentials_by_label(work_a, "credentials");
        log.check(
            credentials.len() == 2
                && credentials.values().all(|c| {
                    c["holder"]["device"] == fleet.custodian_device.as_str()
                        && c["secret_here"] == (device == "custodian")
                }),
            format!("{device}: work-a has both credentials, held by the custodian: {work_a}"),
        );
        if device != "custodian" {
            log.check(
                work_a["aliases"]
                    .as_array()
                    .is_some_and(|aliases| aliases.contains(&json!("work-a2"))),
                format!("{device}: the old name is an alias: {work_a}"),
            );
        }
    }
    log.check(
        std::fs::read(fleet.custodian.credentials().join("keys/work-a2/codex.json")).expect("key")
            == key_before,
        "the merge moved no key file",
    );
}

/// Q72 per credential (Q92), the handing device's crash table. A hands its
/// credentials over to the custodian (the proxy registration names its
/// store); each handover is interrupted after one of its steps, reproduced
/// by writing exactly what the step leaves (the journal, the renamed key
/// file, the sealed objects), and completed by A's next sync and the
/// custodian's pull. At every point at most one device holds a non-retired
/// copy and a restorable copy exists; A's retired copy is not removed while
/// its journal exists; at the end the custodian holds each credential
/// (`handed over from` A, the same credential id) and A keeps its retired
/// copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handover_interrupted_after_each_step_of_the_handing_device_completes() {
    use ah_credentials::vault_account::handover::{
        HANDOVER_JOURNAL_FORMAT, HandoverJournal, HandoverStep, read_handover_journal,
        write_handover_journal,
    };
    let log =
        TestLog::new("a_handover_interrupted_after_each_step_of_the_handing_device_completes");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    let unreachable = [(
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
        "http://127.0.0.1:9/oauth/token",
    )];
    let refresh = |name: &str| format!("fake-refresh-handover-{name}-0001");
    let config = fleet.a.config();
    for name in ["d2", "d3", "d4"] {
        store(
            &fleet.a,
            name,
            AgentSoftware::Codex,
            &codex_login(&format!("acct-h-{name}"), "user-h", &refresh(name)),
            rotating,
            None,
        )
        .await;
    }
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.register();
    let a_registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let credential_id = |name: &str| {
        a_registry
            .find_account_by_name_and_agent(name, &AgentSoftware::Codex)
            .and_then(|account| account.credentials.iter().find(|c| c.key_path.is_some()))
            .map(|credential| credential.id.clone())
            .expect("A's credential id")
    };
    let journal = |name: &str, step: HandoverStep, retired: &str| HandoverJournal {
        format: HANDOVER_JOURNAL_FORMAT.into(),
        credential_id: credential_id(name),
        target: fleet.custodian_device.clone(),
        started_at: chrono::Utc::now(),
        refresh_token_sha256: sha256_hex(&refresh(name)),
        step,
        retired_key_file: Some(retired.to_string()),
    };
    let key_dir = |name: &str| fleet.a.credentials().join(format!("keys/{name}"));

    // D2: the journal written, nothing else.
    write_handover_journal(
        &config,
        "d2",
        AgentSoftware::Codex,
        &journal(
            "d2",
            HandoverStep::Started,
            "codex.json.retired-20261027T000000Z",
        ),
    )
    .await
    .expect("journal");
    // D3: the copies retired under the recorded name, nothing sealed.
    let retired_d3 = "codex.json.retired-20261027T000001Z";
    write_handover_journal(
        &config,
        "d3",
        AgentSoftware::Codex,
        &journal("d3", HandoverStep::Started, retired_d3),
    )
    .await
    .expect("journal");
    let d3 = a_registry
        .find_account_by_name_and_agent("d3", &AgentSoftware::Codex)
        .cloned()
        .expect("d3");
    ah_credentials::custody::retire_account_while_locked_as(
        &config,
        &d3,
        HolderRecord::new(fleet.custodian_device.clone(), sha256_hex(&refresh("d3"))),
        &key_dir("d3").join(retired_d3),
    )
    .await
    .expect("retire d3");
    // D4: sealed locally (the handover object and the pending entry), not
    // uploaded.
    let retired_d4 = "codex.json.retired-20261027T000002Z";
    write_handover_journal(
        &config,
        "d4",
        AgentSoftware::Codex,
        &journal("d4", HandoverStep::Sealed, retired_d4),
    )
    .await
    .expect("journal");
    let d4 = a_registry
        .find_account_by_name_and_agent("d4", &AgentSoftware::Codex)
        .cloned()
        .expect("d4");
    ah_credentials::custody::retire_account_while_locked_as(
        &config,
        &d4,
        HolderRecord::new(fleet.custodian_device.clone(), sha256_hex(&refresh("d4"))),
        &key_dir("d4").join(retired_d4),
    )
    .await
    .expect("retire d4");
    {
        let mut vault = Vault::open(fleet.a.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let mut envelope = RegistryVaultPayload::from_account(
            &d4,
            codex_login("acct-h-d4", "user-h", &refresh("d4")),
            None,
        );
        envelope.handover_to = Some(fleet.custodian_device.clone());
        vault
            .seal_handover(
                &fleet.custodian_device,
                "d4",
                "codex",
                &envelope.to_bytes().expect("b"),
            )
            .expect("seal the handover object");
        let id = format!("cred_d4_codex_{}", credential_id("d4"));
        let object = vault.read_sealed_object(&id).expect("read").expect("A's entry");
        let mut entry: Value =
            serde_json::from_slice(&vault.open_sealed_object(&object).expect("open"))
                .expect("json");
        entry["holder"] = json!({
            "device": fleet.custodian_device,
            "since": chrono::Utc::now(),
            "handed_over_refresh_token_sha256": sha256_hex(&refresh("d4")),
            "serves": "llm-proxy",
            "custody": "handover-pending",
            "handover_from": fleet.a_device,
        });
        entry["entry"]["revision"] =
            json!(entry["entry"]["revision"].as_u64().expect("revision") + 1);
        vault
            .seal_personal_with_id(&id, &serde_json::to_vec(&entry).expect("b"))
            .expect("seal");
        vault.lock();
    }

    // In D3 and D4 nobody holds a non-retired copy; the retired file is the
    // restorable one, and it is not removed while its journal exists.
    for name in ["d3", "d4"] {
        log.check(
            fleet.a.key(name, "codex").is_none(),
            format!("{name}: A's key file is retired"),
        );
    }
    let (ok, _, stderr) = fleet.a.ah(&log, &["credentials", "remove", "codex:d3"]);
    log.check(
        !ok && stderr.contains("handover"),
        "the retired copy is not removed while its journal exists",
    );
    log.check(
        key_dir("d3").join(retired_d3).is_file(),
        "the retired copy is still there",
    );

    // Recovery: A's push (D2 starts over and completes; D3 reseals; D4
    // uploads), the custodian's pull takes each, A's sync drops the journals.
    let (ok, _, _) = fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "push",
            "--server",
            &fleet.relay.base_url,
            "--include-rotating",
            "--account",
            "codex:d2",
        ],
        &unreachable,
    );
    log.check(ok, "A's push succeeds");
    fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "sync",
            "--server",
            &fleet.relay.base_url,
        ],
        &unreachable,
    );
    let (ok, _, _) = fleet.custodian.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "pull",
            "--server",
            &fleet.relay.base_url,
        ],
        &unreachable,
    );
    log.check(ok, "the custodian's pull succeeds");
    fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "sync",
            "--server",
            &fleet.relay.base_url,
        ],
        &unreachable,
    );

    for name in ["d2", "d3", "d4"] {
        log.check(
            read_handover_journal(&config, name, AgentSoftware::Codex)
                .await
                .expect("read")
                .is_none(),
            format!("{name}: A's journal is gone"),
        );
        let custodian_key = fleet.custodian.key(name, "codex").expect("the custodian holds it");
        log.check(
            custodian_key["tokens"]["refresh_token"] == refresh(name),
            format!("{name}: the custodian has the login"),
        );
        log.check(
            fleet.a.key(name, "codex").is_none(),
            format!("{name}: A holds no live copy"),
        );
        log.check(
            retired_files_under(&key_dir(name)).len() == 1,
            format!("{name}: A keeps its retired copy"),
        );
        let credentials = relay_credentials(&fleet, name, "codex");
        log.check(
            credentials.len() == 1
                && credentials[0]["credential"]["id"] == credential_id(name).as_str()
                && credentials[0]["holder"]["device"] == fleet.custodian_device.as_str()
                && credentials[0]["holder"]["custody"] == "held"
                && credentials[0]["holder"]["handover_from"] == fleet.a_device.as_str(),
            format!(
                "{name}: one credential, held by the custodian, handed over from A: {credentials:?}"
            ),
        );
    }
}

/// Q72 per credential (Q92), the target's crash table. A hands a credential
/// over normally; the custodian's intake is interrupted after T1 (opened,
/// nothing stored) or T2 (stored, the entry not updated), reproduced by
/// writing what the step leaves. The custodian's next pass completes it:
/// T1 opens the handover again; T2 publishes `held` (its key file is the
/// one copy) and tombstones the handover object. A's journal goes when it
/// sees the entry held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_intake_interrupted_after_each_step_of_the_target_completes() {
    use ah_credentials::vault_account::handover::{
        INTAKE_JOURNAL_FORMAT, IntakeJournal, IntakeStep, read_handover_journal,
        read_intake_journal, write_intake_journal,
    };
    let log = TestLog::new("an_intake_interrupted_after_each_step_of_the_target_completes");
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    let unreachable = [(
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
        "http://127.0.0.1:9/oauth/token",
    )];
    let refresh = |name: &str| format!("fake-refresh-intake-{name}-0001");
    for name in ["t1", "t2"] {
        store(
            &fleet.a,
            name,
            AgentSoftware::Codex,
            &codex_login(&format!("acct-i-{name}"), "user-i", &refresh(name)),
            rotating,
            None,
        )
        .await;
    }
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.register();
    let (ok, _, _) = fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "push",
            "--server",
            &fleet.relay.base_url,
            "--include-rotating",
        ],
        &unreachable,
    );
    log.check(ok, "A hands both over");
    let custodian = fleet.custodian.config();

    // The custodian's vault receives the handover objects and A's pending
    // entries (the vault sync alone, as a pull does before it takes them).
    {
        let mut vault = Vault::open(fleet.custodian.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let client = ah_vault_sync_client::VaultSyncClient::new(
            ah_vault_sync_client::VaultSyncTransport::new(
                url::Url::parse(&fleet.relay.base_url).expect("relay url"),
                "test-access-token",
            ),
        );
        let mut report = ah_vault_sync_client::SyncReport::default();
        client.pull(&mut vault, &mut report).await.expect("pull the objects");
        vault.lock();
    }
    let handover_id = |name: &str| format!("handover_{}_acct_{name}_codex", fleet.custodian_device);

    // T1: opened, nothing stored.
    write_intake_journal(
        &custodian,
        "t1",
        AgentSoftware::Codex,
        &IntakeJournal {
            format: INTAKE_JOURNAL_FORMAT.into(),
            object_id: handover_id("t1"),
            credential_id: String::new(),
            handover_from: fleet.a_device.clone(),
            refresh_token_sha256: sha256_hex(&refresh("t1")),
            step: IntakeStep::Opened,
        },
    )
    .await
    .expect("journal");
    // T2: stored (the key file and the holder record), the entry pending.
    let t2 = {
        let mut account = Account::new("t2".into(), AgentSoftware::Codex);
        account.credential_kind = rotating;
        ah_credentials::custody::commit_custody(
            &custodian,
            account,
            &codex_login("acct-i-t2", "user-i", &refresh("t2")),
            &fleet.custodian_device,
        )
        .await
        .expect("store t2")
    };
    write_intake_journal(
        &custodian,
        "t2",
        AgentSoftware::Codex,
        &IntakeJournal {
            format: INTAKE_JOURNAL_FORMAT.into(),
            object_id: handover_id("t2"),
            credential_id: String::new(),
            handover_from: fleet.a_device.clone(),
            refresh_token_sha256: sha256_hex(&refresh("t2")),
            step: IntakeStep::Stored,
        },
    )
    .await
    .expect("journal");
    drop(t2);
    // T2: one holder (the custodian), A's retired file a restorable copy.
    log.check(
        fleet.a.key("t2", "codex").is_none(),
        "t2: A holds no live copy",
    );
    log.check(
        fleet.custodian.key("t2", "codex").is_some(),
        "t2: the custodian has stored it",
    );

    let (ok, _, _) = fleet.custodian.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "sync",
            "--server",
            &fleet.relay.base_url,
        ],
        &unreachable,
    );
    log.check(ok, "the custodian's sync completes both intakes");
    fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "sync",
            "--server",
            &fleet.relay.base_url,
        ],
        &unreachable,
    );

    for name in ["t1", "t2"] {
        log.check(
            read_intake_journal(&custodian, name, AgentSoftware::Codex)
                .await
                .expect("read")
                .is_none(),
            format!("{name}: the custodian's journal is gone"),
        );
        log.check(
            read_handover_journal(&fleet.a.config(), name, AgentSoftware::Codex)
                .await
                .expect("read")
                .is_none(),
            format!("{name}: A's journal is gone"),
        );
        log.check(
            fleet
                .custodian
                .key(name, "codex")
                .is_some_and(|login| login["tokens"]["refresh_token"] == refresh(name)),
            format!("{name}: the custodian holds the login"),
        );
        let credentials = relay_credentials(&fleet, name, "codex");
        log.check(
            credentials.len() == 1
                && credentials[0]["holder"]["device"] == fleet.custodian_device.as_str()
                && credentials[0]["holder"]["custody"] == "held",
            format!("{name}: held by the custodian: {credentials:?}"),
        );
        let relay = fleet.opened_relay_objects();
        let handover = relay.get(&handover_id(name));
        log.check(
            handover.is_none_or(|bytes| !contains(bytes, &refresh(name))),
            format!("{name}: the relay keeps no ciphertext of the token in the handover object"),
        );
    }
}
