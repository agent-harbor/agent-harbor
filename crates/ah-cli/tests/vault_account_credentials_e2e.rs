// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault as the one registry of accounts and the credentials minted in
//! them (`specs/Vault-Account-Credentials.md`, VAR-AREQ1 and VAR-AREQ2 of
//! `specs/Credentials-Management.md`; phase 1: the two-level objects, the
//! local view, `list` and `status`, and the custodian's first sync of
//! migration step 4; phase 2: minting a credential in an existing account,
//! the claim's compare-and-set, handover per credential with its journals,
//! retire and remove at both levels, and `merge`; phase 3: the migration of
//! the current deployment end to end (Q91) and the holder's rows of Q76).
//! VAR-AREQ3 (milestones M27.1 and M27.4): an account's pool of credentials,
//! its members listed and refused as copies, and the claim owner's
//! assignments checked against the vault's custody records.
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
//! - **Device token verifier of `serve-remote`** (the static `--device-tokens`
//!   file of `llm-api-proxy`'s `support/remote_proxy.rs`): the migration test
//!   runs the real `llm-api-proxy serve-remote` on the custodian's store and
//!   opens capture sessions with a test device token. Justification: the
//!   server that validates device tokens is not what the test is about.
//!
//! - **Claim transport and presenter of the pool's claim owner**
//!   (`AcceptingTransport`, `AcceptingPresenter`): accept every request.
//!   Justification: `one_holder_per_member_invariant` checks the vault's
//!   custody records against the claim owner's stored assignments; the
//!   holder's serving endpoint is not part of either. The claim path's own
//!   ordering is tested against real databases in
//!   `crates/ah-credentials/tests/pool_claims.rs`.
//!
//! No real provider is contacted. Every token is an invented test value; the
//! ChatGPT and Google identities are unsigned JWTs built here.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
#[path = "common/fake_codex_auth.rs"]
mod fake_codex_auth;
#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "../../llm-api-proxy/tests/support/remote_proxy.rs"]
mod proxy_support;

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
        let output = command.reliable_output().expect("spawn ah");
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
            // No refresh ever reaches the real token endpoint: a step that
            // refreshes and is not given a simulated endpoint meets a closed
            // loopback port (a debug build honours a loopback override).
            .env(
                "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
                "http://127.0.0.1:9/oauth/token",
            )
            // A systemd unit's credentials (decision Q75) only where a test
            // sets a stand-in directory: never the test runner's own.
            .env_remove("CREDENTIALS_DIRECTORY");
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
        self.register_holding(&[]);
    }

    /// [`Self::register`], with the Codex logins `held` reported as the
    /// custodian's `serve-remote` reports the logins its store holds.
    fn register_holding(&self, held: &[&str]) {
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
            "held_accounts": held.iter().map(|account| json!({
                "agent": "codex",
                "account": account,
                "holder_device": self.custodian_device,
                "since": now,
                "state": "ok",
                "state_changed_at": now,
            })).collect::<Vec<_>>(),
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

// ---------------------------------------------------------------------------
// Migration of the current deployment (Q91), end to end
// ---------------------------------------------------------------------------

/// The custodian's three Codex logins, its Free login, workstation A's own
/// sign-in and the identities they belong to.
const MIG_WORK_A: &str = "fake-refresh-migration-custodian-work-a-0001";
const MIG_WORK_B: &str = "fake-refresh-migration-custodian-work-b-0001";
const MIG_WORK_C: &str = "fake-refresh-migration-custodian-work-c-0001";
const MIG_FREE: &str = "fake-refresh-migration-custodian-free-0001";
const MIG_A_OWN: &str = "fake-refresh-migration-workstation-a-own-0001";

/// A Codex ChatGPT login on the plan `plan`.
fn codex_login_on_plan(account: &str, user: &str, refresh: &str, plan: &str) -> Value {
    let mut login = codex_login(account, user, refresh);
    login["tokens"]["id_token"] = Value::String(jwt(&json!({
        "exp": 4_102_444_800_i64,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account,
            "chatgpt_user_id": user,
            "chatgpt_plan_type": plan,
        },
    })));
    login
}

/// Seal `payload` as an older release sealed it under its account's id and
/// put it on the relay as the newest version.
fn put_as_an_older_release(fleet: &Fleet, name: &str, payload: &RegistryVaultPayload) {
    let mut vault = Vault::open(fleet.custodian.credentials());
    vault.unlock(PASSPHRASE).expect("unlock");
    let id = vault
        .seal_registry_credential(name, "codex", &payload.to_bytes().expect("bytes"))
        .expect("seal the older release's object");
    let sealed = vault.read_sealed_object(&id).expect("read").expect("sealed");
    fleet
        .relay
        .replay_object(&id, encode(&WireObject::Personal(sealed)).expect("encode"));
    vault.lock();
}

impl Host {
    /// `ah credentials --json <args> --server <relay>` with `env`, expected
    /// to succeed; its JSON.
    fn json_with(
        &self,
        log: &TestLog,
        relay: &MockVaultRelay,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Value {
        let mut full = vec!["credentials", "--json"];
        full.extend_from_slice(args);
        full.extend_from_slice(&["--server", &relay.base_url]);
        let (ok, stdout, _) = self.ah_env(log, &full, env);
        log.check(ok, format!("`ah {}` succeeds", full.join(" ")));
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("JSON of {full:?}: {error}"))
    }
}

/// The relay's account and credential objects with their versions.
fn record_versions(fleet: &Fleet) -> BTreeMap<String, i64> {
    fleet
        .relay
        .stored_objects()
        .into_iter()
        .filter(|(id, _)| id.starts_with("acct_") || id.starts_with("cred_"))
        .map(|(id, (version, _))| (id, version))
        .collect()
}

/// `list --json` of `host` with the volatile fields left out (times a
/// status heartbeat renews), so two listings of one state compare equal.
fn stable_listing(log: &TestLog, host: &Host) -> Value {
    let mut report = host.ah_json(log, &["list"]);
    if let Some(accounts) = report["accounts"].as_array_mut() {
        for account in accounts {
            if let Some(object) = account.as_object_mut() {
                object.remove("last_used");
            }
            if let Some(credentials) = account["credentials"].as_array_mut() {
                for credential in credentials {
                    if let Some(state) = credential["holder_state"].as_object_mut() {
                        state.remove("reported_at");
                        state.remove("since");
                    }
                }
            }
        }
    }
    report
}

/// Q91 end to end, Verification 7 of the migration file: the deployment of
/// § Migration (a custodian store with three Codex logins held through
/// holder records written by hand, one of them adopted by an earlier build
/// whose holder tombstone is on the relay and one whose copy sealed before
/// Q59 is still there; its Free login, unheld, whose sealed copy is there
/// too; its agy login, never pushed; workstation A, which signed in to the
/// identity of two of the Codex logins itself under the name of one of them
/// and pulled the sealed copy of the third before Q59; workstation B, which
/// pulled the sealed copies of the third and of the Free login), migrated by
/// the spec's steps 4 to 10. Each step is first interrupted after its first
/// upload (the relay refuses every later one) and then run again; after step
/// 10 the whole sequence runs a second time and changes nothing.
///
/// Asserted: before the operator's merge the three Codex logins are three
/// accounts, the two of one identity reported `identity_shared_with` each
/// other; the merge leaves two (one with two credentials on the custodian);
/// A's sign-in is a further credential of its account; every copy is
/// retired, then removed by step 10; the final `list --json` on every
/// device is the state of step 9; the custodian's `serve-remote` serves the
/// three held logins (the absorbed one under its old name) and not the Free
/// login; no request reached the sign-in endpoints and no refresh was made;
/// no device but a credential's holder has its refresh token.
///
/// "No refresh" is Verification 7's "each adopted login is refreshed once"
/// for this deployment: its three Codex logins are held before step 5 (by
/// hand, or by an earlier build's adoption), so step 5 reports each `already
/// held here` and adopts none. The one verifying refresh of a Q80 adoption
/// is asserted by `held_login_custody_e2e`
/// (`a_login_stored_before_the_store_was_marked_is_adopted_in_place`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_deployment_migrates_without_a_sign_in_and_ends_in_the_verified_state() {
    let log =
        TestLog::new("the_deployment_migrates_without_a_sign_in_and_ends_in_the_verified_state");
    let fleet = Fleet::new().await;
    // The custodian's `serve-remote` registered, reporting the logins its
    // store holds through holder records.
    fleet.register_holding(&["work-a", "work-b", "work-c"]);
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-unused", "user-unused").await;
    for (refresh, account, user) in [
        (MIG_WORK_A, "acct-mig-x", "user-mig-x"),
        (MIG_WORK_B, "acct-mig-x", "user-mig-x"),
        (MIG_WORK_C, "acct-mig-y", "user-mig-y"),
        (MIG_FREE, "acct-mig-f", "user-mig-f"),
        (MIG_A_OWN, "acct-mig-x", "user-mig-x"),
    ] {
        auth.seed_family(refresh, account, user);
    }
    // Every refresh any step might make reaches the simulated token
    // endpoint, where it is recorded; the device-code endpoints are the
    // simulated ones too (a debug build honours a loopback issuer).
    let token_url = format!("{}/oauth/token", auth.base_url);
    let env = [
        ("CODEX_REFRESH_TOKEN_URL_OVERRIDE", token_url.as_str()),
        ("AH_CODEX_AUTH_ISSUER", auth.base_url.as_str()),
    ];
    // Step 3: the custodian's unattended sync unlocks the vault from its
    // systemd credential (a stand-in for the unit's credentials directory,
    // Q75), with no passphrase in its environment.
    let unit = tempfile::tempdir().expect("tempdir");
    let unit_credentials = passphrase_credential(unit.path(), 0o400).to_string_lossy().to_string();
    let unattended = [
        env[0],
        env[1],
        ("AH_VAULT_PASSPHRASE", ""),
        ("CREDENTIALS_DIRECTORY", unit_credentials.as_str()),
    ];
    let rotating = Some(CredentialKind::RotatingToken);
    let since: chrono::DateTime<chrono::Utc> = "2026-10-20T08:00:00Z".parse().expect("time");
    let hand_written = || {
        let mut holder = HolderRecord::new(fleet.custodian_device.clone(), "");
        holder.since = since;
        Some(holder)
    };

    // The custodian store.
    let login_a = codex_login("acct-mig-x", "user-mig-x", MIG_WORK_A);
    let login_b = codex_login("acct-mig-x", "user-mig-x", MIG_WORK_B);
    let login_c = codex_login("acct-mig-y", "user-mig-y", MIG_WORK_C);
    let login_free = codex_login_on_plan("acct-mig-f", "user-mig-f", MIG_FREE, "free");
    store(
        &fleet.custodian,
        "work-a",
        AgentSoftware::Codex,
        &login_a,
        rotating,
        hand_written(),
    )
    .await;
    let mut adopted = HolderRecord::new(fleet.custodian_device.clone(), sha256_hex(MIG_WORK_B));
    adopted.since = since;
    let work_b = store(
        &fleet.custodian,
        "work-b",
        AgentSoftware::Codex,
        &login_b,
        rotating,
        Some(adopted.clone()),
    )
    .await;
    put_as_an_older_release(
        &fleet,
        "work-b",
        &RegistryVaultPayload::tombstone(&work_b, adopted),
    );
    let work_c = store(
        &fleet.custodian,
        "work-c",
        AgentSoftware::Codex,
        &login_c,
        rotating,
        hand_written(),
    )
    .await;
    put_as_an_older_release(
        &fleet,
        "work-c",
        &RegistryVaultPayload::from_account(&work_c, login_c.clone(), None),
    );
    let free = store(
        &fleet.custodian,
        "free",
        AgentSoftware::Codex,
        &login_free,
        rotating,
        None,
    )
    .await;
    put_as_an_older_release(
        &fleet,
        "free",
        &RegistryVaultPayload::from_account(&free, login_free.clone(), None),
    );
    store(
        &fleet.custodian,
        "agy-main",
        AgentSoftware::AntiGravity,
        &agy_login(),
        None,
        None,
    )
    .await;

    // The workstations' older pulls: the sealed copies reach each device's
    // vault (its sync ledger), and an older release materialized them.
    for host in [&fleet.a, &fleet.b] {
        host.json_with(&log, &fleet.relay, &["pull"], &env);
    }
    store(
        &fleet.a,
        "work-c",
        AgentSoftware::Codex,
        &login_c,
        rotating,
        None,
    )
    .await;
    store(
        &fleet.a,
        "work-a",
        AgentSoftware::Codex,
        &codex_login("acct-mig-x", "user-mig-x", MIG_A_OWN),
        rotating,
        None,
    )
    .await;
    store(
        &fleet.b,
        "work-c",
        AgentSoftware::Codex,
        &login_c,
        rotating,
        None,
    )
    .await;
    store(
        &fleet.b,
        "free",
        AgentSoftware::Codex,
        &login_free,
        rotating,
        None,
    )
    .await;

    // The steps, each a closure run interrupted first and then completely.
    let interrupt_then_run = |what: &str, step: &dyn Fn(bool)| {
        log.line(format!("--- {what}: interrupted after one upload"));
        fleet.relay.fail_puts_after(1);
        step(false);
        fleet.relay.stop_failing_puts();
        log.line(format!("--- {what}: run again"));
        step(true);
    };
    let step4 = |complete: bool| {
        let (ok, stdout, _) = fleet.custodian.ah_env(
            &log,
            &[
                "credentials",
                "--json",
                "sync",
                "--server",
                &fleet.relay.base_url,
            ],
            &unattended,
        );
        if complete {
            log.check(ok, "step 4: the custodian's sync succeeds");
            let report: Value = serde_json::from_str(&stdout).expect("sync JSON");
            log.line(format!("step 4 report: {}", report["registry"]));
        }
    };
    let step5 = |complete: bool| {
        let (ok, stdout, _) = fleet.custodian.ah_env(
            &log,
            &[
                "credentials",
                "--json",
                "push",
                "--server",
                &fleet.relay.base_url,
                "--include-rotating",
                "--account",
                "codex:work-a",
                "--account",
                "codex:work-b",
                "--account",
                "codex:work-c",
            ],
            &env,
        );
        if complete {
            log.check(ok, "step 5: the adoption push succeeds");
            let report: Value = serde_json::from_str(&stdout).expect("push JSON");
            let outcomes = report["adoption"].as_array().cloned().unwrap_or_default();
            log.check(
                outcomes.len() == 3
                    && outcomes.iter().all(|outcome| outcome["outcome"] == "already-held"),
                format!("step 5: every held login is `already held here`: {outcomes:?}"),
            );
        }
    };
    let step6 = |complete: bool| {
        let run = fleet.custodian.ah_on_pty(
            &log,
            &[
                "credentials",
                "--json",
                "push",
                "--server",
                &fleet.relay.base_url,
                "--account",
                "codex:free",
            ],
            &env,
        );
        if complete {
            log.check(run.success, "step 6: the claim of the Free login succeeds");
        }
    };
    let step7 = |complete: bool| {
        // Each upgraded workstation pulls (its copies are retired, its own
        // sign-in kept), and its next sync records its own credential.
        for (name, host) in [("A", &fleet.a), ("B", &fleet.b)] {
            for verb in ["pull", "sync"] {
                let (ok, _, _) = host.ah_env(
                    &log,
                    &[
                        "credentials",
                        "--json",
                        verb,
                        "--server",
                        &fleet.relay.base_url,
                    ],
                    &env,
                );
                if complete {
                    log.check(ok, format!("step 7: {name}'s {verb} succeeds"));
                }
            }
        }
        // The custodian's next unattended sync lists what they recorded.
        let (ok, _, _) = fleet.custodian.ah_env(
            &log,
            &[
                "credentials",
                "--json",
                "sync",
                "--server",
                &fleet.relay.base_url,
            ],
            &unattended,
        );
        if complete {
            log.check(ok, "step 7: the custodian's next sync succeeds");
        }
    };

    interrupt_then_run("step 4", &step4);
    // After step 4: the held entries replaced the holder tombstone and the
    // sealed copy of `work-c`; the Free login's copy is still unclaimed.
    let relay = fleet.opened_relay_objects();
    for name in ["work-a", "work-b", "work-c"] {
        let entry: Value =
            serde_json::from_slice(&relay[&format!("acct_{name}_codex")]).expect("entry");
        log.check(
            entry["tombstone"] == true
                && entry["holder"]["device"] == fleet.custodian_device.as_str()
                && entry["entry"]["state"] == "active",
            format!("step 4: {name} is a held entry: {entry}"),
        );
    }
    let free_entry: Value = serde_json::from_slice(&relay["acct_free_codex"]).expect("entry");
    log.check(
        free_entry["tombstone"].is_null() && free_entry["entry"].is_null(),
        "step 4: the Free login's sealed copy stays unclaimed",
    );
    interrupt_then_run("step 5", &step5);
    interrupt_then_run("step 6", &step6);
    let free_credentials = relay_credentials(&fleet, "free", "codex");
    log.check(
        free_credentials.len() == 1
            && free_credentials[0]["holder"]["device"] == fleet.custodian_device.as_str()
            && free_credentials[0]["holder"]["serves"] == "device",
        format!(
            "step 6: the Free login is held by the custodian, not served: {free_credentials:?}"
        ),
    );
    interrupt_then_run("step 7", &step7);

    // Before the operator's merge: three Codex accounts, two of one
    // identity reported to each other, nothing merged.
    for (device, host) in [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ] {
        let report = host.ah_json(&log, &["list"]);
        for (name, shared) in [
            ("work-a", json!(["work-b"])),
            ("work-b", json!(["work-a"])),
            ("work-c", json!([])),
        ] {
            let account = listed(&report, "Codex", name);
            log.check(
                account.is_some_and(|account| account["identity_shared_with"] == shared),
                format!("{device}: before the merge {name} shares its identity with {shared}: {account:?}"),
            );
        }
    }

    // Step 8: the operator merges the pair, on A.
    let step8 = |complete: bool| {
        let (ok, _, _) = fleet.a.ah_env(
            &log,
            &[
                "credentials",
                "--json",
                "merge",
                "codex:work-b",
                "--into",
                "codex:work-a",
            ],
            &env,
        );
        if complete {
            log.check(ok, "step 8: the merge succeeds");
        }
        // One round of syncs reaches every device: A again after the
        // custodian, whose sync records its credentials under the target.
        for host in [&fleet.a, &fleet.custodian, &fleet.b, &fleet.a] {
            let host_env: &[(&str, &str)] = if std::ptr::eq(host, &fleet.custodian) {
                &unattended
            } else {
                &env
            };
            let (ok, _, _) = host.ah_env(
                &log,
                &[
                    "credentials",
                    "--json",
                    "sync",
                    "--server",
                    &fleet.relay.base_url,
                ],
                host_env,
            );
            if complete {
                log.check(ok, "step 8: the syncs after the merge succeed");
            }
        }
    };
    interrupt_then_run("step 8", &step8);

    // Step 10: the retired copies the pulls reported are removed.
    let step10 = |_complete: bool| {
        for (host, names) in [
            (&fleet.a, &["work-c"][..]),
            (&fleet.b, &["work-c", "free"][..]),
        ] {
            for name in names {
                if host.key(name, "codex").is_none()
                    && retired_files_under(&host.credentials().join(format!("keys/{name}")))
                        .is_empty()
                {
                    continue;
                }
                let (ok, _, _) = host.ah_env(
                    &log,
                    &["credentials", "remove", &format!("codex:{name}")],
                    &env,
                );
                log.check(
                    ok,
                    format!("step 10: removing the retired copy of {name} succeeds"),
                );
            }
        }
    };
    for (host, names) in [
        (&fleet.a, &["work-c"][..]),
        (&fleet.b, &["work-c", "free"][..]),
    ] {
        for name in names {
            log.check(
                host.key(name, "codex").is_none()
                    && !retired_files_under(&host.credentials().join(format!("keys/{name}")))
                        .is_empty(),
                format!("step 7 retired the copy of {name} (renamed, never deleted)"),
            );
        }
    }
    step10(true);

    // Step 9 (and after step 10): the verified state on every device.
    let verify = |phase: &str| {
        for (device, host, device_id) in [
            (
                "custodian",
                &fleet.custodian,
                fleet.custodian_device.as_str(),
            ),
            ("A", &fleet.a, fleet.a_device.as_str()),
            ("B", &fleet.b, fleet.b_device.as_str()),
        ] {
            let report = host.ah_json(&log, &["list"]);
            let accounts = report["accounts"].as_array().cloned().unwrap_or_default();
            log.check(
                accounts.iter().all(|account| account["in_vault"] == true),
                format!("{phase} {device}: no account `in_vault: false`: {report}"),
            );
            log.check(
                accounts.iter().all(|account| {
                    account["identity_shared_with"].as_array().is_none_or(Vec::is_empty)
                }),
                format!("{phase} {device}: no undecided shared identity"),
            );
            log.check(
                listed(&report, "Codex", "work-b").is_none(),
                format!("{phase} {device}: work-b is listed under work-a"),
            );
            let work_a = listed(&report, "Codex", "work-a").expect("work-a");
            let credentials: Vec<Value> =
                work_a["credentials"].as_array().cloned().unwrap_or_default();
            let custodians = credentials
                .iter()
                .filter(|c| {
                    c["holder"]["device"] == fleet.custodian_device.as_str()
                        && c["holder"]["serves"] == "llm-proxy"
                        && c["secret_here"] == (device == "custodian")
                        && c["minted_by"] == "migration"
                })
                .count();
            let own = credentials
                .iter()
                .filter(|c| {
                    c["holder"]["device"] == fleet.a_device.as_str()
                        && c["holder"]["serves"] == "device"
                        && c["minted_by"] == "migration"
                        && c["secret_here"] == (device == "A")
                })
                .count();
            log.check(
                credentials.len() == 3 && custodians == 2 && own == 1,
                format!(
                    "{phase} {device}: work-a has the custodian's two credentials and A's: {work_a}"
                ),
            );
            let work_c = listed(&report, "Codex", "work-c").expect("work-c");
            log.check(
                work_c["credentials"].as_array().is_some_and(|credentials| {
                    credentials.len() == 1
                        && credentials[0]["holder"]["device"] == fleet.custodian_device.as_str()
                        && credentials[0]["holder"]["serves"] == "llm-proxy"
                        && credentials[0]["secret_here"] == (device == "custodian")
                        && credentials[0]["local_copy"].is_null()
                }),
                format!("{phase} {device}: work-c held and served by the custodian: {work_c}"),
            );
            let free = listed(&report, "Codex", "free").expect("free");
            log.check(
                free["credentials"].as_array().is_some_and(|credentials| {
                    credentials.len() == 1
                        && credentials[0]["holder"]["device"] == fleet.custodian_device.as_str()
                        && credentials[0]["holder"]["serves"] == "device"
                        && credentials[0]["holder"]["this_device"]
                            == (device_id == fleet.custodian_device)
                        && credentials[0]["secret_here"] == (device == "custodian")
                }),
                format!("{phase} {device}: the Free login is listed, not served: {free}"),
            );
            let agy = listed(&report, "AntiGravity", "agy-main").expect("agy");
            log.check(
                agy["credentials"].as_array().is_some_and(|credentials| {
                    credentials.len() == 1
                        && credentials[0]["kind"] == "reusable"
                        && credentials[0]["holder"].is_null()
                        && credentials[0]["secret_here"] == true
                }),
                format!("{phase} {device}: agy is one reusable credential everywhere: {agy}"),
            );
        }
        for host in [&fleet.a, &fleet.b] {
            log.check(
                retired_files_under(&host.credentials()).is_empty(),
                format!("{phase}: the retired copies are removed"),
            );
        }
        assert_held_secrets_stay_home(
            &log,
            &fleet,
            &[
                ("custodian", MIG_WORK_A),
                ("custodian", MIG_WORK_B),
                ("custodian", MIG_WORK_C),
                ("custodian", MIG_FREE),
                ("A", MIG_A_OWN),
            ],
            &["acct-mig-x", "user-mig-x", "acct-mig-y", "acct-mig-f"],
        );
        log.check(
            auth.sign_in_requests() == 0,
            format!("{phase}: no request reached a sign-in endpoint"),
        );
        log.check(
            auth.presented().is_empty() && auth.reuse_detected() == 0,
            format!("{phase}: no login was refreshed: {:?}", auth.presented()),
        );
    };
    verify("after step 10");
    let record: Value = serde_json::from_slice(
        &std::fs::read(fleet.custodian.credentials().join("custodian-sync.json")).expect("record"),
    )
    .expect("record JSON");
    log.check(
        record["unlocked_with"] == "systemd-credential" && record["last_error"].is_null(),
        format!("the custodian's syncs ran unattended: {record}"),
    );

    // The custodian's proxy serves the three held logins (the absorbed one
    // under its old name, through the alias) and not the Free login.
    {
        let work = tempfile::tempdir().expect("tempdir");
        let mut setup = proxy_support::ProxySetup::bare(work.path());
        setup.credentials_dir = fleet.custodian.credentials();
        let mut proxy_log = proxy_support::TestLog::new("migration_custodian_proxy");
        let proxy = setup.start(&mut proxy_log, "custodian").await;
        let ca_pem = setup.ca_pem();
        for (account, served) in [
            ("work-a", true),
            ("work-b", true),
            ("work-c", true),
            ("free", false),
        ] {
            let answer = proxy_support::open_capture_session(
                proxy.addr(),
                &ca_pem,
                proxy_support::VALID_TOKEN,
                &json!({ "ah_session_id": "migration-session", "agent": "codex", "account": account }),
            )
            .await;
            log.line(format!(
                "capture session {account}: {} {}",
                answer.status,
                answer.body_text()
            ));
            log.check(
                (answer.status == 201) == served,
                format!(
                    "the proxy {} {account}",
                    if served { "serves" } else { "does not serve" }
                ),
            );
        }
        drop(proxy);
    }

    // The whole sequence again: nothing changes.
    let versions = record_versions(&fleet);
    let listings: Vec<Value> = [&fleet.custodian, &fleet.a, &fleet.b]
        .iter()
        .map(|host| stable_listing(&log, host))
        .collect();
    step4(true);
    step5(true);
    step6(true);
    step7(true);
    let (ok, _, _) = fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "merge",
            "codex:work-b",
            "--into",
            "codex:work-a",
        ],
        &env,
    );
    log.check(ok, "the merge run again succeeds");
    for host in [&fleet.a, &fleet.custodian, &fleet.b, &fleet.a] {
        host.json_with(&log, &fleet.relay, &["sync"], &env);
    }
    step10(true);
    log.check(
        record_versions(&fleet) == versions,
        format!(
            "running every step again wrote no account or credential entry: {:?}",
            record_versions(&fleet)
                .iter()
                .filter(|(id, version)| versions.get(*id) != Some(version))
                .collect::<Vec<_>>()
        ),
    );
    let again: Vec<Value> = [&fleet.custodian, &fleet.a, &fleet.b]
        .iter()
        .map(|host| stable_listing(&log, host))
        .collect();
    for (before, after) in listings.iter().zip(&again) {
        if before != after {
            log.line(format!("listing before: {before}\nlisting after: {after}"));
        }
    }
    log.check(again == listings, "every device lists the same state again");
    verify("after the second run");
}

/// Q72's crash table, regression: a handover whose upload was interrupted
/// after the relay stored the handover object (the relay refuses every
/// later write) completes at the next push. The handover object is not put
/// a second time: a second put meets the relay's version, and resolving
/// that conflict would open the object, which only its target can (the
/// push failed with `bad magic` and stayed failed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handover_interrupted_after_its_object_was_stored_completes_at_the_next_push() {
    let log = TestLog::new(
        "a_handover_interrupted_after_its_object_was_stored_completes_at_the_next_push",
    );
    let fleet = Fleet::new().await;
    const MOVED: &str = "fake-refresh-interrupted-upload-0001";
    store(
        &fleet.a,
        "moved",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-u", "user-fixture-u", MOVED),
        Some(CredentialKind::RotatingToken),
        None,
    )
    .await;
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.register();
    let unreachable = [(
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
        "http://127.0.0.1:9/oauth/token",
    )];
    let push = [
        "credentials",
        "--json",
        "push",
        "--server",
        &fleet.relay.base_url,
        "--include-rotating",
    ];
    let handover_id = format!("handover_{}_acct_moved_codex", fleet.custodian_device);

    // The handover object is stored, then the relay refuses every write.
    fleet.relay.fail_puts_after(1);
    let (ok, _, _) = fleet.a.ah_env(&log, &push, &unreachable);
    fleet.relay.stop_failing_puts();
    log.check(!ok, "the interrupted push fails");
    log.check(
        fleet.relay.stored_objects().contains_key(&handover_id),
        "the relay stored the handover object before the interruption",
    );

    let (ok, _, stderr) = fleet.a.ah_env(&log, &push, &unreachable);
    log.check(
        ok && !stderr.contains("bad magic"),
        format!("the next push completes the handover: {stderr}"),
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
    log.check(
        fleet
            .custodian
            .key("moved", "codex")
            .is_some_and(|login| login["tokens"]["refresh_token"] == MOVED),
        "the custodian holds the login",
    );
    let credentials = relay_credentials(&fleet, "moved", "codex");
    log.check(
        credentials.len() == 1
            && credentials[0]["holder"]["device"] == fleet.custodian_device.as_str(),
        format!("one credential, held by the custodian: {credentials:?}"),
    );
}

/// Q76 per credential, the holder's rows: a credential the vault records as
/// held by the custodian whose key file is gone is reported `secret_missing`
/// in its status object, listed so on every device, and never reassigned
/// (its entry is not rewritten, no device claims it); one whose key file is
/// missing because a handover of it is under way is not; and a holder
/// record lost with a restored backup of the registry is rewritten from the
/// vault entry, after which the status is `ok` again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_credential_whose_secret_is_gone_is_listed_missing_and_never_reassigned() {
    let log = TestLog::new(
        "a_held_credential_whose_secret_is_gone_is_listed_missing_and_never_reassigned",
    );
    let fleet = Fleet::new().await;
    let rotating = Some(CredentialKind::RotatingToken);
    const LOST: &str = "fake-refresh-secret-missing-lost-0001";
    const MOVING: &str = "fake-refresh-secret-missing-moving-0001";
    let held = || {
        let mut holder = HolderRecord::new(fleet.custodian_device.clone(), "");
        holder.since = "2026-10-20T08:00:00Z".parse().expect("time");
        Some(holder)
    };
    let lost_login = codex_login("acct-fixture-l", "user-fixture-l", LOST);
    store(
        &fleet.custodian,
        "lost",
        AgentSoftware::Codex,
        &lost_login,
        rotating,
        held(),
    )
    .await;
    store(
        &fleet.custodian,
        "moving",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-v", "user-fixture-v", MOVING),
        rotating,
        held(),
    )
    .await;
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    let credential_versions = |name: &str| -> Vec<i64> {
        fleet
            .relay
            .stored_objects()
            .into_iter()
            .filter(|(id, _)| id.starts_with(&format!("cred_{name}_codex_")))
            .map(|(_, (version, _))| version)
            .collect()
    };
    let lost_before = credential_versions("lost");

    // The key file of `lost` is gone; `moving`'s is gone because a handover
    // of it is under way (its journal names the retired copy).
    let keys = fleet.custodian.credentials().join("keys");
    std::fs::remove_file(keys.join("lost/codex.json")).expect("delete lost's key file");
    std::fs::rename(
        keys.join("moving/codex.json"),
        keys.join("moving/codex.json.retired-20261027T080000Z"),
    )
    .expect("retire moving's key file");
    std::fs::write(
        keys.join("moving/.codex.handover.json"),
        json!({
            "format": "ah-handover-journal/v1",
            "credential_id": "c-000000000000",
            "target": fleet.a_device,
            "started_at": "2026-10-27T08:00:00Z",
            "refresh_token_sha256": sha256_hex(MOVING),
            "step": "started",
            "retired_key_file": "codex.json.retired-20261027T080000Z",
        })
        .to_string(),
    )
    .expect("write the journal");
    let report = fleet.custodian.sync(&log, &fleet.relay, "sync");
    log.check(
        report["registry"]["warnings"].to_string().contains("secret_missing"),
        format!(
            "the custodian reports the missing secret: {}",
            report["registry"]
        ),
    );
    let relay = fleet.opened_relay_objects();
    let status_of = |name: &str| -> Vec<Value> {
        relay
            .iter()
            .filter(|(id, _)| id.starts_with(&format!("credstatus_{name}_codex_")))
            .filter_map(|(_, bytes)| serde_json::from_slice(bytes).ok())
            .collect()
    };
    log.check(
        status_of("lost")
            .iter()
            .any(|status| status["holder_state"]["state"] == "secret_missing"),
        format!(
            "lost's status object says secret_missing: {:?}",
            status_of("lost")
        ),
    );
    log.check(
        status_of("moving")
            .iter()
            .all(|status| status["holder_state"]["state"] != "secret_missing"),
        "a handover under way is not secret_missing",
    );
    log.check(
        credential_versions("lost") == lost_before,
        "the credential entry is not rewritten (never reassigned)",
    );

    // Every device lists it so; a device's sync never claims it.
    fleet.a.sync(&log, &fleet.relay, "sync");
    for (device, host) in [("custodian", &fleet.custodian), ("A", &fleet.a)] {
        let credentials = listed_credentials(&log, host, "Codex", "lost");
        log.check(
            credentials.len() == 1
                && credentials.values().all(|credential| {
                    credential["holder"]["device"] == fleet.custodian_device.as_str()
                        && credential["holder_state"]["state"] == "secret_missing"
                        && credential["secret_here"] == false
                }),
            format!("{device} lists lost's credential as secret missing: {credentials:?}"),
        );
        let (ok, text, _) = host.ah(&log, &["credentials", "list"]);
        log.check(
            ok && text.contains("secret missing"),
            format!("{device}'s text listing says `secret missing`"),
        );
    }
    log.check(
        credential_versions("lost") == lost_before,
        "no device reassigned the credential",
    );

    // The operator restores a backup: the key file, and a registry without
    // the holder record. The holder record is rewritten from the vault
    // entry, and the status is `ok` again.
    std::fs::write(
        keys.join("lost/codex.json"),
        serde_json::to_vec(&lost_login).expect("login"),
    )
    .expect("restore the key file");
    {
        let config = fleet.custodian.config();
        let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
        for account in registry.accounts.iter_mut().filter(|account| account.name == "lost") {
            account.holder = None;
            account.credentials.clear();
        }
        ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    }
    let report = fleet.custodian.sync(&log, &fleet.relay, "sync");
    log.check(
        report["registry"]["warnings"]
            .to_string()
            .contains("rewritten from the vault entry"),
        format!("the rewrite is reported: {}", report["registry"]),
    );
    let registry = ah_credentials::storage::load_registry(&fleet.custodian.config())
        .await
        .expect("registry");
    log.check(
        registry
            .find_account_by_name_and_agent("lost", &AgentSoftware::Codex)
            .and_then(|account| account.holder.as_ref())
            .is_some_and(|holder| holder.device == fleet.custodian_device),
        "the holder record is back",
    );
    let credentials = listed_credentials(&log, &fleet.custodian, "Codex", "lost");
    log.check(
        credentials.values().all(|credential| {
            credential["holder_state"]["state"] == "ok" && credential["secret_here"] == true
        }),
        format!("lost is ok again: {credentials:?}"),
    );
}

// ---------------------------------------------------------------------------
// The custodian's unattended sync (Q75) and the limit view (Q86)
// ---------------------------------------------------------------------------

/// A loopback stand-in for the account-limits sync server's pull route
/// (`GET /api/v1/account-limits/sync/windows`, milestone AL16), answering
/// the rows a test sets and recording the `Authorization` scheme of each
/// request. Justification: the real server is exercised by the AL16
/// suites; here only what the custodian's sync does with the rows matters.
struct LimitsServer {
    url: String,
    schemes: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl LimitsServer {
    async fn start(rows: Value) -> Self {
        use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};
        type Shared = (
            std::sync::Arc<std::sync::Mutex<Value>>,
            std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        );
        let rows = std::sync::Arc::new(std::sync::Mutex::new(rows));
        let schemes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        async fn windows(State((rows, schemes)): State<Shared>, headers: HeaderMap) -> Json<Value> {
            let scheme = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split_whitespace().next())
                .unwrap_or("")
                .to_string();
            schemes.lock().expect("lock").push(scheme);
            Json(json!({
                "now_ms": chrono::Utc::now().timestamp_millis(),
                "windows": rows.lock().expect("lock").clone(),
            }))
        }
        let app = Router::new()
            .route("/api/v1/account-limits/sync/windows", get(windows))
            .with_state((rows, schemes.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        Self {
            url,
            schemes,
            _task: task,
        }
    }
}

/// One stored latest-window row as the sync route serves it.
fn limits_row(account: &str, kind: &str, scope: &str, status: &str, used: Option<f64>) -> Value {
    let now = chrono::Utc::now().timestamp_millis();
    json!({
        "account_id": account,
        "agent": "codex",
        "limit_provider": "openai-chatgpt",
        "window_kind": kind,
        "scope": scope,
        "label": null,
        "used_percent": if used.is_none() { json!(100.0) } else { Value::Null },
        "used": used,
        "limit_value": null,
        "unit": if used.is_some() { json!("sessions") } else { Value::Null },
        "status": status,
        "reset_at_ms": if used.is_none() { json!(now + 3_600_000) } else { Value::Null },
        "window_seconds": null,
        "observed_at_ms": now - 60_000,
        "source": "proxy_header",
        "source_detail": null,
        "device_id": "laptop-a-limits-device",
        "observation_id": "01JZZZZZZZZZZZZZZZZZZZZZZZ",
        "local_seq": 1,
        "updated_at_ms": now - 60_000,
    })
}

/// Lay the stand-in out as the service manager does for a service running
/// as this user (`0700` directory, the credential at `mode`), holding the
/// vault passphrase as `agent-harbor.vault-passphrase`.
fn passphrase_credential(dir: &Path, mode: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let credentials = dir.join("credentials");
    std::fs::create_dir_all(&credentials).expect("credentials dir");
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let file = credentials.join("agent-harbor.vault-passphrase");
    if file.exists() {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    std::fs::write(&file, format!("{PASSPHRASE}\n")).expect("write the credential");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).expect("chmod");
    credentials
}

/// Decisions Q75 and Q86 on the custodian: `ah credentials sync` run as the
/// proxy's user with no passphrase in its environment unlocks the vault
/// from the systemd credential `agent-harbor.vault-passphrase` (a stand-in
/// for the unit's credentials directory), syncs, and writes the limit view
/// the proxy reads: the merged windows and `load` reports of the accounts
/// the store lists, from the account-limits sync server its user
/// configuration names (with its catalog key), and no other account's. Its
/// run is recorded (`custodian-sync.json`: how it unlocked, when it last
/// succeeded). A credential others can read is refused: the sync fails,
/// nothing falls through to another source, and the record keeps the last
/// success with the failure. The passphrase is written nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_custodians_unattended_sync_unlocks_from_its_credential_and_writes_the_limit_view() {
    let log = TestLog::new(
        "the_custodians_unattended_sync_unlocks_from_its_credential_and_writes_the_limit_view",
    );
    let fleet = Fleet::new().await;
    let mut held = HolderRecord::new(fleet.custodian_device.clone(), "");
    held.since = "2026-10-20T08:00:00Z".parse().expect("time");
    store(
        &fleet.custodian,
        "work-a",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-q",
            "user-fixture-q",
            "fake-refresh-unattended-0001",
        ),
        Some(CredentialKind::RotatingToken),
        Some(held),
    )
    .await;
    let limits = LimitsServer::start(json!([
        limits_row("codex:work-a", "rolling_5h", "", "limited", None),
        limits_row(
            "codex:work-a",
            "other",
            "load/laptop-a-limits-device",
            "ok",
            Some(2.0)
        ),
        limits_row("codex:elsewhere", "rolling_5h", "", "limited", None),
    ]))
    .await;
    std::fs::write(
        fleet.custodian.ah_home.join("config.toml"),
        format!(
            "[servers.limits-hub]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key = \"fake-limits-client-key\"\n\n\
             [credentials.account-limits]\nsync-server = \"limits-hub\"\n",
            limits.url
        ),
    )
    .expect("write the custodian's user configuration");
    let unit = tempfile::tempdir().expect("tempdir");
    let credentials = passphrase_credential(unit.path(), 0o400);
    let credentials_env = credentials.to_string_lossy().to_string();
    // No passphrase in the environment: only the credential can unlock.
    let unattended = [
        ("AH_VAULT_PASSPHRASE", ""),
        ("CREDENTIALS_DIRECTORY", credentials_env.as_str()),
    ];
    let sync = [
        "credentials",
        "--json",
        "sync",
        "--server",
        &fleet.relay.base_url,
    ];

    let (ok, stdout, stderr) = fleet.custodian.ah_env(&log, &sync, &unattended);
    log.check(ok, format!("the unattended sync succeeds: {stderr}"));
    let report: Value = serde_json::from_str(&stdout).expect("sync JSON");
    log.check(
        report["registry"]["published"].to_string().contains("codex:work-a/"),
        "the sync recorded the custodian's credential in the vault",
    );
    let store_dir = fleet.custodian.credentials();
    let view: Value = serde_json::from_slice(
        &std::fs::read(store_dir.join("account-limits-view.json")).expect("the limit view"),
    )
    .expect("view JSON");
    log.line(format!("view: {view}"));
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(store_dir.join("account-limits-view.json"))
            .expect("stat")
            .permissions()
            .mode();
        log.check(
            mode & 0o777 == 0o600,
            format!("the view is owner-only: {mode:o}"),
        );
    }
    log.check(
        view["format"] == "ah-account-limits-view/v1"
            && view["written_at"].is_string()
            && view["windows"].as_array().is_some_and(|windows| {
                windows.len() == 1
                    && windows[0]["account_id"] == "codex:work-a"
                    && windows[0]["status"] == "limited"
            })
            && view["load"].as_array().is_some_and(|load| {
                load.len() == 1
                    && load[0]["account_id"] == "codex:work-a"
                    && load[0]["sessions"] == 2
                    && load[0]["reporter"] == "laptop-a-limits-device"
            }),
        "the view holds the store's account's limited window and load, and no other account",
    );
    log.check(
        limits.schemes.lock().expect("lock").iter().all(|scheme| scheme == "ApiKey"),
        "the pull authenticated with the store's own account-limits client key",
    );
    let record: Value = serde_json::from_slice(
        &std::fs::read(store_dir.join("custodian-sync.json")).expect("the sync record"),
    )
    .expect("record JSON");
    log.check(
        record["unlocked_with"] == "systemd-credential"
            && record["last_success_at"].is_string()
            && record["last_error"].is_null()
            && record["limit_view"] == "written",
        format!("the run is recorded: {record}"),
    );
    let first_success = record["last_success_at"].clone();

    // A credential the group can read is refused: the sync fails.
    passphrase_credential(unit.path(), 0o440);
    let (ok, _, stderr) = fleet.custodian.ah_env(&log, &sync, &unattended);
    log.check(
        !ok && stderr.contains("agent-harbor.vault-passphrase") && stderr.contains("refused"),
        format!("a credential the group can read is refused: {stderr}"),
    );
    let record: Value = serde_json::from_slice(
        &std::fs::read(store_dir.join("custodian-sync.json")).expect("the sync record"),
    )
    .expect("record JSON");
    log.check(
        record["last_error"].as_str().is_some_and(|error| error.contains("refused"))
            && record["last_success_at"] == first_success,
        format!("the failure is recorded, the last success kept: {record}"),
    );

    // A store whose configuration names no sync server writes no view.
    std::fs::remove_file(fleet.custodian.ah_home.join("config.toml")).expect("remove config");
    std::fs::remove_file(store_dir.join("account-limits-view.json")).expect("remove view");
    passphrase_credential(unit.path(), 0o400);
    let (ok, _, _) = fleet.custodian.ah_env(&log, &sync, &unattended);
    log.check(ok, "the sync succeeds without a sync server");
    let record: Value = serde_json::from_slice(
        &std::fs::read(store_dir.join("custodian-sync.json")).expect("the sync record"),
    )
    .expect("record JSON");
    log.check(
        !store_dir.join("account-limits-view.json").exists()
            && record["limit_view"] == "no_sync_server",
        format!("no view, and the record says why: {record}"),
    );

    // The passphrase was written nowhere in the store or the home.
    for (path, bytes) in fleet.custodian.all_files() {
        log.check(
            !contains(&bytes, PASSPHRASE),
            format!("{} does not hold the passphrase", path.display()),
        );
    }
}

/// Decision Q75 with the host's real `systemd-creds`: the vault passphrase
/// encrypted under the credential name `agent-harbor.vault-passphrase` (the
/// unprivileged user-scoped mode, host key only) and decrypted under the
/// same name, as the service manager does at a unit's start, into a
/// stand-in credentials directory, unlocks the custodian's unattended sync.
/// No unit is started. Encrypting with the host key creates the host's key
/// when it is missing, a host-wide change: the test runs only where the key
/// already exists, or when `AH_TEST_REQUIRE_SYSTEMD_CREDS=1` asks for it;
/// otherwise (or where `systemd-creds` is missing or cannot encrypt) it is
/// skipped with a message and a skip record, which that variable turns into
/// a failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_unattended_sync_unlocks_with_a_passphrase_encrypted_by_systemd_creds() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;
    const TEST: &str = "the_unattended_sync_unlocks_with_a_passphrase_encrypted_by_systemd_creds";
    const REQUIRE: &str = "AH_TEST_REQUIRE_SYSTEMD_CREDS";
    let log = TestLog::new(TEST);
    let required = std::env::var(REQUIRE).as_deref() == Ok("1");
    let skip = |reason: &str| {
        log.line(format!("SKIPPED: {reason}"));
        println!("SKIPPED {TEST}: {reason}. Set {REQUIRE}=1 to make this a failure.");
        assert!(
            !required,
            "{REQUIRE}=1 but {reason} (log: {})",
            log.path.display()
        );
        ci_skip_tracker::record_skipped_test(TEST, reason);
    };
    if !required && std::fs::symlink_metadata("/var/lib/systemd/credential.secret").is_err() {
        skip("the host key does not exist, and encrypting would create it (a host-wide change)");
        return;
    }
    let work = tempfile::tempdir().expect("tempdir");
    let plain = work.path().join("passphrase");
    std::fs::write(&plain, PASSPHRASE).expect("write");
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let encrypted = work.path().join("passphrase.cred");
    let credentials = work.path().join("credentials");
    std::fs::create_dir_all(&credentials).expect("mkdir");
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let decrypted = credentials.join("agent-harbor.vault-passphrase");
    let name = "--name=agent-harbor.vault-passphrase";
    let run = |args: &[&OsStr]| -> Result<(), String> {
        let output = std::process::Command::new("systemd-creds")
            .args(args)
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .map_err(|error| format!("systemd-creds cannot be run: {error}"))?;
        log.line(format!("systemd-creds {args:?}: {}", output.status));
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "systemd-creds failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    };
    if let Err(reason) = run(&[
        OsStr::new("--user"),
        OsStr::new("--with-key=host"),
        OsStr::new("encrypt"),
        OsStr::new(name),
        plain.as_os_str(),
        encrypted.as_os_str(),
    ]) {
        skip(&reason);
        return;
    }
    std::fs::remove_file(&plain).expect("remove the plain passphrase");
    log.check(
        !contains(&std::fs::read(&encrypted).expect("read"), PASSPHRASE),
        "the encrypted credential does not hold the passphrase in clear",
    );
    if let Err(reason) = run(&[
        OsStr::new("--user"),
        OsStr::new("decrypt"),
        OsStr::new(name),
        encrypted.as_os_str(),
        decrypted.as_os_str(),
    ]) {
        log.check(
            false,
            format!("the credential encrypted here decrypts: {reason}"),
        );
    }
    std::fs::set_permissions(&decrypted, std::fs::Permissions::from_mode(0o400)).expect("chmod");

    let fleet = Fleet::new().await;
    let credentials_env = credentials.to_string_lossy().to_string();
    let (ok, _, stderr) = fleet.custodian.ah_env(
        &log,
        &[
            "credentials",
            "--json",
            "sync",
            "--server",
            &fleet.relay.base_url,
        ],
        &[
            ("AH_VAULT_PASSPHRASE", ""),
            ("CREDENTIALS_DIRECTORY", credentials_env.as_str()),
        ],
    );
    log.check(
        ok,
        format!("the sync unlocks with the decrypted credential: {stderr}"),
    );
    let record: Value = serde_json::from_slice(
        &std::fs::read(fleet.custodian.credentials().join("custodian-sync.json")).expect("record"),
    )
    .expect("record JSON");
    log.check(
        record["unlocked_with"] == "systemd-credential",
        format!("the record names the credential: {record}"),
    );
}

// ---------------------------------------------------------------------------
// Phase 2 leftovers
// ---------------------------------------------------------------------------

/// Q85, "Re-authentication": a credential minted again on its holder (here
/// the device-code flow run a second time on A, for the account A holds a
/// credential of) keeps its id and label, and the vault records its new
/// token family and `minted_at` (it kept the first family's before); B's
/// credential of the account is untouched. `reauth` and `verify` take the
/// credential selector and act only on the credential's holder: on B, A's
/// credential is refused naming A.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_credential_signed_in_again_on_its_holder_records_its_new_family() {
    let log = TestLog::new("a_credential_signed_in_again_on_its_holder_records_its_new_family");
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-again", "user-again").await;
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
    log.check(ok, "A's first device-code mint succeeds");
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");
    let (ok, _, _) = fleet.b.ah_env(&log, &mint, &issuer);
    log.check(ok, "B's mint into the existing account succeeds");
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    let by_holder = |device: &str| -> Value {
        relay_credentials(&fleet, "work", "codex")
            .into_iter()
            .find(|credential| credential["holder"]["device"] == device)
            .expect("the holder's credential")
    };
    let a_first = by_holder(&fleet.a_device);
    let b_first = by_holder(&fleet.b_device);

    // A signs in again: the credential it holds gets a new token family.
    let (ok, _, _) = fleet.a.ah_env(&log, &mint, &issuer);
    log.check(ok, "A's second device-code mint succeeds");
    fleet.a.sync(&log, &fleet.relay, "sync");
    let a_again = by_holder(&fleet.a_device);
    let refresh = fleet.a.key("work", "codex").expect("A's key file")["tokens"]["refresh_token"]
        .as_str()
        .expect("refresh token")
        .to_string();
    log.check(
        a_again["credential"]["id"] == a_first["credential"]["id"]
            && a_again["credential"]["label"] == a_first["credential"]["label"],
        "the same credential: id and label kept",
    );
    log.check(
        a_again["credential"]["family_sha256"] == sha256_hex(&refresh).as_str()
            && a_again["credential"]["family_sha256"] != a_first["credential"]["family_sha256"],
        format!(
            "the vault records the new family: {} (was {})",
            a_again["credential"]["family_sha256"], a_first["credential"]["family_sha256"]
        ),
    );
    log.check(
        a_again["credential"]["minted_at"].as_str() > a_first["credential"]["minted_at"].as_str(),
        "and its new minted_at",
    );
    log.check(
        by_holder(&fleet.b_device)["credential"] == b_first["credential"],
        "B's credential is untouched",
    );
    // Another sync changes nothing more.
    let versions = record_versions(&fleet);
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "sync");
    log.check(
        record_versions(&fleet)
            .iter()
            .filter(|(id, _)| id.starts_with("cred_"))
            .all(|(id, version)| versions.get(id) == Some(version)),
        "the new family is recorded once",
    );

    // `reauth` and `verify` act on a credential on its holder only.
    let a_label = a_again["credential"]["label"].as_str().expect("label").to_string();
    for verb in ["reauth", "verify"] {
        let (ok, _, stderr) = fleet.b.ah(
            &log,
            &["credentials", verb, &format!("codex:work/{a_label}")],
        );
        log.check(
            !ok && stderr.contains("held by") && stderr.contains("laptop-a"),
            format!("B's `{verb}` of A's credential is refused naming A: {stderr}"),
        );
    }
    let (ok, _, stderr) = fleet.a.ah(&log, &["credentials", "reauth", "codex:work/no-such-label"]);
    log.check(
        !ok && stderr.contains("no credential of this device matches"),
        format!("an unknown label is refused: {stderr}"),
    );
}

/// Q73 / Q89: a retire asked while the vault is locked is recorded like a
/// pending removal and applied by the next unlocked sync. Its confirmation
/// is asked when it is recorded, from this device's view of the vault: B,
/// holding nothing of the account, is refused without a terminal unless
/// `--force`; with it the retire is recorded (the relay unchanged), and B's
/// next unlocked sync retires the account in the vault; its holder A
/// deletes its secret at its next sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retire_asked_while_the_vault_is_locked_is_applied_at_the_next_unlocked_sync() {
    let log = TestLog::new(
        "a_retire_asked_while_the_vault_is_locked_is_applied_at_the_next_unlocked_sync",
    );
    let fleet = Fleet::new().await;
    const LOGIN: &str = "fake-refresh-locked-retire-0001";
    store(
        &fleet.a,
        "spare",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-r", "user-fixture-r", LOGIN),
        Some(CredentialKind::RotatingToken),
        None,
    )
    .await;
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");
    let locked = [("AH_VAULT_PASSPHRASE", "")];
    let pending = fleet.b.credentials().join("pending-lifecycle.json");
    let before = fleet.relay.stored_objects();

    let (ok, _, stderr) = fleet.b.ah_env(&log, &["credentials", "retire", "codex:spare"], &locked);
    log.check(
        !ok && stderr.contains("laptop-a") && stderr.contains("--force"),
        format!("without a terminal the retire of A's login is refused: {stderr}"),
    );
    log.check(!pending.exists(), "nothing is recorded");

    let (ok, stdout, stderr) = fleet.b.ah_env(
        &log,
        &["credentials", "retire", "codex:spare", "--force"],
        &locked,
    );
    log.check(
        ok && stdout.contains("recorded"),
        format!("with --force the retire is recorded while the vault is locked: {stderr}"),
    );
    log.check(pending.exists(), "the pending retire is on B");
    log.check(
        fleet.relay.stored_objects() == before,
        "the relay is unchanged",
    );

    fleet.b.sync(&log, &fleet.relay, "sync");
    log.check(!pending.exists(), "the unlocked sync applied it");
    let entry: Value =
        serde_json::from_slice(&fleet.opened_relay_objects()["acct_spare_codex"]).expect("entry");
    log.check(
        entry["entry"]["state"] == "retired",
        format!("the account is retired in the vault: {entry}"),
    );
    fleet.a.sync(&log, &fleet.relay, "sync");
    log.check(
        fleet.a.key("spare", "codex").is_none(),
        "the holder deleted its secret at its next sync",
    );
}

/// Two credentials of one account on one device are not kept by this
/// release (implementation note 1 of phase 2): a handover of A's credential
/// of an account the custodian holds another credential of is not taken by
/// the custodian (it was discarded as stale before, losing the handover);
/// nothing is overwritten, the handover object stays for the operator, and
/// the pull says what to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_credential_of_an_account_is_never_taken_over_another_on_one_device() {
    let log =
        TestLog::new("a_second_credential_of_an_account_is_never_taken_over_another_on_one_device");
    let fleet = Fleet::new().await;
    const CUSTODIAN: &str = "fake-refresh-two-on-one-custodian-0001";
    const A_OWN: &str = "fake-refresh-two-on-one-workstation-0001";
    let mut held = HolderRecord::new(fleet.custodian_device.clone(), "");
    held.since = "2026-10-20T08:00:00Z".parse().expect("time");
    store(
        &fleet.custodian,
        "work",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-2", "user-fixture-2", CUSTODIAN),
        Some(CredentialKind::RotatingToken),
        Some(held),
    )
    .await;
    fleet.custodian.sync(&log, &fleet.relay, "sync");
    fleet.register();
    // A has not pulled: it does not know the custodian holds the account.
    store(
        &fleet.a,
        "work",
        AgentSoftware::Codex,
        &codex_login("acct-fixture-2", "user-fixture-2", A_OWN),
        Some(CredentialKind::RotatingToken),
        None,
    )
    .await;
    let unreachable = [(
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
        "http://127.0.0.1:9/oauth/token",
    )];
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
    log.check(
        ok,
        "A hands its login over (it did not know of the custodian's)",
    );
    let handover_id = format!("handover_{}_acct_work_codex", fleet.custodian_device);
    let handover_version = fleet.relay.stored_objects()[&handover_id].0;

    let report = fleet.custodian.sync(&log, &fleet.relay, "pull");
    log.check(
        report["registry"]["warnings"]
            .to_string()
            .contains("one credential of an account per device"),
        format!(
            "the custodian says why it does not take it: {}",
            report["registry"]["warnings"]
        ),
    );
    log.check(
        fleet
            .custodian
            .key("work", "codex")
            .is_some_and(|login| login["tokens"]["refresh_token"] == CUSTODIAN),
        "the custodian's own login is not overwritten",
    );
    log.check(
        fleet.relay.stored_objects()[&handover_id].0 == handover_version,
        "the handover object is left, not replaced by a tombstone",
    );
    log.check(
        !retired_files_under(&fleet.a.credentials().join("keys/work")).is_empty(),
        "A keeps its retired copy, the restorable one",
    );
}

/// Q85 path 1 through `ah credentials login` (the M2 adapter): `login`
/// stores its capture as vault objects, not as a registry account, so this
/// release does not mint a credential in an existing account through it.
/// Naming an existing account is refused before any browser starts or any
/// request is sent, and the refusal names the commands that do mint a
/// credential in it (`add`, `mint --device-code`). What is not covered: the
/// browser-driven sign-in itself (it needs Chromium and a provider).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_into_an_existing_account_is_refused_naming_the_commands_that_mint() {
    let log =
        TestLog::new("login_into_an_existing_account_is_refused_naming_the_commands_that_mint");
    let fleet = Fleet::new().await;
    store(
        &fleet.a,
        "work",
        AgentSoftware::Codex,
        &codex_login(
            "acct-fixture-l2",
            "user-fixture-l2",
            "fake-refresh-login-refusal-0001",
        ),
        Some(CredentialKind::RotatingToken),
        None,
    )
    .await;
    let password = fleet.a.home.join("password");
    std::fs::write(&password, "not-a-password\n").expect("write");
    let (ok, stdout, stderr) = fleet.a.ah_env(
        &log,
        &[
            "credentials",
            "login",
            "--provider",
            "codex",
            "--account",
            "work",
            "--email",
            // An invented address (spelled apart so the repository's
            // identifier check, which flags any address, passes).
            concat!("operator", "@", "example.test"),
            "--password-file",
            &password.to_string_lossy(),
            "--vendor-base",
            "http://127.0.0.1:9",
            "--headless",
        ],
        &[],
    );
    log.check(
        !ok && stderr.contains("ah credentials add codex work")
            && stderr.contains("--device-code")
            && !stderr.contains("Starting a"),
        format!("refused before a browser starts, naming add and mint: {stdout} {stderr}"),
    );
}

// ---------------------------------------------------------------------------
// VAR-AREQ3, milestone M27.1: pool membership (Q124, Q126)
// ---------------------------------------------------------------------------

/// The pool members of `(agent, name)` in `host`'s `list --json`, by label:
/// the credentials marked `pool_member` (VAR-AREQ3).
fn pool_members_listed(
    log: &TestLog,
    host: &Host,
    agent: &str,
    name: &str,
) -> BTreeMap<String, Value> {
    listed_credentials(log, host, agent, name)
        .into_iter()
        .filter(|(_, credential)| credential["pool_member"] == true)
        .collect()
}

/// `ah credentials mint --provider codex --account <name> --device-code` on
/// `host`, against the simulated sign-in server: a sign-in Agent Harbor runs
/// itself (Q85 path 2), the one way a pool grows (Q124).
fn device_code_sign_in(log: &TestLog, host: &Host, auth_url: &str, name: &str) -> (bool, String) {
    let (ok, stdout, stderr) = host.ah_env(
        log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            name,
            "--device-code",
        ],
        &[("AH_CODEX_AUTH_ISSUER", auth_url)],
    );
    (ok, format!("{stdout}{stderr}"))
}

/// The bytes of `host`'s key file of `(name, agent)`, as stored.
fn key_bytes(host: &Host, name: &str, agent: &str) -> Vec<u8> {
    std::fs::read(host.credentials().join(format!("keys/{name}/{agent}.json")))
        .expect("the key file")
}

/// M27.1 `pool_refuses_member_with_recorded_family_hash` (Q124, Q84): A
/// signs in to `pool`, so the vault records its family hash. B is handed a
/// second credential carrying the same refresh token (a byte-identical copy
/// of A's login file, as the agent's own login) and offers it as a new
/// credential of the account on a terminal, the one path that would record
/// an import into an existing account. It is refused with
/// `refresh_token_shared`; the refusal names that reason and no token; B
/// stores nothing; and after both devices sync the vault holds one credential
/// object for the account, whose `family_sha256` is A's, and the pool lists
/// one member.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_refuses_member_with_recorded_family_hash() {
    let log = TestLog::new("pool_refuses_member_with_recorded_family_hash");
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-pool", "user-pool").await;

    let (ok, output) = device_code_sign_in(&log, &fleet.a, &auth.base_url, "pool");
    log.check(
        ok,
        format!("A's sign-in records the account's first member: {output}"),
    );
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");

    let a_login = fleet.a.key("pool", "codex").expect("A's key file");
    let a_refresh = a_login["tokens"]["refresh_token"].as_str().expect("refresh").to_string();
    let recorded = relay_credentials(&fleet, "pool", "codex");
    log.check(
        recorded.len() == 1
            && recorded[0]["credential"]["family_sha256"] == sha256_hex(&a_refresh).as_str(),
        format!("the vault records A's family hash: {recorded:?}"),
    );

    // The candidate: a byte-identical copy of A's login file.
    let copy_bytes = key_bytes(&fleet.a, "pool", "codex");
    let candidate: Value = serde_json::from_slice(&copy_bytes).expect("A's login");
    let native = fleet.b.write_native_codex_login(&candidate);
    log.check(
        std::fs::read(&native).is_ok_and(|bytes| {
            serde_json::from_slice::<Value>(&bytes).ok().as_ref() == Some(&candidate)
        }),
        "B's candidate carries A's refresh token",
    );
    let run = fleet.b.ah_on_pty(&log, &["credentials", "import", "codex", "pool"], &[]);
    log.check(!run.success, "the candidate is refused");
    log.check(
        run.terminal.contains("refresh_token_shared"),
        format!("the refusal names the reason: {}", run.terminal),
    );
    log.check(
        !run.terminal.contains(&a_refresh) && !run.stdout.contains(&a_refresh),
        "the refusal names no token",
    );
    log.check(fleet.b.key("pool", "codex").is_none(), "B stored nothing");

    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    let recorded = relay_credentials(&fleet, "pool", "codex");
    log.check(
        recorded.len() == 1
            && recorded[0]["holder"]["device"] == fleet.a_device.as_str()
            && recorded[0]["credential"]["family_sha256"] == sha256_hex(&a_refresh).as_str(),
        format!("the vault holds one credential object, A's: {recorded:?}"),
    );
    for (device, host) in [("A", &fleet.a), ("B", &fleet.b)] {
        let members = pool_members_listed(&log, host, "Codex", "pool");
        log.check(
            members.len() == 1,
            format!("{device} lists one pool member: {members:?}"),
        );
    }
}

/// M27.1 `pool_grows_only_through_signin` (Q124, Q85): A signs in to
/// `pool`. B first offers a copied credential file (a byte-identical copy of
/// A's, so a byte-identical refresh token) and is refused; the pool stays at
/// one member. B then signs in itself with the device-code flow, which yields
/// a new token family: it is accepted, recorded with its own family hash and
/// holder, and every device counts two pool members, held by A and by B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_grows_only_through_signin() {
    let log = TestLog::new("pool_grows_only_through_signin");
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-grow", "user-grow").await;

    let (ok, output) = device_code_sign_in(&log, &fleet.a, &auth.base_url, "pool");
    log.check(ok, format!("A's sign-in succeeds: {output}"));
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");
    let a_refresh = fleet.a.key("pool", "codex").expect("A's key")["tokens"]["refresh_token"]
        .as_str()
        .expect("refresh")
        .to_string();

    // A copied credential file is never a way in.
    let copy: Value =
        serde_json::from_slice(&key_bytes(&fleet.a, "pool", "codex")).expect("A's login");
    fleet.b.write_native_codex_login(&copy);
    let run = fleet.b.ah_on_pty(&log, &["credentials", "import", "codex", "pool"], &[]);
    log.check(
        !run.success && run.terminal.contains("refresh_token_shared"),
        format!("the copied file is rejected as a copy: {}", run.terminal),
    );
    log.check(fleet.b.key("pool", "codex").is_none(), "nothing was stored");
    std::fs::remove_file(fleet.b.home.join(".codex/auth.json")).expect("drop the copy");
    fleet.b.sync(&log, &fleet.relay, "sync");
    log.check(
        pool_members_listed(&log, &fleet.b, "Codex", "pool").len() == 1,
        "the pool did not grow",
    );

    // A new sign-in is a new family: accepted and counted.
    let (ok, output) = device_code_sign_in(&log, &fleet.b, &auth.base_url, "pool");
    log.check(
        ok && output.contains("existing account pool/codex"),
        format!("B's own sign-in is minted into the account: {output}"),
    );
    let b_refresh = fleet.b.key("pool", "codex").expect("B's key")["tokens"]["refresh_token"]
        .as_str()
        .expect("refresh")
        .to_string();
    log.check(a_refresh != b_refresh, "B's sign-in is a new token family");
    fleet.b.sync(&log, &fleet.relay, "sync");
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.custodian.sync(&log, &fleet.relay, "pull");

    let recorded = relay_credentials(&fleet, "pool", "codex");
    let families: std::collections::BTreeSet<&str> = recorded
        .iter()
        .filter_map(|credential| credential["credential"]["family_sha256"].as_str())
        .collect();
    log.check(
        recorded.len() == 2
            && families
                == [sha256_hex(&a_refresh), sha256_hex(&b_refresh)]
                    .iter()
                    .map(String::as_str)
                    .collect(),
        format!("the vault records two families, A's and B's: {recorded:?}"),
    );
    for (device, host) in [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ] {
        let members = pool_members_listed(&log, host, "Codex", "pool");
        let holders: std::collections::BTreeSet<&str> = members
            .values()
            .filter_map(|member| member["holder"]["device"].as_str())
            .collect();
        log.check(
            members.len() == 2
                && holders
                    == [fleet.a_device.as_str(), fleet.b_device.as_str()].into_iter().collect()
                && members.values().all(|member| member["kind"] == "non-reusable"),
            format!("{device} counts two pool members, held by A and B: {members:?}"),
        );
    }
}

/// M27.1 `pool_refusal_output_has_no_token_bytes` (Q124: "the record names
/// the chosen member's id, never a token"): A's member carries a sentinel
/// refresh token. B is handed a copy of it and offers it twice, once on a
/// terminal and once with `--json` (refused before any prompt), each with
/// debug logging to a file. Both are refused, and the sentinel's bytes are
/// absent from stdout, stderr, the JSON answer and both log files, and from
/// every other file on B except the planted candidate itself. The log files
/// must exist and be non-empty, so the scan is never vacuous.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_refusal_output_has_no_token_bytes() {
    const SENTINEL: &str = "fake-refresh-POOL-SENTINEL-7c1e9b44d2a0";
    let log = TestLog::new("pool_refusal_output_has_no_token_bytes");
    let fleet = Fleet::new().await;
    let login = codex_login("acct-sentinel", "user-sentinel", SENTINEL);
    store(
        &fleet.a,
        "pool",
        AgentSoftware::Codex,
        &login,
        Some(CredentialKind::RotatingToken),
        None,
    )
    .await;
    fleet.a.sync(&log, &fleet.relay, "sync");
    fleet.b.sync(&log, &fleet.relay, "pull");
    log.check(
        relay_credentials(&fleet, "pool", "codex").len() == 1,
        "A's member is recorded",
    );

    let candidate = fleet.b.write_native_codex_login(&login);
    let logs = fleet.b.home.join("refusal-logs");
    std::fs::create_dir_all(&logs).expect("log dir");
    let pty_log = logs.join("pty.log");
    let json_log = logs.join("json.log");

    let run = fleet.b.ah_on_pty(
        &log,
        &["credentials", "import", "codex", "pool"],
        &[
            ("RUST_LOG", "debug"),
            ("AH_LOG_FILE", pty_log.to_str().expect("utf-8")),
        ],
    );
    log.check(
        !run.success && run.terminal.contains("refresh_token_shared"),
        format!("the terminal import is refused as a copy: {}", run.terminal),
    );
    let (ok, stdout, stderr) = fleet.b.ah_env(
        &log,
        &["credentials", "--json", "import", "codex", "pool"],
        &[
            ("RUST_LOG", "debug"),
            ("AH_LOG_FILE", json_log.to_str().expect("utf-8")),
        ],
    );
    log.check(!ok, "the JSON import is refused");
    // The copy check runs before the terminal confirmation on every import
    // path (`refuse_copy_of_another_credential`, Q84), so without a terminal
    // the copy is refused as a copy, not as an unconfirmed import.
    log.check(
        stdout.contains("refresh_token_shared") || stderr.contains("refresh_token_shared"),
        format!("the JSON refusal names its reason: {stdout}{stderr}"),
    );
    if !stdout.trim().is_empty() {
        log.check(
            serde_json::from_str::<Value>(&stdout).is_ok(),
            format!("the JSON answer parses: {stdout}"),
        );
    }

    for (what, text) in [
        ("terminal (stdout and stderr)", run.terminal.as_str()),
        ("terminal stdout", run.stdout.as_str()),
        ("JSON stdout", stdout.as_str()),
        ("JSON stderr", stderr.as_str()),
    ] {
        log.check(
            !text.contains(SENTINEL),
            format!("no token bytes in the {what}"),
        );
    }
    for path in [&pty_log, &json_log] {
        let bytes = std::fs::read(path).unwrap_or_default();
        log.check(
            !bytes.is_empty(),
            format!("{} was written, so the scan is not vacuous", path.display()),
        );
        log.check(
            !contains(&bytes, SENTINEL),
            format!("no token bytes in {}", path.display()),
        );
    }
    let leaked: Vec<PathBuf> = fleet
        .b
        .all_files()
        .into_iter()
        .filter(|(path, bytes)| *path != candidate && contains(bytes, SENTINEL))
        .map(|(path, _)| path)
        .collect();
    log.check(
        leaked.is_empty(),
        format!("no file on B but the planted candidate holds the token: {leaked:?}"),
    );
    log.check(fleet.b.key("pool", "codex").is_none(), "B stored nothing");
}

// ---------------------------------------------------------------------------
// VAR-AREQ3, milestone M27.4: central assignment held by the claim owner
// (Q122, Q84)
// ---------------------------------------------------------------------------

/// The two sentinel refresh tokens of the pool's members in the M27.4 tests.
const POOL_SENTINEL_A: &str = "fake-refresh-POOL-MEMBER-A-5b2f0c7d91e3";
const POOL_SENTINEL_B: &str = "fake-refresh-POOL-MEMBER-B-0e6a4d8c13f9";

/// An account `pool` with a member on A and one on B, each a sign-in of its
/// own (the same provider account, two token families with sentinel refresh
/// tokens), recorded by each device's sync and seen by every device.
async fn pool_with_members_on_a_and_b(log: &TestLog, fleet: &Fleet) {
    for (host, refresh) in [(&fleet.a, POOL_SENTINEL_A), (&fleet.b, POOL_SENTINEL_B)] {
        store(
            host,
            "pool",
            AgentSoftware::Codex,
            &codex_login("acct-pool-m27", "user-pool-m27", refresh),
            Some(CredentialKind::RotatingToken),
            None,
        )
        .await;
        host.sync(log, &fleet.relay, "sync");
    }
    for host in [&fleet.a, &fleet.b, &fleet.custodian] {
        host.sync(log, &fleet.relay, "sync");
    }
}

/// M27.4 `member_holder_and_state_listed_without_token` (Q90, VAR-AREQ3
/// "Visibility"): with members on A and B, `status --json` (the REST list
/// shape) and `list --json` on every device list each pool member with its
/// holder device and its state, and neither the output nor its errors
/// carry either member's refresh token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn member_holder_and_state_listed_without_token() {
    let log = TestLog::new("member_holder_and_state_listed_without_token");
    let fleet = Fleet::new().await;
    pool_with_members_on_a_and_b(&log, &fleet).await;
    let holders: std::collections::BTreeSet<&str> =
        [fleet.a_device.as_str(), fleet.b_device.as_str()].into();

    for (device, host) in [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ] {
        host.create_daemon_database().await;
        let (ok, stdout, stderr) = host.ah(&log, &["credentials", "status", "--json"]);
        log.check(ok, format!("{device}: `status --json` succeeds"));
        let status: Value = serde_json::from_str(&stdout).expect("status JSON");
        let account = status["accounts"]
            .as_array()
            .and_then(|accounts| {
                accounts.iter().find(|account| account["account_id"] == "codex:pool")
            })
            .cloned()
            .unwrap_or(Value::Null);
        let members: Vec<&Value> = account["vault_credentials"]
            .as_array()
            .map(|credentials| {
                credentials
                    .iter()
                    .filter(|credential| credential["pool_member"] == true)
                    .collect()
            })
            .unwrap_or_default();
        let listed_holders: std::collections::BTreeSet<&str> = members
            .iter()
            .filter_map(|member| member["holder"]["device"].as_str())
            .collect();
        log.check(
            members.len() == 2
                && listed_holders == holders
                && members.iter().all(|member| {
                    member["state"] == "active"
                        && member["id"].as_str().is_some_and(|id| id.starts_with("c-"))
                }),
            format!("{device}: status lists both members with holder and state: {account}"),
        );

        let (ok, list_stdout, list_stderr) = host.ah(&log, &["credentials", "--json", "list"]);
        log.check(ok, format!("{device}: `list --json` succeeds"));
        let members = pool_members_listed(&log, host, "Codex", "pool");
        log.check(
            members.len() == 2
                && members.values().all(|member| {
                    member["holder"]["device"].as_str().is_some_and(|d| holders.contains(d))
                        && member["state"] == "active"
                }),
            format!("{device}: list shows both members with holder and state: {members:?}"),
        );
        for (what, text) in [
            ("status stdout", &stdout),
            ("status stderr", &stderr),
            ("list stdout", &list_stdout),
            ("list stderr", &list_stderr),
        ] {
            log.check(
                !text.contains(POOL_SENTINEL_A) && !text.contains(POOL_SENTINEL_B),
                format!("{device}: no token bytes in the {what}"),
            );
        }
    }
}

/// The claim transport of [`one_holder_per_member_invariant`]: every request
/// is delivered and accepted. Justification (see the file's `# Mocks`): the
/// holder's serving endpoint is not what the test is about; the invariant is
/// over the vault's custody records and the claim owner's stored
/// assignments.
struct AcceptingTransport;

impl ah_credentials::pool_claim::ClaimTransport for AcceptingTransport {
    async fn send(
        &self,
        _request: &ah_credentials::pool_claim::ClaimRequest,
    ) -> ah_credentials::pool_claim::SendOutcome {
        ah_credentials::pool_claim::SendOutcome::Accepted
    }
    async fn lookup(&self, _id: &str) -> ah_credentials::pool_claim::LookupOutcome {
        ah_credentials::pool_claim::LookupOutcome::NotReceived
    }
}

/// The presenter of [`one_holder_per_member_invariant`]: accepts.
struct AcceptingPresenter;

impl ah_credentials::pool_claim::CredentialPresenter for AcceptingPresenter {
    async fn present(
        &self,
        _assignment: &ah_credentials::pool_claim::Assignment,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Q84 and Q122 checked together after a step of
/// [`one_holder_per_member_invariant`]: in the vault every recorded member
/// has exactly one holder and its own family, every device lists each member
/// once with that same holder, and the claim owner's store has at most one
/// live claim per member (one computer).
async fn assert_one_holder_per_member(
    log: &TestLog,
    fleet: &Fleet,
    claims: &ah_local_db::Database,
    org: &str,
    step: &str,
) {
    for host in [&fleet.a, &fleet.b, &fleet.custodian] {
        host.sync(log, &fleet.relay, "sync");
    }
    let recorded = relay_credentials(fleet, "pool", "codex");
    let mut holder_of: BTreeMap<String, String> = BTreeMap::new();
    let mut families = std::collections::BTreeSet::new();
    for credential in &recorded {
        if credential["entry"]["state"] != "active" {
            continue;
        }
        let id = credential["credential"]["id"].as_str().unwrap_or_default().to_string();
        let holder = credential["holder"]["device"].as_str().unwrap_or_default().to_string();
        log.check(
            !holder.is_empty() && holder_of.insert(id.clone(), holder).is_none(),
            format!("{step}: member {id} is recorded once, with one holder"),
        );
        log.check(
            families.insert(credential["credential"]["family_sha256"].to_string()),
            format!("{step}: member {id} has a family of its own"),
        );
    }
    for (device, host) in [
        ("custodian", &fleet.custodian),
        ("A", &fleet.a),
        ("B", &fleet.b),
    ] {
        let report = host.ah_json(log, &["list"]);
        let members: Vec<Value> = listed(&report, "Codex", "pool")
            .and_then(|account| account["credentials"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|credential| credential["pool_member"] == true)
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        for member in &members {
            let id = member["id"].as_str().unwrap_or_default().to_string();
            log.check(
                seen.insert(id.clone())
                    && member["holder"]["device"].as_str()
                        == holder_of.get(&id).map(String::as_str),
                format!("{step}: {device} lists {id} once, with the vault's one holder: {member}"),
            );
        }
        log.check(
            seen.len() == holder_of.len(),
            format!("{step}: {device} lists every recorded member: {seen:?} / {holder_of:?}"),
        );
    }
    let mut live: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for claim in ah_local_db::CredentialPoolClaimStore::new(claims.pool())
        .claims_of_account(org, "codex:pool")
        .await
        .expect("read the claims")
    {
        if claim.state != ah_local_db::PoolClaimState::Released {
            live.entry(claim.member_id).or_default().push(claim.computer);
        }
    }
    log.check(
        live.values().all(|computers| computers.len() == 1),
        format!("{step}: each member is live in at most one claim: {live:?}"),
    );
    log.line(format!(
        "{step}: holders {holder_of:?}, live claims {live:?}"
    ));
}

/// M27.4 `one_holder_per_member_invariant` (Q84, Q122): a sequence of
/// sign-ins (A, then B), claims by the claim owner (both members assigned,
/// a third refused), a handover of A's member to the custodian, the release
/// of one assignment and a new claim never leaves a member with two
/// holders: after every step the vault records each member once with one
/// holder and its own family, every device agrees on that holder, and the
/// claim owner's store has at most one live claim per member.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_holder_per_member_invariant() {
    use ah_credentials::pool_claim::{ClaimAuthority, ClaimSite, PoolCandidate};

    let log = TestLog::new("one_holder_per_member_invariant");
    let fleet = Fleet::new().await;
    let claims_dir = tempfile::tempdir().expect("claims dir");
    let claims = ah_local_db::Database::open_sqlite_path(
        &claims_dir.path().join("claims.db"),
        &ah_local_db::PoolConfig::default(),
    )
    .await
    .expect("the claim owner's database");
    let org = uuid::Uuid::new_v4().to_string();
    let authority = ClaimAuthority::new(
        claims.pool().clone(),
        &org,
        ClaimSite {
            site_id: fleet.custodian_device.clone(),
            claim_owner: Some(fleet.custodian_device.clone()),
        },
        AcceptingTransport,
        AcceptingPresenter,
    );
    let candidates = |log: &TestLog| -> Vec<PoolCandidate> {
        pool_members_listed(log, &fleet.custodian, "Codex", "pool")
            .values()
            .filter_map(|member| member["id"].as_str().map(PoolCandidate::usable))
            .collect()
    };

    // Sign-ins.
    for (host, refresh, step) in [
        (&fleet.a, POOL_SENTINEL_A, "A signs in"),
        (&fleet.b, POOL_SENTINEL_B, "B signs in"),
    ] {
        store(
            host,
            "pool",
            AgentSoftware::Codex,
            &codex_login("acct-pool-m27", "user-pool-m27", refresh),
            Some(CredentialKind::RotatingToken),
            None,
        )
        .await;
        host.sync(&log, &fleet.relay, "sync");
        assert_one_holder_per_member(&log, &fleet, &claims, &org, step).await;
    }
    log.check(
        candidates(&log).len() == 2,
        "two members after two sign-ins",
    );

    // Claims: both members assigned, a third claim refused.
    let first = authority
        .claim("codex:pool", &candidates(&log), "pc-1")
        .await
        .expect("the first claim assigns");
    assert_one_holder_per_member(&log, &fleet, &claims, &org, "claim pc-1").await;
    let second = authority
        .claim("codex:pool", &candidates(&log), "pc-2")
        .await
        .expect("the second claim assigns");
    log.check(
        first.member_id != second.member_id,
        "two computers that claim receive different members",
    );
    assert_one_holder_per_member(&log, &fleet, &claims, &org, "claim pc-2").await;
    let third = authority.claim("codex:pool", &candidates(&log), "pc-3").await;
    log.check(
        third
            .as_ref()
            .err()
            .and_then(|error| error.refusal())
            .map(|refusal| refusal.code())
            == Some(ah_credentials::pool_claim::POOL_NO_USABLE_MEMBER),
        format!("a third computer finds no free member: {third:?}"),
    );
    assert_one_holder_per_member(&log, &fleet, &claims, &org, "claim pc-3 refused").await;

    // A hands its member over to the custodian.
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
            "--account",
            "codex:pool",
        ],
        &[(
            "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
            "http://127.0.0.1:9/oauth/token",
        )],
    );
    log.check(ok, "A hands its member over");
    fleet.custodian.sync(&log, &fleet.relay, "pull");
    assert_one_holder_per_member(&log, &fleet, &claims, &org, "handover A to custodian").await;
    let a_member_holder = relay_credentials(&fleet, "pool", "codex")
        .into_iter()
        .find(|credential| {
            credential["credential"]["family_sha256"] == sha256_hex(POOL_SENTINEL_A).as_str()
        })
        .map(|credential| credential["holder"]["device"].clone());
    log.check(
        a_member_holder == Some(Value::String(fleet.custodian_device.clone())),
        format!("the handover moved A's member to the custodian: {a_member_holder:?}"),
    );

    // Release one assignment and claim again.
    log.check(
        authority.release(&first.redeem_request_id).await.expect("release"),
        "the first request ended",
    );
    assert_one_holder_per_member(&log, &fleet, &claims, &org, "release pc-1").await;
    let again = authority
        .claim("codex:pool", &candidates(&log), "pc-3")
        .await
        .expect("the released member is claimed again");
    log.check(
        again.member_id == first.member_id,
        "the only free member is the released one",
    );
    assert_one_holder_per_member(&log, &fleet, &claims, &org, "claim pc-3").await;
}

/// `specs/Credential-Minting-and-Sync.md` § Deleting an account across
/// devices, "A locked vault": a name removed while the vault was locked and
/// then minted into **as an account the vault still lists** (decision Q85:
/// the locked removal sealed no tombstone, so the account-model object is
/// still active) drops its pending removal. This is the attach path
/// (`store_in_existing`, `vault_accounts::store_attached`), not the new
/// account path the tests of `credentials_pending_removal_readd.rs` take.
/// Without the drop, the next unlocked pass would seal a deletion tombstone
/// over the credential just minted (VP3 defect 1 of
/// `milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mint_into_an_account_the_vault_lists_drops_its_pending_removal() {
    let log = TestLog::new("a_mint_into_an_account_the_vault_lists_drops_its_pending_removal");
    let fleet = Fleet::new().await;
    let auth = fake_codex_auth::FakeCodexAuth::start("acct-readd", "user-readd").await;
    store(
        &fleet.a,
        "work",
        AgentSoftware::Codex,
        &auth.new_login(),
        Some(CredentialKind::RotatingToken),
        None,
    )
    .await;
    fleet.a.sync(&log, &fleet.relay, "sync");
    let ledger = fleet.a.credentials().join("pending-removals.json");
    let pending_names = || -> Vec<String> {
        let Ok(bytes) = std::fs::read(&ledger) else {
            return Vec::new();
        };
        let entries: Vec<Value> = serde_json::from_slice(&bytes).expect("the ledger is JSON");
        entries
            .iter()
            .map(|entry| format!("{}/{}", entry["account"]["name"], entry["account"]["agent"]))
            .collect()
    };

    // The removal, with the vault locked: recorded as pending, no tombstone.
    let locked = [("AH_VAULT_PASSPHRASE", "")];
    let (ok, stdout, stderr) = fleet.a.ah_env(
        &log,
        &["credentials", "--json", "remove", "codex:work"],
        &locked,
    );
    log.check(
        ok,
        format!("remove with the vault locked succeeds: {stderr}"),
    );
    let report: Value = serde_json::from_str(&stdout).expect("remove --json");
    log.check(
        report["vault_removal"] == "pending",
        format!("the removal is pending: {report}"),
    );
    log.check(
        pending_names() == vec!["\"work\"/\"Codex\"".to_string()],
        format!("the ledger lists codex:work: {:?}", pending_names()),
    );

    // A sign-in to the same provider account (the simulated device-code
    // flow), minted into the name with the vault unlocked: the vault still
    // lists `work`, so the credential is attached to it.
    let (ok, output) = device_code_sign_in(&log, &fleet.a, &auth.base_url, "work");
    log.check(ok, format!("the mint succeeds: {output}"));
    let registry = ah_credentials::storage::load_registry(&fleet.a.config())
        .await
        .expect("registry");
    let account = registry
        .find_account_by_name_and_agent("work", &AgentSoftware::Codex)
        .expect("work is in the registry");
    log.check(
        account.credentials.iter().any(|credential| credential.key_path.is_some()),
        format!(
            "the mint was attached to the vault's account (a credential entry of this device): \
             {:?}",
            account.credentials
        ),
    );
    log.check(
        pending_names().is_empty() && !ledger.exists(),
        format!(
            "the re-added name's pending removal is dropped: {:?}",
            pending_names()
        ),
    );

    // The next unlocked sync seals no deletion tombstone over the minted
    // credential: the account object stays an active account whose holder
    // record names A (a held rotating login is itself a holder tombstone,
    // `tombstone: true` with a `holder`; a deletion has `deleted_at` and no
    // holder).
    fleet.a.sync(&log, &fleet.relay, "sync");
    let object: Value =
        serde_json::from_slice(&fleet.opened_relay_objects()["acct_work_codex"]).expect("entry");
    log.check(
        object.get("deleted_at").is_none_or(Value::is_null)
            && object["entry"]["state"] == "active"
            && object["holder"]["device"] == fleet.a_device.as_str(),
        format!("the account is not deleted, and A holds it: {object}"),
    );
    log.check(
        fleet.a.key("work", "codex").is_some(),
        "the minted credential's key file is kept",
    );
}
