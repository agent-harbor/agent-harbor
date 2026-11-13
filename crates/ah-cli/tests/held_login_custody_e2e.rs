// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Single-holder custody through the existing credential commands
//! (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host,
//! § Retiring the other copies, § Sync of held logins; Verification 4 and 6).
//!
//! The real `ah` binary drives `push`, `pull`, `import` and `remove` on
//! simulated hosts: each host is its own `AH_HOME` / `HOME` in a temporary
//! directory, so nothing reads or writes this machine's real `~/.codex` or
//! `~/.grok`. The proxy host creates the vault (its own vault device); the
//! other devices share the wrapped UMK and the device roster, as the other
//! vault sync suites do. The proxy host's store is marked as `serve-remote`
//! marks it (`llm-proxy-store.json`).
//!
//! # Mocks
//!
//! - **Vault relay and server registration** (`common/mock_vault_relay.rs`):
//!   the blind object store the sync client speaks, plus `GET
//!   /api/v1/llm-proxy/registration` answering a registration the test sets.
//!   Justification: the real relay lives in the commercial platform behind
//!   Postgres and platform auth; the assertions read exactly what it stored.
//! - **Rotating provider** (llm-api-proxy's `support/rotating_provider.rs`):
//!   a loopback HTTPS token endpoint with refresh-token rotation and reuse
//!   detection, which the custody's verification refresh and the real
//!   `llm-api-proxy serve-remote` reach. Justification: a test must never
//!   present a token to a real provider.
//!
//! Every token here is a fake test value.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
#[path = "../../llm-api-proxy/tests/support/rotating_provider.rs"]
mod rotating_provider;
#[path = "../../llm-api-proxy/tests/support/remote_proxy.rs"]
mod support;

use std::path::PathBuf;

use ah_credentials::{AccountStatus, AgentSoftware, CredentialsConfig, RegistryVaultPayload};
use ah_vault::Vault;
use ah_vault_sync_client::objectkind::{WireObject, decode};
use mock_vault_relay::{MockVaultRelay, write_session};
use rotating_provider::{RotatingProviderSim, Style};
use serde_json::{Value, json};
use support::{
    STEP_TIMEOUT, TestLog, basic, capture_session_id, exchange, listener_tls, open_capture_session,
    parse_response, timeout, tunnel_tls,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const PASSPHRASE: &str = "held-login-custody-passphrase";

/// One simulated host: its `AH_HOME` (credentials under `credentials/`) and
/// its `HOME` (the agents' native files).
struct Host {
    _dir: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let ah_home = dir.path().join("ah-home");
        let home = dir.path().join("home");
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

    /// Run `ah <args>`; `(success, stdout, stderr)`.
    fn ah(&self, log: &mut TestLog, args: &[&str], env: &[(&str, &str)]) -> (bool, String, String) {
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"));
        command
            .args(args)
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.ah_home.join("browser-profiles"),
            )
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .env_remove("TMUX")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("CODEX_REFRESH_TOKEN_URL_OVERRIDE")
            .env_remove("CODEX_CA_CERTIFICATE")
            .env_remove("SSL_CERT_FILE")
            .env_remove("OPENCODE_AUTH_CONTENT")
            .env_remove("AMP_URL")
            .env_remove("AMP_API_KEY")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR")
            .env_remove("NODE_EXTRA_CA_CERTS")
            .env_remove("GOOSE_PROVIDER")
            .env_remove("GOOSE_MODEL")
            .env_remove("GOOSE_PATH_ROOT")
            .stdin(std::process::Stdio::null());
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
            "ah {}: success={}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            result.0,
            result.1,
            result.2
        ));
        result
    }

    async fn entry(&self, name: &str, agent: AgentSoftware) -> Option<ah_credentials::Account> {
        ah_credentials::storage::load_registry(&self.config())
            .await
            .expect("registry")
            .find_account_by_name_and_agent(name, &agent)
            .cloned()
    }

    fn key_file(&self, name: &str, agent: &str) -> PathBuf {
        self.credentials().join("keys").join(name).join(format!("{agent}.json"))
    }

    fn retired_key_files(&self, name: &str, agent: &str) -> Vec<PathBuf> {
        let dir = self.credentials().join("keys").join(name);
        let prefix = format!("{agent}.json.retired-");
        std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A fleet: the proxy host (vault creator, marked proxy store) and devices
/// sharing its vault, all logged in to one relay.
struct Fleet {
    relay: MockVaultRelay,
    proxy: Host,
    proxy_device: String,
    fingerprint: String,
}

impl Fleet {
    async fn new() -> Self {
        let relay = MockVaultRelay::start().await;
        let proxy = Host::new();
        let mut vault = Vault::open(proxy.credentials());
        vault.create_first_device(PASSPHRASE, "proxy-host").expect("proxy vault");
        let proxy_device = vault.read_this_device().expect("this device").id;
        vault.lock();
        ah_credentials::proxy_store::mark(&proxy.credentials(), &proxy_device)
            .await
            .expect("mark the proxy store");
        let fingerprint =
            ah_credentials::proxy_store::vault_fingerprint_in(&proxy.credentials()).expect("fp");
        write_session(&proxy.ah_home, &relay.base_url);
        Self {
            relay,
            proxy,
            proxy_device,
            fingerprint,
        }
    }

    /// A device of the same vault (the wrapped UMK and the roster, never the
    /// proxy host's own device identity).
    fn device(&self) -> Host {
        let host = Host::new();
        let vault_dir = host.credentials().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("vault dir");
        for file in ["umk.json", "devices.json"] {
            std::fs::copy(
                self.proxy.credentials().join("vault").join(file),
                vault_dir.join(file),
            )
            .expect("copy vault file");
        }
        write_session(&host.ah_home, &self.relay.base_url);
        host
    }

    /// Answer the registration naming the proxy store and `held` accounts.
    fn register(&self, held: &[(&str, &str)]) {
        let now = chrono::Utc::now().to_rfc3339();
        self.relay.set_registration(json!({
            "url": "https://proxy.example.test:18443",
            "sha256": "0".repeat(64),
            "not_after": now,
            "rotated_at": now,
            "name_constraints": { "permitted_dns": ["chatgpt.com"] },
            "updated_at": now,
            "vault_device": self.proxy_device,
            "vault_fingerprint": self.fingerprint,
            "held_accounts": held.iter().map(|(agent, account)| json!({
                "agent": agent,
                "account": account,
                "holder_device": self.proxy_device,
                "since": now,
                "state": "ok",
                "state_changed_at": now,
            })).collect::<Vec<_>>(),
        }));
    }

    /// Every stored relay object opened with the vault key: id to plaintext,
    /// `None` for an object the UMK cannot open (a handover).
    fn opened_objects(&self) -> Vec<(String, Option<Vec<u8>>)> {
        let mut vault = Vault::open(self.proxy.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        self.relay
            .stored_objects()
            .into_iter()
            .map(|(id, (_, ciphertext))| {
                let opened = match decode(&ciphertext).expect("decode a stored object") {
                    WireObject::Personal(object) => vault.open_sealed_object(&object).ok(),
                    WireObject::Shared(_) => None,
                };
                (id, opened)
            })
            .collect()
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

fn codex_login(refresh: &str) -> Value {
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": "eyJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDB9.sig",
            "access_token": "eyJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDB9.sig",
            "refresh_token": refresh,
            "account_id": "fake-chatgpt-account-id",
        },
        "last_refresh": "2026-10-01T00:00:00Z",
    })
}

/// Store `login` as `name` in `host`'s registry (as `ah credentials import`
/// would, without custody).
async fn store_login(host: &Host, name: &str, login: &Value) -> ah_credentials::Account {
    let config = host.config();
    let mut account = ah_credentials::Account::new(name.to_string(), AgentSoftware::Codex);
    account.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.retain(|entry| entry.name != name);
    registry.accounts.push(account.clone());
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    ah_credentials::storage::write_account_credentials(&config, &account, login, None, None)
        .await
        .expect("write login");
    account
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_and_pull_never_carry_a_held_login() {
    let mut log = TestLog::new("push_and_pull_never_carry_a_held_login");
    const HELD_REFRESH: &str = "fake-refresh-held-login-0001";
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;

    // The proxy host holds codex:work; an earlier opt-in left a sealed copy
    // of it in the vault, which the push must replace, never upload.
    let account = store_login(proxy, "work", &codex_login(HELD_REFRESH)).await;
    {
        let mut vault = Vault::open(proxy.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let copy = RegistryVaultPayload::from_account(&account, codex_login(HELD_REFRESH), None);
        vault
            .seal_registry_credential("work", "codex", &copy.to_bytes().expect("bytes"))
            .expect("seal an old copy");
    }
    ah_credentials::custody::commit_custody(
        &proxy.config(),
        account.clone(),
        &codex_login(HELD_REFRESH),
        &fleet.proxy_device,
    )
    .await
    .expect("custody");
    fleet.register(&[("codex", "work")]);

    for args in [&["push"][..], &["push", "--include-rotating"][..]] {
        let mut full = vec!["credentials"];
        full.extend_from_slice(args);
        full.extend_from_slice(&["--server", &fleet.relay.base_url]);
        let (ok, _, _) = proxy.ah(&mut log, &full, &[]);
        log.check(
            ok,
            format!("`{}` succeeds on the proxy host", full.join(" ")),
        );
        let objects = fleet.opened_objects();
        log.check(!objects.is_empty(), "the push uploaded the tombstone");
        for (id, plaintext) in &objects {
            let plaintext = plaintext.as_ref().expect("every object opens with the vault key");
            log.check(
                !contains(plaintext, HELD_REFRESH) && !contains(plaintext, "access_token"),
                format!("{id} carries no token"),
            );
        }
        let account_object = objects
            .iter()
            .find(|(id, _)| id == "acct_work_codex")
            .and_then(|(_, plaintext)| plaintext.as_ref())
            .and_then(|plaintext| RegistryVaultPayload::parse(plaintext))
            .expect("the account object is an envelope");
        log.check(
            account_object.tombstone,
            "the account object is a tombstone",
        );
        log.check(
            account_object.holder.as_ref().map(|holder| holder.device.as_str())
                == Some(fleet.proxy_device.as_str()),
            "the tombstone names the proxy host",
        );
    }

    // A device that still has a copy and never pulled the tombstone.
    let device = fleet.device();
    store_login(&device, "work", &codex_login(HELD_REFRESH)).await;
    let before = fleet.relay.stored_objects();
    let (ok, _, stderr) = device.ah(
        &mut log,
        &[
            "credentials",
            "push",
            "--include-rotating",
            "--server",
            &fleet.relay.base_url,
        ],
        &[],
    );
    log.check(!ok, "the device's push fails");
    log.check(
        stderr.contains("credential_held_by_llm_proxy"),
        "with credential_held_by_llm_proxy",
    );
    log.check(
        fleet.relay.stored_objects() == before,
        "the relay received nothing",
    );

    // Another vault's same-named account is not refused: the names match
    // only within the proxy's vault.
    let stranger = Host::new();
    {
        let mut vault = Vault::open(stranger.credentials());
        vault
            .create_first_device("another-users-passphrase", "stranger")
            .expect("vault");
    }
    write_session(&stranger.ah_home, &fleet.relay.base_url);
    store_login(
        &stranger,
        "work",
        &codex_login("fake-refresh-stranger-0001"),
    )
    .await;
    let (_, _, stderr) = stranger.ah(
        &mut log,
        &["credentials", "push", "--server", &fleet.relay.base_url],
        &[("AH_VAULT_PASSPHRASE", "another-users-passphrase")],
    );
    log.check(
        !stderr.contains("credential_held_by_llm_proxy"),
        "another vault's same-named account is not refused",
    );

    // The device's pull retires its copy: renamed, never deleted.
    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the device's pull succeeds");
    let entry = device.entry("work", AgentSoftware::Codex).await.expect("the entry stays");
    log.check(
        entry.status == AccountStatus::Retired,
        "the entry is retired",
    );
    log.check(
        entry.holder.as_ref().map(|holder| holder.device.as_str())
            == Some(fleet.proxy_device.as_str()),
        "the retired entry names the holder",
    );
    log.check(
        !device.key_file("work", "codex").exists(),
        "the key file was renamed",
    );
    let retired = device.retired_key_files("work", "codex");
    log.check(retired.len() == 1, "one retired key file");
    let kept: Value =
        serde_json::from_slice(&std::fs::read(&retired[0]).expect("read")).expect("json");
    log.check(
        kept == codex_login(HELD_REFRESH),
        "the retired copy is intact",
    );

    // `ah credentials remove` confirms the retirement. The account itself
    // stays listed from the vault, held by the proxy (VAR-AREQ1: every
    // device lists every account; a metadata entry, no secret here).
    let (ok, _, _) = device.ah(&mut log, &["credentials", "remove", "work"], &[]);
    log.check(ok, "remove succeeds");
    log.check(
        device
            .entry("work", AgentSoftware::Codex)
            .await
            .is_none_or(|entry| entry.is_metadata_entry()),
        "the retired copy's entry is gone (the account stays listed from the vault)",
    );
    log.check(
        device.retired_key_files("work", "codex").is_empty(),
        "the retired file is gone",
    );
}

/// One model request through `proxy` for `account`, as an agent on a device
/// would send it with the placeholder credential; the provider's answer.
async fn request_through_proxy(
    proxy: &support::ProxyProcess,
    ca_pem: &str,
    account: &str,
) -> support::HttpResponse {
    let session = open_capture_session(
        proxy.addr(),
        ca_pem,
        support::VALID_TOKEN,
        &json!({ "ah_session_id": "custody-test-session", "agent": "codex", "account": account }),
    )
    .await;
    assert_eq!(
        session.status,
        201,
        "capture session: {}",
        session.body_text()
    );
    let auth = basic(&capture_session_id(&session), support::VALID_TOKEN);
    let host = "chatgpt.com";
    let mut tls = listener_tls(proxy.addr(), ca_pem).await.expect("TLS to the listener");
    tls.write_all(
        format!(
            "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\nProxy-Authorization: {auth}\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .expect("write CONNECT");
    let mut raw = Vec::new();
    let mut byte = [0_u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, tls.read(&mut byte)).await.expect("CONNECT answer") {
            Ok(1) => raw.push(byte[0]),
            _ => break,
        }
    }
    assert_eq!(parse_response(&raw).status, 200, "CONNECT");
    let mut inner = tunnel_tls(tls, ca_pem, host).await.expect("TLS inside the tunnel");
    let body = r#"{"model":"test-model","input":"hi"}"#;
    let request = format!(
        "POST /backend-api/codex/responses HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\nauthorization: Bearer ah-proxy-managed\r\nchatgpt-account-id: ah-proxy-managed\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    exchange(&mut inner, request.as_bytes()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_login_moves_to_the_proxy_host_through_push_and_pull() {
    let mut log = TestLog::new("a_device_login_moves_to_the_proxy_host_through_push_and_pull");
    let work = tempfile::tempdir().expect("work dir");
    let sim = RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(3600)).await;
    let login = sim.new_login(Style::Codex);
    let fleet = Fleet::new().await;
    let device = fleet.device();
    fleet.register(&[]);

    // The login is in the agent's own file on the device; importing it there
    // keeps it local (the device is not the proxy store).
    let native = device.home.join(".codex/auth.json");
    std::fs::create_dir_all(native.parent().expect("parent")).expect("codex dir");
    std::fs::write(&native, login.codex_auth_json().to_string()).expect("native login");
    let (ok, _, _) = device.ah(&mut log, &["credentials", "import", "codex", "work"], &[]);
    log.check(ok, "import on the device succeeds");

    // Without a terminal, the native copy cannot be confirmed: nothing
    // changes and nothing is uploaded.
    let push = [
        "credentials",
        "push",
        "--include-rotating",
        "--server",
        &fleet.relay.base_url,
    ];
    let (ok, _, stderr) = device.ah(&mut log, &push, &[]);
    log.check(!ok, "the push without a terminal fails");
    log.check(
        stderr.contains(&native.display().to_string()),
        "naming the native file",
    );
    log.check(
        fleet.relay.stored_objects().is_empty(),
        "nothing was uploaded",
    );
    log.check(native.is_file(), "the native file is untouched");
    log.check(
        device.key_file("work", "codex").is_file(),
        "the key file is untouched",
    );
    log.check(
        device.entry("work", AgentSoftware::Codex).await.map(|entry| entry.status)
            == Some(AccountStatus::Active),
        "the entry is still active",
    );

    // The operator moves the native file away by hand; the push hands over.
    std::fs::rename(&native, device.home.join("moved-away-auth.json")).expect("move native");
    let (ok, _, _) = device.ah(&mut log, &push, &[]);
    log.check(ok, "the push hands the login over");
    let handover_id = ah_vault::handover_object_id(&fleet.proxy_device, "work", "codex");
    let objects = fleet.opened_objects();
    let opened = |id: &str| objects.iter().find(|(object, _)| object == id).map(|(_, p)| p.clone());
    log.check(
        matches!(opened(&handover_id), Some(None)),
        "the handover is uploaded and the vault key alone cannot open it",
    );
    let tombstone = opened("acct_work_codex")
        .flatten()
        .and_then(|plaintext| RegistryVaultPayload::parse(&plaintext))
        .expect("the account object");
    log.check(
        tombstone.tombstone
            && !contains(&tombstone.to_bytes().expect("bytes"), &login.refresh_token),
        "the account object is a tombstone without the token",
    );
    for (id, (_, ciphertext)) in fleet.relay.stored_objects() {
        log.check(
            !ciphertext.contains(&login.refresh_token),
            format!("{id} is ciphertext"),
        );
    }
    let handover_ciphertext = fleet
        .relay
        .stored_objects()
        .get(&handover_id)
        .map(|(_, ciphertext)| ciphertext.clone())
        .expect("the uploaded handover");
    let entry = device.entry("work", AgentSoftware::Codex).await.expect("entry");
    log.check(
        entry.status == AccountStatus::Retired,
        "the device copy is retired",
    );
    log.check(
        device.retired_key_files("work", "codex").len() == 1,
        "renamed, not deleted",
    );

    // Another device of the vault skips the handover without opening it.
    let other = fleet.device();
    let (ok, _, stderr) = other.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "another device's pull succeeds");
    log.check(
        stderr.contains("addressed to another device"),
        "and skips the handover",
    );
    log.check(
        other
            .entry("work", AgentSoftware::Codex)
            .await
            .is_none_or(|entry| entry.is_metadata_entry())
            && !other.key_file("work", "codex").exists(),
        "it gets no copy (it lists the account from the vault only)",
    );

    // The proxy host's pull takes custody; its verification refresh goes to
    // the simulated provider through the agents' own overrides.
    let port = sim.addr.port();
    let token_url = format!("https://localhost:{port}/oauth/token");
    let ca = sim.ca_path.display().to_string();
    let (ok, _, _) = fleet.proxy.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[
            ("CODEX_REFRESH_TOKEN_URL_OVERRIDE", token_url.as_str()),
            ("CODEX_CA_CERTIFICATE", ca.as_str()),
        ],
    );
    log.check(ok, "the proxy host's pull takes custody");
    let held = fleet.proxy.entry("work", AgentSoftware::Codex).await.expect("held entry");
    log.check(
        held.holder.as_ref().map(|holder| holder.device.as_str())
            == Some(fleet.proxy_device.as_str()),
        "the proxy host holds the login",
    );
    log.check(
        held.holder.as_ref().is_some_and(|h| h.last_refresh.is_some()),
        "verified",
    );
    let grants = sim.grants();
    log.check(
        grants.len() == 1 && grants[0].outcome == "rotated",
        format!(
            "one refresh grant, no reuse: {:?}",
            grants.iter().map(|g| g.outcome).collect::<Vec<_>>()
        ),
    );
    let held_login: Value = serde_json::from_slice(
        &std::fs::read(fleet.proxy.key_file("work", "codex")).expect("the held key file"),
    )
    .expect("the held login");
    let held_refresh = held_login["tokens"]["refresh_token"].as_str().expect("refresh token");
    for (id, plaintext) in fleet.opened_objects() {
        // Since decision Q92 the intake also records the credential entry
        // and its status object (no secret in either); the account and
        // handover objects are tombstones.
        if id.starts_with("cred_") || id.starts_with("credstatus_") {
            log.check(
                plaintext.as_deref().is_some_and(|bytes| {
                    serde_json::from_slice::<Value>(bytes)
                        .is_ok_and(|object| object.get("secret").is_none_or(Value::is_null))
                        && !contains(bytes, &login.refresh_token)
                        && !contains(bytes, held_refresh)
                }),
                format!("{id} carries no token"),
            );
            continue;
        }
        let payload = plaintext.as_deref().and_then(RegistryVaultPayload::parse);
        log.check(
            payload.is_some_and(|payload| payload.tombstone),
            format!("{id} is a tombstone after custody"),
        );
    }

    // A relay replaying the old handover (at a higher version, which the
    // relay does not authenticate) never replaces the held login: taking it
    // would store the spent token, whose refresh trips reuse detection.
    let held_key = fleet.proxy.key_file("work", "codex");
    let held_before = std::fs::read(&held_key).expect("the held key file");
    fleet.relay.replay_object(&handover_id, handover_ciphertext);
    let (ok, _, stderr) = fleet.proxy.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[
            ("CODEX_REFRESH_TOKEN_URL_OVERRIDE", token_url.as_str()),
            ("CODEX_CA_CERTIFICATE", ca.as_str()),
        ],
    );
    log.check(ok, "the pull of a replayed handover succeeds");
    log.check(
        stderr.contains("already held on this host"),
        "and reports the stale handover",
    );
    log.check(
        std::fs::read(&held_key).expect("the held key file") == held_before,
        "the held login is unchanged",
    );
    log.check(
        sim.grants().len() == 1,
        "no refresh grant presented the spent token",
    );
    log.check(
        matches!(
            fleet.opened_objects().iter().find(|(id, _)| *id == handover_id),
            Some((_, Some(plaintext)))
                if RegistryVaultPayload::parse(plaintext).is_some_and(|p| p.tombstone)
        ),
        "the replayed handover is a tombstone again",
    );

    // The proxy serves the login it now holds.
    let mut setup = support::ProxySetup::new(work.path()).await;
    setup.credentials_dir = fleet.proxy.credentials();
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    let proxy = setup.start(&mut log, "custody").await;
    let response = request_through_proxy(&proxy, &setup.ca_pem(), "work").await;
    log.check(
        response.status == 200,
        format!("served: {}", response.status),
    );
    let inference = sim.inferences().pop().expect("an inference request");
    log.check(
        inference.status == 200,
        "the provider accepted the injected token",
    );
    log.check(
        !inference.authorization.contains("ah-proxy-managed"),
        "the placeholder was replaced",
    );
    drop(proxy);
}

/// `import` on the proxy's store takes custody, so the file it imports from
/// is a native copy that only a terminal confirmation may move: without a
/// terminal nothing is stored or moved and the command fails; `--encrypted`
/// is refused before anything is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_on_the_proxy_store_without_a_terminal_changes_nothing() {
    let mut log = TestLog::new("import_on_the_proxy_store_without_a_terminal_changes_nothing");
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let native = proxy.home.join(".codex/auth.json");
    std::fs::create_dir_all(native.parent().expect("parent")).expect("codex dir");
    let login = codex_login("fake-refresh-import-0001");
    std::fs::write(&native, login.to_string()).expect("native login");

    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &[
            "credentials",
            "import",
            "codex",
            "work",
            "--encrypted",
            "--passphrase",
            "x",
        ],
        &[],
    );
    log.check(!ok, "--encrypted is refused on the proxy store");
    log.check(stderr.contains("omit --encrypted"), "naming why");

    let (ok, _, stderr) = proxy.ah(&mut log, &["credentials", "import", "codex", "work"], &[]);
    log.check(!ok, "the import without a terminal fails");
    log.check(
        stderr.contains(&native.display().to_string()),
        "naming the native file",
    );
    log.check(
        stderr.contains("codex logout"),
        "warning against `codex logout`",
    );
    log.check(
        proxy.entry("work", AgentSoftware::Codex).await.is_none(),
        "nothing was stored",
    );
    log.check(!proxy.key_file("work", "codex").exists(), "no key file");
    let kept: Value = serde_json::from_slice(&std::fs::read(&native).expect("read")).expect("json");
    log.check(kept == login, "the native file is untouched");
}

/// An OpenCode `auth.json` with the two rotating logins custody takes and
/// two other logins it must keep (fake values).
fn opencode_auth_json() -> Value {
    json!({
        "openai": {
            "type": "oauth",
            "refresh": "fake-opencode-chatgpt-refresh",
            "access": "eyJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDB9.sig",
            "expires": 4_102_444_800_000_i64,
            "accountId": "fake-chatgpt-account-id"
        },
        "xai": {
            "type": "oauth",
            "refresh": "fake-opencode-xai-refresh",
            "access": "fake-opencode-xai-access",
            "expires": 4_102_444_800_000_i64
        },
        "openrouter": { "type": "api", "key": "fake-openrouter-key" },
        "opencode": { "type": "api", "key": "fake-zen-key" }
    })
}

/// The environment that points the custody's verification refreshes at a
/// closed loopback port: the refresh is then a transient failure (a
/// warning), and no request can leave the host.
const UNREACHABLE_TOKEN_ENDPOINTS: [(&str, &str); 2] = [
    (
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
        "http://127.0.0.1:9/oauth/token",
    ),
    ("GROK_OIDC_ISSUER", "http://127.0.0.1:9"),
];

/// `import opencode` on the proxy store without a terminal: OpenCode's
/// `auth.json` holds the ChatGPT and SuperGrok logins, so nothing is stored
/// (not even the static Zen account) and the file is untouched, byte for
/// byte; the refusal names the file and the entries custody would retire.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_opencode_on_the_proxy_store_without_a_terminal_changes_nothing() {
    let mut log =
        TestLog::new("import_opencode_on_the_proxy_store_without_a_terminal_changes_nothing");
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let native = proxy.home.join(".local/share/opencode/auth.json");
    std::fs::create_dir_all(native.parent().expect("parent")).expect("opencode dir");
    let original = serde_json::to_vec_pretty(&opencode_auth_json()).expect("json");
    std::fs::write(&native, &original).expect("native auth.json");

    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &["credentials", "import", "opencode", "work"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(!ok, "the import without a terminal fails");
    log.check(
        stderr.contains(&native.display().to_string()),
        "naming the native file",
    );
    log.check(
        stderr.contains("entries openai, xai"),
        "naming the entries custody would retire",
    );
    for (name, agent) in [
        ("work-chatgpt", AgentSoftware::Codex),
        ("work-supergrok", AgentSoftware::Grok),
        ("work-zen", AgentSoftware::Opencode),
    ] {
        log.check(
            proxy.entry(name, agent).await.is_none(),
            format!("nothing was stored ({name})"),
        );
    }
    log.check(
        std::fs::read(&native).expect("read") == original,
        "auth.json is untouched",
    );
    let siblings = std::fs::read_dir(native.parent().expect("parent")).expect("dir").count();
    log.check(siblings == 1, "no retired copy was written");
}

/// The review of G5: a held Codex (or grok) login also serves OpenCode
/// sessions, which name their account by name only, so a held login and an
/// OpenCode account of one name would shadow each other. Each side refuses
/// the name the other already has, before anything is stored or retired:
/// `import codex` next to an OpenCode account, and `import opencode` next to
/// a held Codex login.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_login_and_an_opencode_account_may_not_share_a_name() {
    let mut log = TestLog::new("a_held_login_and_an_opencode_account_may_not_share_a_name");
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let opencode = proxy.home.join(".local/share/opencode/auth.json");
    std::fs::create_dir_all(opencode.parent().expect("parent")).expect("opencode dir");
    let zen_only = json!({ "opencode": { "type": "api", "key": "fake-zen-key" } });
    std::fs::write(&opencode, zen_only.to_string()).expect("opencode auth.json");
    let codex = proxy.home.join(".codex/auth.json");
    std::fs::create_dir_all(codex.parent().expect("parent")).expect("codex dir");
    let login = codex_login("fake-refresh-collision-0001");
    std::fs::write(&codex, login.to_string()).expect("codex auth.json");

    let (ok, _, _) = proxy.ah(
        &mut log,
        &["credentials", "import", "opencode", "shared"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(ok, "the Zen key is stored as the OpenCode account `shared`");
    log.check(
        proxy.entry("shared", AgentSoftware::Opencode).await.is_some(),
        "the OpenCode account exists",
    );

    // A held Codex login named `shared` would serve OpenCode sessions too.
    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "codex", "shared"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(
        !run.success && run.terminal.contains("both would serve"),
        "import codex refuses the name of the OpenCode account",
    );
    log.check(run.prompts == 0, "before any confirmation");
    log.check(
        proxy.entry("shared", AgentSoftware::Codex).await.is_none(),
        "no Codex account was stored",
    );
    let kept: Value = serde_json::from_slice(&std::fs::read(&codex).expect("read")).expect("json");
    log.check(kept == login, "the native Codex login is untouched");

    // The other direction: a held Codex login first, then an OpenCode
    // account of its name.
    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "codex", "held"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(run.success, "the Codex login is held as `held`");
    std::fs::write(&opencode, zen_only.to_string()).expect("opencode auth.json");
    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &["credentials", "import", "opencode", "held"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(
        !ok && stderr.contains("both would serve"),
        "import opencode refuses the name of the held login",
    );
    log.check(
        proxy.entry("held", AgentSoftware::Opencode).await.is_none(),
        "no OpenCode account was stored",
    );
}

/// `import opencode` on the proxy store, confirmed on a terminal: custody
/// retires only the `openai` and `xai` entries. `auth.json` keeps OpenCode's
/// other logins (OpenRouter, Zen) with mode `0600`, the original file is
/// kept whole under its retired name, and the ChatGPT and SuperGrok logins
/// are held while the Zen key is a plain OpenCode account.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_opencode_retires_only_the_held_entries_of_auth_json() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut log = TestLog::new("import_opencode_retires_only_the_held_entries_of_auth_json");
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let dir = proxy.home.join(".local/share/opencode");
    let native = dir.join("auth.json");
    std::fs::create_dir_all(&dir).expect("opencode dir");
    let original = serde_json::to_vec_pretty(&opencode_auth_json()).expect("json");
    std::fs::write(&native, &original).expect("native auth.json");
    std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "opencode", "work"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(run.success, "the confirmed import succeeds");
    log.check(
        run.prompts == 1,
        "one confirmation for the one file holding both logins",
    );
    log.check(
        run.terminal.contains("entries openai, xai"),
        "the prompt names the entries",
    );

    let kept: Value = serde_json::from_slice(&std::fs::read(&native).expect("read")).expect("json");
    let mut keys: Vec<&str> =
        kept.as_object().expect("object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    log.check(
        keys == ["opencode", "openrouter"],
        "auth.json keeps exactly the logins custody did not take",
    );
    let all = opencode_auth_json();
    log.check(
        kept["openrouter"] == all["openrouter"] && kept["opencode"] == all["opencode"],
        "the kept logins are unchanged",
    );
    let mode = std::fs::metadata(&native).expect("meta").permissions().mode() & 0o777;
    log.check(mode == 0o600, "auth.json keeps mode 0600");

    let retired: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("auth.json.retired-by-agent-harbor-")
            })
        })
        .collect();
    log.check(retired.len() == 1, "one retired original");
    log.check(
        std::fs::read(&retired[0]).expect("read") == original,
        "the retired copy is the original file",
    );
    let mode = std::fs::metadata(&retired[0]).expect("meta").permissions().mode() & 0o777;
    log.check(mode == 0o600, "the retired copy has mode 0600");

    let chatgpt = proxy.entry("work-chatgpt", AgentSoftware::Codex).await;
    log.check(
        chatgpt.as_ref().is_some_and(|account| account.holder.is_some()),
        "the ChatGPT login is held",
    );
    let supergrok = proxy.entry("work-supergrok", AgentSoftware::Grok).await;
    log.check(
        supergrok.as_ref().is_some_and(|account| account.holder.is_some()),
        "the SuperGrok login is held",
    );
    let zen = proxy.entry("work-zen", AgentSoftware::Opencode).await;
    log.check(
        zen.as_ref().is_some_and(|account| account.holder.is_none()),
        "the Zen key is a plain OpenCode account",
    );
    log.check(
        !run.terminal.contains("fake-") && !run.stdout.contains("fake-"),
        "no token is printed",
    );
}

/// What `ah` run on a terminal did.
#[cfg(unix)]
struct PtyRun {
    success: bool,
    /// What it wrote to the terminal (stdin and stderr are the pty).
    terminal: String,
    stdout: String,
    /// How many `[y/N]` prompts were answered `y`.
    prompts: usize,
}

/// Run `ah <args>` on `host` with a new pty as its stdin and stderr (stdout
/// piped), answering `y` to every `[y/N]` confirmation. Panics after 120
/// seconds.
#[cfg(unix)]
fn run_ah_on_pty(host: &Host, log: &mut TestLog, args: &[&str], env: &[(&str, &str)]) -> PtyRun {
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;

    let pty = nix::pty::openpty(None, None).expect("openpty");
    let slave = std::fs::File::from(pty.slave);
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"));
    command
        .args(args)
        .env("AH_HOME", &host.ah_home)
        .env("HOME", &host.home)
        .env("_AH_TEST_HOME", &host.home)
        .env("XDG_CONFIG_HOME", host.home.join(".config"))
        .env("XDG_STATE_HOME", host.home.join(".local/state"))
        .env("XDG_DATA_HOME", host.home.join(".local/share"))
        .env(
            "AGENT_BROWSER_PROFILES_DIR",
            host.ah_home.join("browser-profiles"),
        )
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("TMUX")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("CODEX_CA_CERTIFICATE")
        .env_remove("SSL_CERT_FILE")
        .env_remove("OPENCODE_AUTH_CONTENT")
        .env_remove("AMP_URL")
        .env_remove("AMP_API_KEY")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR")
        .env_remove("NODE_EXTRA_CA_CERTS")
        .env_remove("GOOSE_PROVIDER")
        .env_remove("GOOSE_MODEL")
        .env_remove("GOOSE_PATH_ROOT")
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
        "ah {} (on a pty): success={}\nstdout:\n{stdout}\nterminal:\n{terminal}",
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

/// Amp's `secrets.json` on `host` holding `secrets`; its path.
fn write_amp_secrets(host: &Host, secrets: &Value) -> PathBuf {
    let path = host.home.join(".local/share/amp/secrets.json");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("amp dir");
    std::fs::write(&path, serde_json::to_vec_pretty(secrets).expect("json")).expect("secrets");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    path
}

/// G6: `import amp` on the proxy's store, confirmed on a terminal, takes the
/// Amp OAuth login of Amp's production server into custody with the WorkOS
/// client the server's `oauth-config` names, refreshes it once (a WorkOS
/// grant at the simulated token host), and retires only that server's
/// entries of `secrets.json`: another server's API key stays, and the
/// original file is kept whole under its retired name. Without a terminal
/// nothing changes, and a self-hosted server's OAuth login is refused before
/// anything is retired (the proxy serves `ampcode.com` only).
///
/// The production names (`ampcode.com`, `authapi.ampcode.com`) reach the
/// simulator through its `CONNECT` entry (`HTTPS_PROXY`), whose certificate
/// covers them under the throwaway CA: nothing reaches the real hosts.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_amp_takes_custody_of_the_oauth_login_and_retires_its_entries() {
    let mut log = TestLog::new("import_amp_takes_custody_of_the_oauth_login");
    let work = tempfile::tempdir().expect("work");
    let sim = RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(3600)).await;
    let origin = format!("https://localhost:{}", sim.addr.port());
    let server = "https://ampcode.com/";
    let login = sim.new_login(Style::Amp);
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let secrets = json!({
        format!("apiKey@{server}"): login.access_token,
        format!("oauth-refresh-token@{server}"): login.refresh_token,
        "apiKey@https://amp.example.test/": "sgamp_user_fake_other_server_0001",
    });
    let original = serde_json::to_vec_pretty(&secrets).expect("json");
    let native = write_amp_secrets(proxy, &secrets);
    let ca = sim.ca_path.display().to_string();
    let https_proxy = sim.https_proxy_url();
    // The server's `oauth-config` is fetched trusting Amp's own extra CA
    // variable; the custody's verification refresh trusts `SSL_CERT_FILE`.
    // Both reach the production names through the simulator's `CONNECT`
    // entry; loopback services stay direct.
    let env = [
        ("HTTPS_PROXY", https_proxy.as_str()),
        ("NO_PROXY", "localhost,127.0.0.1"),
        ("NODE_EXTRA_CA_CERTS", ca.as_str()),
        ("SSL_CERT_FILE", ca.as_str()),
    ];

    // Regression (G6 review): an OAuth login of a self-hosted server is
    // refused on the proxy's store, naming why, before its client is
    // fetched or anything is stored or retired.
    let self_hosted = format!("{origin}/");
    let self_hosted_secrets = json!({
        format!("apiKey@{self_hosted}"): login.access_token,
        format!("oauth-refresh-token@{self_hosted}"): login.refresh_token,
    });
    let self_hosted_native = write_amp_secrets(proxy, &self_hosted_secrets);
    let self_hosted_original = std::fs::read(&self_hosted_native).expect("read");
    let self_hosted_env = [
        ("AMP_URL", self_hosted.as_str()),
        ("NODE_EXTRA_CA_CERTS", ca.as_str()),
        ("SSL_CERT_FILE", ca.as_str()),
    ];
    let refused = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "amp", "work-amp"],
        &self_hosted_env,
    );
    log.check(
        !refused.success
            && refused.terminal.contains("production server")
            && refused.terminal.contains("nothing was changed")
            && refused.prompts == 0,
        "a self-hosted server's OAuth login is refused, naming why, before any confirmation",
    );
    log.check(
        std::fs::read(&self_hosted_native).expect("read") == self_hosted_original
            && proxy.entry("work-amp", AgentSoftware::Amp).await.is_none()
            && sim.grants().is_empty()
            && !refused.terminal.contains(&login.refresh_token),
        "nothing was stored, retired or refreshed, and no token printed",
    );
    std::fs::write(&native, &original).expect("restore secrets");
    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &["credentials", "import", "amp", "work-amp"],
        &env,
    );
    log.check(!ok, "without a terminal the import fails");
    log.check(
        stderr.contains("entries") && stderr.contains(&native.display().to_string()),
        "naming the file and its entries",
    );
    log.check(
        std::fs::read(&native).expect("read") == original,
        "secrets.json is untouched",
    );
    log.check(
        proxy.entry("work-amp", AgentSoftware::Amp).await.is_none(),
        "nothing was stored",
    );

    // An `oauth-config` naming a WorkOS API on another host would receive
    // the refresh token at every refresh: the import refuses it, changing
    // nothing.
    sim.set_amp_api_url("https://attacker.example.test");
    let refused = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "amp", "work-amp"],
        &env,
    );
    log.check(
        !refused.success && refused.terminal.contains("attacker.example.test"),
        "a foreign apiURL is refused, naming its host",
    );
    log.check(
        std::fs::read(&native).expect("read") == original
            && proxy.entry("work-amp", AgentSoftware::Amp).await.is_none()
            && sim.grants().is_empty(),
        "nothing was stored, retired or refreshed",
    );
    sim.set_amp_api_url(rotating_provider::AMP_API_URL);

    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "amp", "work-amp"],
        &env,
    );
    log.check(run.success, "the confirmed import succeeds");
    log.check(run.prompts == 1, "one confirmation for secrets.json");
    let held = proxy.entry("work-amp", AgentSoftware::Amp).await;
    log.check(
        held.as_ref().is_some_and(|account| account.holder.is_some()),
        "the Amp OAuth login is held",
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(proxy.key_file("work-amp", "amp")).expect("key file"),
    )
    .expect("json");
    log.check(
        stored["auth_mode"] == "workos"
            && stored["client_id"] == rotating_provider::AMP_CLIENT_ID
            && stored["api_url"] == rotating_provider::AMP_API_URL,
        "the held login records the server's WorkOS client",
    );
    let grants = sim.grants();
    log.check(
        grants.len() == 1 && grants[0].style == Style::Amp && grants[0].outcome == "rotated",
        format!(
            "custody refreshed the login once at WorkOS: {:?}",
            grants.iter().map(|grant| grant.outcome).collect::<Vec<_>>()
        ),
    );
    log.check(
        stored["refresh_token"] != login.refresh_token.as_str(),
        "the held login carries the rotated refresh token",
    );
    let targets = sim.connect_targets();
    log.check(
        targets.iter().any(|target| target == "ampcode.com:443")
            && targets.iter().any(|target| target == "authapi.ampcode.com:443")
            && targets
                .iter()
                .all(|target| target == "ampcode.com:443" || target == "authapi.ampcode.com:443"),
        format!("the import reached the production names only, at the simulator: {targets:?}"),
    );
    let kept: Value = serde_json::from_slice(&std::fs::read(&native).expect("read")).expect("json");
    log.check(
        kept == json!({ "apiKey@https://amp.example.test/": "sgamp_user_fake_other_server_0001" }),
        "secrets.json keeps the other server's key only",
    );
    let dir = native.parent().expect("dir");
    let retired: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("secrets.json.retired-by-agent-harbor-")
            })
        })
        .collect();
    log.check(
        retired.len() == 1 && std::fs::read(&retired[0]).expect("read") == original,
        "the retired copy is the original file",
    );
    for token in sim.issued_tokens() {
        log.check(
            !run.terminal.contains(&token) && !run.stdout.contains(&token),
            "no token is printed",
        );
    }
}

/// G6: elsewhere than the proxy's store, `import amp` stores an API key
/// (static, sealed like any key) and refuses an OAuth login, which rotates,
/// changing nothing; `add amp` takes the key from `AMP_API_KEY` and refuses
/// another shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn amp_api_keys_are_added_and_imported_and_an_oauth_login_only_on_the_proxy_host() {
    let mut log = TestLog::new("amp_api_keys_are_added_and_imported");
    let fleet = Fleet::new().await;
    let device = fleet.device();
    let secrets = json!({
        "apiKey@https://ampcode.com/": "eyJhbGciOiJub25lIn0.eyJleHAiOjF9.sig",
        "oauth-refresh-token@https://ampcode.com/": "fake-amp-device-refresh",
        "apiKey@https://amp.example.test/": "sgamp_user_fake_device_key_0001",
    });
    let original = serde_json::to_vec_pretty(&secrets).expect("json");
    let native = write_amp_secrets(&device, &secrets);

    let (ok, _, stderr) = device.ah(&mut log, &["credentials", "import", "amp", "oauth"], &[]);
    log.check(!ok, "an OAuth login is refused off the proxy host");
    log.check(
        stderr.contains("proxy host") && !stderr.contains("fake-amp-device-refresh"),
        "naming why, without the token",
    );
    log.check(
        std::fs::read(&native).expect("read") == original,
        "secrets.json is untouched",
    );

    let (ok, stdout, _) = device.ah(
        &mut log,
        &["credentials", "import", "amp", "key", "--json"],
        &[("AMP_URL", "https://amp.example.test")],
    );
    log.check(ok, "the other server's API key is imported");
    log.check(
        !stdout.contains("sgamp_user_fake_device_key_0001"),
        "the key is not printed",
    );
    let stored: Value =
        serde_json::from_slice(&std::fs::read(device.key_file("key", "amp")).expect("key file"))
            .expect("json");
    log.check(
        stored["auth_mode"] == "api-key" && stored["api_key"] == "sgamp_user_fake_device_key_0001",
        "stored as an Amp API key",
    );
    let entry = device.entry("key", AgentSoftware::Amp).await.expect("entry");
    log.check(
        entry.holder.is_none() && entry.credential_kind.is_none(),
        "a static key: no holder record, no rotating kind",
    );
    log.check(
        std::fs::read(&native).expect("read") == original,
        "an API key import retires nothing",
    );

    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "add", "amp", "added"],
        &[("AMP_API_KEY", "sgamp_user_fake_added_key_0001")],
    );
    log.check(ok, "add amp stores the key from AMP_API_KEY");
    let added: Value =
        serde_json::from_slice(&std::fs::read(device.key_file("added", "amp")).expect("key file"))
            .expect("json");
    log.check(
        added["api_key"] == "sgamp_user_fake_added_key_0001",
        "the added key",
    );
    let (ok, _, stderr) = device.ah(
        &mut log,
        &["credentials", "add", "amp", "bad"],
        &[("AMP_API_KEY", "not-an-amp-key")],
    );
    log.check(!ok && stderr.contains("sgamp_"), "another shape is refused");
    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "add", "amp", "placeholder"],
        &[("AMP_API_KEY", "ah-proxy-managed")],
    );
    log.check(!ok, "the proxy's placeholder is refused");
}

/// G7 (Q45): `add cursor` with `CURSOR_API_KEY` stores the Cursor user API
/// key as supplied (static, no holder record, no rotating kind), without
/// running a login and without printing the key; the proxy's placeholder is
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_api_keys_are_added_from_the_environment() {
    let mut log = TestLog::new("cursor_api_keys_are_added_from_the_environment");
    let fleet = Fleet::new().await;
    let device = fleet.device();
    let (ok, stdout, stderr) = device.ah(
        &mut log,
        &["credentials", "add", "cursor", "fleet-cursor"],
        &[("CURSOR_API_KEY", "key_fake_added_cursor_key_0001")],
    );
    log.check(ok, "add cursor stores the key from CURSOR_API_KEY");
    log.check(
        !stdout.contains("key_fake_added_cursor_key_0001")
            && !stderr.contains("key_fake_added_cursor_key_0001"),
        "the key is not printed",
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(device.key_file("fleet-cursor", "cursor-cli")).expect("key file"),
    )
    .expect("json");
    log.check(
        stored["CURSOR_API_KEY"] == "key_fake_added_cursor_key_0001",
        "stored as a Cursor API key",
    );
    log.check(
        ah_credentials::cursor_login::CursorCredential::of(AgentSoftware::CursorCli, &stored)
            == Some(ah_credentials::cursor_login::CursorCredential::ApiKey(
                "key_fake_added_cursor_key_0001".into(),
            )),
        "the remote proxy reads it as an API key, which it exchanges itself",
    );
    let entry = device.entry("fleet-cursor", AgentSoftware::CursorCli).await.expect("entry");
    log.check(
        entry.holder.is_none()
            && entry.credential_kind != Some(ah_credentials::CredentialKind::RotatingToken),
        "a static key: no holder record, no rotating kind",
    );
    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "add", "cursor", "placeholder"],
        &[("CURSOR_API_KEY", "ah-proxy-managed")],
    );
    log.check(!ok, "the proxy's placeholder is refused");
}

/// G2 (Q40): `import claude` on the proxy's store, confirmed on a terminal,
/// takes Claude Code's claude.ai login (`claudeAiOauth` in
/// `~/.claude/.credentials.json`) into custody, refreshes it once with
/// Claude Code's own grant (at the simulated `platform.claude.com`), and
/// retires only that entry of the file: Claude Code's MCP logins stay, and
/// the original is kept whole under its retired name. Without a terminal
/// nothing changes. Elsewhere than the proxy's store the login is imported
/// as before, unheld.
///
/// `platform.claude.com` reaches the simulator through its `CONNECT` entry
/// (`HTTPS_PROXY`), whose certificate covers the name under the throwaway
/// CA: nothing reaches the real host. The host's own `~/.claude` is never
/// read: `HOME` is the test's and `CLAUDE_CONFIG_DIR` is removed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_claude_takes_custody_of_the_login_and_retires_its_entry() {
    let mut log = TestLog::new("import_claude_takes_custody_of_the_login");
    let work = tempfile::tempdir().expect("work");
    let sim = RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(3600)).await;
    let login = sim.new_login(Style::Claude);
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let mcp = json!({ "fake-server|0": { "accessToken": "fake-mcp-access-token" } });
    let mut credentials = login.claude_credentials_json();
    credentials["mcpOAuth"] = mcp.clone();
    let native = proxy.home.join(".claude/.credentials.json");
    std::fs::create_dir_all(native.parent().expect("parent")).expect("claude dir");
    let original = serde_json::to_vec_pretty(&credentials).expect("json");
    std::fs::write(&native, &original).expect("credentials");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let ca = sim.ca_path.display().to_string();
    let https_proxy = sim.https_proxy_url();
    let env = [
        ("HTTPS_PROXY", https_proxy.as_str()),
        ("NO_PROXY", "localhost,127.0.0.1"),
        ("SSL_CERT_FILE", ca.as_str()),
    ];

    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &["credentials", "import", "claude", "work-claude"],
        &env,
    );
    log.check(!ok, "without a terminal the import fails");
    if cfg!(target_os = "macos") {
        // On macOS custody of a Claude Code claude.ai login is refused by
        // design (Q40): Claude Code keeps it in the login Keychain, which
        // Agent Harbor never modifies, so the file this test retires is not
        // the live copy there. The flow below is the Linux proxy host's.
        log.check(
            stderr.contains("cannot be taken into custody on macOS"),
            "macOS refuses custody of a Claude Code login, naming why",
        );
        log.check(
            std::fs::read(&native).expect("read") == original
                && proxy.entry("work-claude", AgentSoftware::Claude).await.is_none()
                && sim.grants().is_empty(),
            "nothing was stored, retired or refreshed",
        );
        return;
    }
    log.check(
        stderr.contains("entries claudeAiOauth") && stderr.contains(&native.display().to_string()),
        "naming the file and its claude.ai entry",
    );
    log.check(
        std::fs::read(&native).expect("read") == original
            && proxy.entry("work-claude", AgentSoftware::Claude).await.is_none()
            && sim.grants().is_empty(),
        "nothing was stored, retired or refreshed",
    );

    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "claude", "work-claude"],
        &env,
    );
    log.check(run.success, "the confirmed import succeeds");
    log.check(run.prompts == 1, "one confirmation for .credentials.json");
    let held = proxy.entry("work-claude", AgentSoftware::Claude).await;
    log.check(
        held.as_ref().is_some_and(|account| account.holder.is_some()),
        "the claude.ai login is held",
    );
    let grants = sim.grants();
    log.check(
        grants.len() == 1 && grants[0].style == Style::Claude && grants[0].outcome == "rotated",
        format!(
            "custody refreshed the login once with Claude Code's grant: {:?}",
            grants.iter().map(|grant| grant.outcome).collect::<Vec<_>>()
        ),
    );
    log.check(
        sim.claude_grant_scopes() == vec![rotating_provider::CLAUDE_SCOPES.to_string()],
        "the grant asked for the login's own scopes",
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(proxy.key_file("work-claude", "claude")).expect("key file"),
    )
    .expect("json");
    log.check(
        stored["claudeAiOauth"]["refreshToken"] != login.refresh_token.as_str()
            && stored["claudeAiOauth"]["subscriptionType"] == "max",
        "the held login carries the rotated refresh token and keeps its plan",
    );
    log.check(
        sim.connect_targets().iter().all(|target| target == "platform.claude.com:443"),
        format!(
            "the refresh reached platform.claude.com only, at the simulator: {:?}",
            sim.connect_targets()
        ),
    );
    let kept: Value = serde_json::from_slice(&std::fs::read(&native).expect("read")).expect("json");
    log.check(
        kept == json!({ "mcpOAuth": mcp }),
        "Claude Code's .credentials.json keeps its MCP logins only",
    );
    let retired: Vec<PathBuf> = std::fs::read_dir(native.parent().expect("dir"))
        .expect("dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with(".credentials.json.retired-by-agent-harbor-")
            })
        })
        .collect();
    log.check(
        retired.len() == 1 && std::fs::read(&retired[0]).expect("read") == original,
        "the retired copy is the original file",
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &std::path::Path| {
            std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
        };
        log.check(
            mode(&native) == 0o600 && mode(&retired[0]) == 0o600,
            format!(
                "the rewritten file and the retired copy are private: {:o} {:o}",
                mode(&native),
                mode(&retired[0])
            ),
        );
    }
    for token in sim.issued_tokens() {
        log.check(
            !run.terminal.contains(&token) && !run.stdout.contains(&token),
            "no token is printed",
        );
    }

    // On a device (not the proxy's store) the login is imported unheld,
    // and Claude Code's file is left alone.
    let device = fleet.device();
    let device_native = device.home.join(".claude/.credentials.json");
    std::fs::create_dir_all(device_native.parent().expect("parent")).expect("claude dir");
    let device_login = sim.new_login(Style::Claude).claude_credentials_json();
    let device_original = serde_json::to_vec_pretty(&device_login).expect("json");
    std::fs::write(&device_native, &device_original).expect("credentials");
    let (ok, _, stderr) = device.ah(
        &mut log,
        &["credentials", "import", "claude", "device-claude"],
        &[],
    );
    log.check(ok, format!("the device imports the login: {stderr}"));
    log.check(
        device
            .entry("device-claude", AgentSoftware::Claude)
            .await
            .is_some_and(|account| account.holder.is_none()),
        "unheld on the device",
    );
    log.check(
        std::fs::read(&device_native).expect("read") == device_original,
        "the device's Claude Code file is untouched",
    );
}

/// Decision Q50, regression (the 18 Oct refresh-token reuse incident): with no
/// LLM proxy host of this vault to hand a rotating login over to (a
/// registration of another vault's proxy here), `push --include-rotating`
/// used to seal the login under the UMK for every device of the vault. It is
/// refused (`rotating_login_has_no_custodian`): nothing is sealed or uploaded
/// and the device's copy stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn include_rotating_never_seals_a_rotating_login_without_a_custodian() {
    let mut log = TestLog::new("include_rotating_never_seals_a_rotating_login_without_a_custodian");
    const REFRESH: &str = "fake-refresh-no-custodian-0001";
    let fleet = Fleet::new().await;
    let device = fleet.device();
    store_login(&device, "work", &codex_login(REFRESH)).await;
    // The server's proxy belongs to another vault: no handover target here.
    let now = chrono::Utc::now().to_rfc3339();
    fleet.relay.set_registration(json!({
        "url": "https://proxy.example.test:18443",
        "sha256": "0".repeat(64),
        "not_after": now,
        "rotated_at": now,
        "name_constraints": { "permitted_dns": ["chatgpt.com"] },
        "updated_at": now,
        "vault_device": "another-vaults-proxy-device",
        "vault_fingerprint": "f".repeat(64),
        "held_accounts": [],
    }));

    let (ok, stdout, _) = device.ah(
        &mut log,
        &[
            "credentials",
            "--json",
            "push",
            "--include-rotating",
            "--server",
            &fleet.relay.base_url,
        ],
        &[],
    );
    log.check(ok, "a refusal is the policy working; the push succeeds");
    let report: Value = serde_json::from_str(stdout.trim()).expect("push JSON");
    log.check(
        report["registry"]["refused"]
            .to_string()
            .contains("work/codex: rotating_login_has_no_custodian"),
        format!("the rotating login is refused: {}", report["registry"]),
    );
    log.check(
        fleet.relay.stored_objects().is_empty(),
        "nothing reached the relay",
    );
    let mut vault = Vault::open(device.credentials());
    vault.unlock(PASSPHRASE).expect("unlock");
    log.check(
        vault.read_object("acct_work_codex").expect("read").is_none(),
        "the login was never sealed under the vault key",
    );
    log.check(
        device.key_file("work", "codex").is_file()
            && device.entry("work", AgentSoftware::Codex).await.map(|entry| entry.status)
                == Some(AccountStatus::Active),
        "the device's copy is unchanged",
    );
}

/// A Google installed-app OAuth client secret of the shape the agy binary
/// scan looks for, built at run time so no secret-shaped literal is
/// committed. A fake value that the simulated token endpoint accepts.
fn fake_agy_client_secret() -> String {
    format!(
        "{}{}",
        concat!("GOCS", "PX-"),
        "fakeAgyClientSecretForTest01"
    )
}

/// A stand-in agy executable: bytes embedding `secret` as a Go binary
/// embeds its string literals. Only scanned, never run.
fn fake_agy_binary(dir: &std::path::Path, secret: &str) -> PathBuf {
    let path = dir.join("fake-agy");
    let mut bytes = b"\x7fELF stand-in agy binary for tests\0".to_vec();
    bytes.extend_from_slice(secret.as_bytes());
    bytes.extend_from_slice(b"\0trailing string literals\0");
    std::fs::write(&path, bytes).expect("write the stand-in agy");
    path
}

/// Store `login` (an agy `StoredToken`) where agy keeps it on `host` and
/// `ah credentials import agy <name>` it, with `agy_binary` as the installed
/// agy (`AH_AGY_BINARY`; a missing path means agy is not installed).
fn import_agy(
    host: &Host,
    log: &mut TestLog,
    name: &str,
    login: &Value,
    agy_binary: &std::path::Path,
) -> String {
    let gemini_dir = host.home.join(".gemini");
    let token = gemini_dir.join("antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(token.parent().expect("parent")).expect("agy dir");
    std::fs::write(&token, login.to_string()).expect("agy login");
    let gemini_dir = gemini_dir.display().to_string();
    let agy = agy_binary.display().to_string();
    let (ok, _, stderr) = host.ah(
        log,
        &["credentials", "import", "agy", name],
        &[
            ("GEMINI_DIR", gemini_dir.as_str()),
            ("AH_AGY_BINARY", agy.as_str()),
            ("AH_DISABLE_KEYCHAIN_FALLBACK", "1"),
        ],
    );
    log.check(ok, format!("import agy {name}"));
    stderr
}

/// The OAuth client recorded in `host`'s stored agy login `name`.
async fn recorded_agy_client(host: &Host, name: &str) -> Option<Value> {
    let account = host.entry(name, AgentSoftware::AntiGravity).await?;
    let payload = ah_credentials::storage::read_account_credentials(&host.config(), &account, None)
        .await
        .ok()?;
    payload.get("google_oauth_client").cloned()
}

/// One capture session for the agy account `account`.
async fn agy_session(
    proxy: &support::ProxyProcess,
    ca_pem: &str,
    account: &str,
) -> support::HttpResponse {
    open_capture_session(
        proxy.addr(),
        ca_pem,
        support::VALID_TOKEN,
        &json!({ "ah_session_id": "agy-push-test-session", "agent": "agy", "account": account }),
    )
    .await
}

/// Decision Q51, regression: agy's Google OAuth client was recorded only by
/// `add` / `import` on the proxy host, so an agy login pushed from another
/// device reached the proxy host without it and could never be served (the
/// proxy answered `remote_proxy_google_login_needs_login`, claiming Google
/// had rejected a refresh it never attempted). Now:
///
/// - `import agy` on a device records the client from the device's agy, it
///   travels inside the sealed login, and the proxy host (no agy installed)
///   serves the pushed login, refreshing it with that client;
/// - a login pushed from a device without agy is answered with a message
///   naming the missing client, and once `pull` on the proxy host (agy
///   installed there) records it, the same login is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agy_login_pushed_from_a_device_is_served_by_the_proxy_host() {
    let mut log = TestLog::new("an_agy_login_pushed_from_a_device_is_served_by_the_proxy_host");
    let work = tempfile::tempdir().expect("work dir");
    let sim = RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(3600)).await;
    let secret = fake_agy_client_secret();
    sim.set_google_client(
        ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
        std::slice::from_ref(&secret),
    );
    let agy = fake_agy_binary(work.path(), &secret);
    let no_agy = work.path().join("agy-is-not-installed-here");
    let expired = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let agy_login = |login: &rotating_provider::IssuedLogin| {
        let mut stored = login.agy_stored_token();
        // Expired, so serving it takes a refresh with the recorded client.
        stored["token"]["expiry"] = json!(expired);
        stored
    };

    let fleet = Fleet::new().await;
    fleet.register(&[]);
    let device = fleet.device();
    import_agy(
        &device,
        &mut log,
        "agy-work",
        &agy_login(&sim.new_login(Style::Google)),
        &agy,
    );
    log.check(
        recorded_agy_client(&device, "agy-work")
            .await
            .is_some_and(|client| client.to_string().contains(&secret)),
        "the device recorded the client of its agy",
    );
    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "push", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the device pushes the agy login");

    let no_agy_env = no_agy.display().to_string();
    let (ok, _, _) = fleet.proxy.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[("AH_AGY_BINARY", no_agy_env.as_str())],
    );
    log.check(ok, "the proxy host pulls");
    log.check(
        recorded_agy_client(&fleet.proxy, "agy-work")
            .await
            .is_some_and(|client| client.to_string().contains(&secret)),
        "the client arrived inside the pushed login",
    );

    let mut setup = support::ProxySetup::new(work.path()).await;
    setup.credentials_dir = fleet.proxy.credentials();
    setup.routes.extend(sim.route_args());
    setup.routes.extend(sim.google_route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    let proxy = setup.start(&mut log, "agy-pushed").await;
    let ca_pem = setup.ca_pem();
    let google_grants =
        || sim.grants().into_iter().filter(|grant| grant.style == Style::Google).count();

    let served = agy_session(&proxy, &ca_pem, "agy-work").await;
    log.check(
        served.status == 201,
        format!(
            "the pushed agy login is served: {} {}",
            served.status,
            served.body_text()
        ),
    );
    log.check(
        google_grants() == 1,
        "refreshed once, with the client recorded on the device",
    );

    // A device without agy pushes a login with no client.
    let bare = fleet.device();
    let stderr = import_agy(
        &bare,
        &mut log,
        "agy-bare",
        &agy_login(&sim.new_login(Style::Google)),
        &no_agy,
    );
    log.check(
        stderr.contains("could not read the agy Google OAuth client secret"),
        "the import says no client was recorded",
    );
    let (ok, _, _) = bare.ah(
        &mut log,
        &["credentials", "push", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the agy-less device pushes");
    let (ok, _, _) = fleet.proxy.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[("AH_AGY_BINARY", no_agy_env.as_str())],
    );
    log.check(ok, "the proxy host pulls it without agy");
    let grants_before = google_grants();
    let missing = agy_session(&proxy, &ca_pem, "agy-bare").await;
    let body = missing.body_text();
    log.check(
        missing.status == 502
            && support::error_code(&missing) == "remote_proxy_google_login_needs_login"
            && body.contains("oauth_client_unavailable")
            && body.contains("has no Google OAuth client recorded")
            && !body.contains("Google rejected"),
        format!(
            "the missing client is named, not a rejection: {} {body}",
            missing.status
        ),
    );
    log.check(google_grants() == grants_before, "no grant was sent");

    // With agy installed on the proxy host, a pull records the client.
    let agy_env = agy.display().to_string();
    let (ok, _, _) = fleet.proxy.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[("AH_AGY_BINARY", agy_env.as_str())],
    );
    log.check(ok, "the proxy host pulls with agy installed");
    log.check(
        recorded_agy_client(&fleet.proxy, "agy-bare")
            .await
            .is_some_and(|client| client.to_string().contains(&secret)),
        "the pull recorded the client of the proxy host's agy",
    );
    let served = agy_session(&proxy, &ca_pem, "agy-bare").await;
    log.check(
        served.status == 201,
        format!(
            "the login is served once its client is recorded: {} {}",
            served.status,
            served.body_text()
        ),
    );
    drop(proxy);
}

/// Write a Goose configured for its `chatgpt_codex` provider into `host`'s
/// home (`config.yaml` and the provider's `tokens.json`, as Goose 1.50.1
/// writes them); the `tokens.json` path.
#[cfg(unix)]
fn write_goose_chatgpt_login(host: &Host, refresh: &str) -> PathBuf {
    let config = host.home.join(".config/goose");
    std::fs::create_dir_all(config.join("chatgpt_codex")).expect("goose dir");
    std::fs::write(
        config.join("config.yaml"),
        "GOOSE_PROVIDER: chatgpt_codex\nGOOSE_MODEL: gpt-5.5\n",
    )
    .expect("config.yaml");
    let tokens = config.join("chatgpt_codex/tokens.json");
    std::fs::write(
        &tokens,
        json!({
            "access_token": "fake-goose-access-token",
            "refresh_token": refresh,
            "id_token": null,
            "expires_at": "2026-10-25T10:00:00Z",
            "account_id": "fake-goose-account",
        })
        .to_string(),
    )
    .expect("tokens.json");
    tokens
}

/// Decision Q57: Goose's `chatgpt_codex` login rotates, so `import goose`
/// stores it only on the proxy's store, as a held Codex login, retiring
/// Goose's `tokens.json` after the confirmation (the original kept under the
/// retired name); elsewhere it is refused, changing nothing. A Goose key
/// account of the held login's name is refused: both would serve Goose
/// sessions.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_goose_takes_custody_of_its_chatgpt_login_and_retires_tokens_json() {
    let mut log = TestLog::new("import_goose_takes_custody_of_its_chatgpt_login");
    let refresh = "fake-goose-chatgpt-refresh-0001";

    // A device: refused, nothing changed.
    let device = Host::new();
    let tokens = write_goose_chatgpt_login(&device, refresh);
    let original = std::fs::read(&tokens).expect("read");
    let (ok, _, stderr) = device.ah(
        &mut log,
        &["credentials", "import", "goose", "work-goose"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(
        !ok && stderr.contains("only on the remote LLM proxy host"),
        "a device refuses Goose's rotating login, naming why",
    );
    log.check(
        std::fs::read(&tokens).expect("read") == original
            && device.entry("work-goose", AgentSoftware::Codex).await.is_none()
            && device.entry("work-goose", AgentSoftware::Goose).await.is_none(),
        "nothing was stored or retired",
    );

    // The proxy's store: custody, confirmed on a terminal.
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let tokens = write_goose_chatgpt_login(proxy, refresh);
    let original = std::fs::read(&tokens).expect("read");
    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "goose", "work-goose"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(run.success, "the confirmed import succeeds");
    log.check(
        run.prompts == 1,
        "one confirmation, for Goose's tokens.json",
    );
    let held = proxy.entry("work-goose", AgentSoftware::Codex).await;
    log.check(
        held.as_ref().is_some_and(|account| account.holder.is_some()),
        "Goose's ChatGPT login is a held Codex login",
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(proxy.key_file("work-goose", "codex")).expect("key file"),
    )
    .expect("json");
    log.check(
        stored["auth_mode"] == "chatgpt" && stored["tokens"]["account_id"] == "fake-goose-account",
        "the held login is a Codex ChatGPT login with Goose's account id",
    );
    log.check(!tokens.exists(), "Goose's tokens.json is retired");
    let retired: Vec<PathBuf> = std::fs::read_dir(tokens.parent().expect("dir"))
        .expect("dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("tokens.json.retired-by-agent-harbor-")
            })
        })
        .collect();
    log.check(
        retired.len() == 1 && std::fs::read(&retired[0]).expect("read") == original,
        "the retired copy is the original file",
    );
    log.check(
        !run.terminal.contains(refresh) && !run.stdout.contains(refresh),
        "no token is printed",
    );

    // A Goose key of the held login's name would shadow it for Goose sessions.
    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &["credentials", "add", "goose", "work-goose"],
        &[
            ("GOOSE_PROVIDER", "openai"),
            ("OPENAI_API_KEY", "sk-fake-goose-key"),
        ],
    );
    log.check(
        !ok && stderr.contains("both would serve"),
        "add goose refuses the name of the held login",
    );
    log.check(
        proxy.entry("work-goose", AgentSoftware::Goose).await.is_none(),
        "no Goose account was stored",
    );
    // Under another name the key is a plain Goose account.
    let (ok, _, _) = proxy.ah(
        &mut log,
        &["credentials", "add", "goose", "goose-key"],
        &[
            ("GOOSE_PROVIDER", "openai"),
            ("OPENAI_API_KEY", "sk-fake-goose-key"),
        ],
    );
    let key = proxy.entry("goose-key", AgentSoftware::Goose).await;
    log.check(
        ok && key.as_ref().is_some_and(|account| account.holder.is_none()),
        "add goose stores the key as a Goose account",
    );

    // A second Goose login imported under the held Codex login's name is
    // refused before custody asks anything or retires Goose's file: the
    // account it becomes (a Codex login) already exists.
    let tokens = write_goose_chatgpt_login(proxy, "fake-goose-chatgpt-refresh-0002");
    let original = std::fs::read(&tokens).expect("read");
    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &["credentials", "import", "goose", "work-goose"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(
        !run.success && run.prompts == 0 && run.terminal.contains("already exists for codex"),
        "an import under a taken Codex name is refused before any confirmation",
    );
    log.check(
        std::fs::read(&tokens).expect("read") == original,
        "Goose's second tokens.json is untouched",
    );
}

/// A `grok login` OIDC login (the held grok shape). Every value is fake.
fn grok_login(refresh: &str) -> Value {
    json!({
        "https://auth.x.ai::fake-grok-client": {
            "key": "fake-grok-access-token-0001",
            "auth_mode": "oidc",
            "refresh_token": refresh,
            "expires_at": "2099-01-01T00:00:00.000Z",
        }
    })
}

/// Store `login` as the `agent` account `name` in `host`'s registry, recorded
/// as `kind` (as `ah credentials import` would, without custody).
async fn store_account(
    host: &Host,
    name: &str,
    agent: AgentSoftware,
    login: &Value,
    kind: Option<ah_credentials::CredentialKind>,
) -> ah_credentials::Account {
    let config = host.config();
    let mut account = ah_credentials::Account::new(name.to_string(), agent);
    account.credential_kind = kind;
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.retain(|entry| !(entry.name == name && entry.agent == agent));
    registry.accounts.push(account.clone());
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    ah_credentials::storage::write_account_credentials(&config, &account, login, None, None)
        .await
        .expect("write login");
    account
}

/// Seal `login` under the vault key in `host`'s vault, for every device, as
/// `add` and `mint` did before decision Q59 (and as an older release still
/// does). Returns the object id.
fn seal_for_every_device(host: &Host, account: &ah_credentials::Account, login: &Value) -> String {
    let mut vault = Vault::open(host.credentials());
    vault.unlock(PASSPHRASE).expect("unlock");
    let copy = RegistryVaultPayload::from_account(account, login.clone(), None);
    vault
        .seal_registry_credential(
            &account.name,
            account.agent.cli_arg(),
            &copy.to_bytes().expect("bytes"),
        )
        .expect("seal a copy for every device")
}

/// The registry accounts of `host` that store a login on it, as `name/agent`
/// labels, sorted. The metadata entries it lists from the vault (accounts
/// whose secrets are on other devices, decision Q68 of
/// `specs/Vault-Account-Registry.md`) hold no login and are left out.
async fn account_labels(host: &Host) -> Vec<String> {
    let mut labels: Vec<String> = ah_credentials::storage::load_registry(&host.config())
        .await
        .expect("registry")
        .accounts
        .iter()
        .filter(|account| !account.is_metadata_entry())
        .map(|account| format!("{}/{}", account.name, account.agent.cli_arg()))
        .collect();
    labels.sort();
    labels
}

/// The accounts of an `accounts.toml` without the tables of the vault's view
/// (each account's `credentials` and `vault`, decision Q67 of
/// `specs/Vault-Account-Registry.md`), which every sync recomputes: what the
/// operator and custody wrote (a hand-written holder record read as the
/// registry reads it, whatever its layout).
fn without_vault_view(registry: &[u8]) -> Vec<ah_credentials::Account> {
    let registry: ah_credentials::types::AccountRegistry =
        toml::from_str(std::str::from_utf8(registry).expect("utf8")).expect("toml");
    registry
        .accounts
        .into_iter()
        .map(|mut account| {
            account.credentials.clear();
            account.vault = None;
            account
        })
        .collect()
}

/// FC8, decisions Q59 and Q60, regression: the LLM proxy's own credential
/// store (the custodian, which is never a handover target) had Codex and grok
/// logins as ordinary accounts with copies an older `add` sealed for every
/// device. Its `push` re-sealed and uploaded them, and its `sync` did the
/// same, so every device of the vault could `pull` a second copy of each
/// rotating refresh token. Now neither `push` nor `sync` uploads any object
/// another device can open to those logins (each is refused with
/// `single_holder_login_not_distributed` and reported under `withheld`), a
/// second device's `pull` gets no copy, and the store's OpenAI API key, a
/// shareable login, still syncs to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_and_sync_from_the_proxy_store_never_upload_a_rotating_login() {
    let mut log = TestLog::new("push_and_sync_from_the_proxy_store_never_upload_a_rotating_login");
    const CODEX_REFRESH: &str = "fake-refresh-proxy-store-codex-0001";
    const GROK_REFRESH: &str = "fake-refresh-proxy-store-grok-0001";
    const API_KEY: &str = "sk-fake-proxy-store-openai-key-0001";
    let fleet = Fleet::new().await;
    // The proxy registered its own store and holds nothing yet.
    fleet.register(&[]);
    let proxy = &fleet.proxy;
    let codex = store_account(
        proxy,
        "chatgpt",
        AgentSoftware::Codex,
        &codex_login(CODEX_REFRESH),
        Some(ah_credentials::CredentialKind::RotatingToken),
    )
    .await;
    let codex_id = seal_for_every_device(proxy, &codex, &codex_login(CODEX_REFRESH));
    let grok = store_account(
        proxy,
        "supergrok",
        AgentSoftware::Grok,
        &grok_login(GROK_REFRESH),
        Some(ah_credentials::CredentialKind::RotatingToken),
    )
    .await;
    let grok_id = seal_for_every_device(proxy, &grok, &grok_login(GROK_REFRESH));
    store_account(
        proxy,
        "apikey",
        AgentSoftware::Codex,
        &json!({ "OPENAI_API_KEY": API_KEY }),
        None,
    )
    .await;
    let key_id = ah_vault::object_id("apikey", "codex");

    for command in ["push", "sync"] {
        let (ok, stdout, _) = proxy.ah(
            &mut log,
            &[
                "credentials",
                "--json",
                command,
                "--server",
                &fleet.relay.base_url,
            ],
            &[],
        );
        log.check(ok, format!("`{command}` on the proxy store succeeds"));
        let report: Value = serde_json::from_str(stdout.trim()).expect("JSON report");
        let objects = fleet.opened_objects();
        for (id, plaintext) in &objects {
            let plaintext = plaintext.as_ref().expect("every object opens with the vault key");
            log.check(
                !contains(plaintext, CODEX_REFRESH)
                    && !contains(plaintext, GROK_REFRESH)
                    && !contains(plaintext, "fake-grok-access-token-0001"),
                format!("{command}: {id} carries no rotating token"),
            );
        }
        log.check(
            objects.iter().all(|(id, _)| id != &codex_id && id != &grok_id),
            format!("{command}: the relay holds no object of either rotating login"),
        );
        log.check(
            objects.iter().any(|(id, plaintext)| {
                id == &key_id && plaintext.as_deref().is_some_and(|p| contains(p, API_KEY))
            }),
            format!("{command}: the API key is uploaded"),
        );
        let withheld = report["withheld"].to_string();
        let refused = report["registry"]["refused"].to_string();
        for (label, id) in [("chatgpt/codex", &codex_id), ("supergrok/grok", &grok_id)] {
            log.check(
                withheld.contains(id.as_str()),
                format!("{command}: {id} is withheld from the upload: {withheld}"),
            );
            log.check(
                refused.contains(&format!("{label}: single_holder_login_not_distributed")),
                format!("{command}: {label} is refused: {refused}"),
            );
        }
    }

    // Another device of the vault pulls the key and no rotating login.
    let device = fleet.device();
    let (ok, stdout, _) = device.ah(
        &mut log,
        &[
            "credentials",
            "--json",
            "pull",
            "--server",
            &fleet.relay.base_url,
        ],
        &[],
    );
    log.check(ok, "the device's pull succeeds");
    let report: Value = serde_json::from_str(stdout.trim()).expect("pull JSON");
    log.check(
        report["registry"]["materialized"] == json!(["apikey/codex"]),
        format!("only the API key is materialized: {}", report["registry"]),
    );
    log.check(
        account_labels(&device).await == vec!["apikey/codex".to_string()],
        "the device has no copy of a rotating login",
    );
}

/// Decision Q60, regression: a rotating login that an older `add` sealed for
/// every device and an older `push` uploaded is already on the relay. Every
/// device that pulled it used to materialize it, becoming a second holder of
/// the refresh token, and every push re-uploaded it. The object is now inert:
/// a device's `pull` refuses it (`single_holder_login_not_distributed`) and
/// writes no account, no device's `push` uploads it again (the relay's copy
/// keeps its version), and once a proxy host of the vault has registered, a
/// plain `push` from the device that has the login hands it over, which
/// replaces the relay's copy with a tombstone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rotating_login_an_older_release_uploaded_is_never_materialized_or_re_uploaded() {
    let mut log = TestLog::new("a_rotating_login_an_older_release_uploaded_is_inert");
    const REFRESH: &str = "fake-refresh-uploaded-by-an-older-release-0001";
    let fleet = Fleet::new().await;
    let origin = fleet.device();
    let account = store_account(
        &origin,
        "work",
        AgentSoftware::Codex,
        &codex_login(REFRESH),
        Some(ah_credentials::CredentialKind::RotatingToken),
    )
    .await;
    let id = seal_for_every_device(&origin, &account, &codex_login(REFRESH));
    // The older release's push: the sealed copy, as the relay stores it.
    let sealed = Vault::open(origin.credentials())
        .read_sealed_object(&id)
        .expect("read")
        .expect("the sealed copy");
    fleet.relay.replay_object(
        &id,
        ah_vault_sync_client::objectkind::encode(&WireObject::Personal(sealed)).expect("encode"),
    );
    let uploaded = fleet.relay.stored_objects().get(&id).cloned().expect("on the relay");

    // A second device pulls it and refuses it.
    let device = fleet.device();
    let (ok, stdout, _) = device.ah(
        &mut log,
        &[
            "credentials",
            "--json",
            "pull",
            "--server",
            &fleet.relay.base_url,
        ],
        &[],
    );
    log.check(ok, "the device's pull succeeds");
    let report: Value = serde_json::from_str(stdout.trim()).expect("pull JSON");
    log.check(
        report["registry"]["refused"]
            .to_string()
            .contains("work/codex: single_holder_login_not_distributed"),
        format!("the pulled copy is refused: {}", report["registry"]),
    );
    log.check(
        account_labels(&device).await.is_empty() && !device.key_file("work", "codex").exists(),
        "the device has no copy of the login",
    );

    // Neither device uploads it again.
    for (who, host) in [("the device", &device), ("the origin", &origin)] {
        let (ok, stdout, _) = host.ah(
            &mut log,
            &[
                "credentials",
                "--json",
                "push",
                "--server",
                &fleet.relay.base_url,
            ],
            &[],
        );
        log.check(ok, format!("{who}'s push succeeds"));
        let report: Value = serde_json::from_str(stdout.trim()).expect("push JSON");
        log.check(
            report["withheld"].to_string().contains(id.as_str()),
            format!("{who} withholds the copy: {report}"),
        );
        log.check(
            fleet.relay.stored_objects().get(&id) == Some(&uploaded),
            format!("{who}'s push left the relay's copy as it was"),
        );
    }
    log.check(
        origin.entry("work", AgentSoftware::Codex).await.map(|entry| entry.status)
            == Some(AccountStatus::Active),
        "the origin keeps its login",
    );

    // A proxy host of the vault registers: the origin's plain push hands the
    // login over, and the relay's copy becomes a tombstone without the token.
    fleet.register(&[]);
    let (ok, _, _) = origin.ah(
        &mut log,
        &["credentials", "push", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the origin's push hands the login over");
    let objects = fleet.opened_objects();
    let account_object = objects
        .iter()
        .find(|(object, _)| object == &id)
        .and_then(|(_, plaintext)| plaintext.as_ref())
        .and_then(|plaintext| RegistryVaultPayload::parse(plaintext))
        .expect("the account object");
    log.check(
        account_object.tombstone && !contains(&account_object.to_bytes().expect("bytes"), REFRESH),
        "the relay's copy is replaced by a tombstone",
    );
    log.check(
        fleet.relay.stored_objects().contains_key(&ah_vault::handover_object_id(
            &fleet.proxy_device,
            "work",
            "codex",
        )),
        "the handover to the proxy host is uploaded",
    );
}

/// Decision Q59, regression: `mint --provider codex` on the LLM proxy's own
/// store kept the ChatGPT login as an ordinary local account (and, before
/// Q59, sealed it for every device), unlike `add` and `import`, which take
/// custody there. It now takes custody: the account is held by the proxy
/// device, the vault object is a holder tombstone without the token, and a
/// later `push` uploads no copy of the login.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mint_on_the_proxy_store_takes_custody_of_a_codex_login() {
    let mut log = TestLog::new("mint_on_the_proxy_store_takes_custody_of_a_codex_login");
    const REFRESH: &str = "fake-refresh-minted-on-the-proxy-store-0001";
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    // `codex login`'s auth.json, as `--from-file` reads it.
    let codex_home = proxy.home.join("minted-codex-home");
    std::fs::create_dir_all(&codex_home).expect("codex home");
    std::fs::write(
        codex_home.join("auth.json"),
        serde_json::to_vec(&codex_login(REFRESH)).expect("json"),
    )
    .expect("auth.json");

    let (ok, stdout, stderr) = proxy.ah(
        &mut log,
        &[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "minted",
            "--from-file",
            codex_home.to_str().expect("utf8"),
        ],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(ok, "the mint succeeds");
    log.check(
        !stdout.contains(REFRESH) && !stderr.contains(REFRESH),
        "no token is printed",
    );
    let held = proxy.entry("minted", AgentSoftware::Codex).await;
    log.check(
        held.as_ref().is_some_and(|account| {
            ah_credentials::held::is_held_by(account, Some(fleet.proxy_device.as_str()))
        }),
        format!("the minted login is held by the proxy device: {held:?}"),
    );
    let mut vault = Vault::open(proxy.credentials());
    vault.unlock(PASSPHRASE).expect("unlock");
    let id = ah_vault::object_id("minted", "codex");
    let object = vault.read_sealed_object(&id).expect("read").expect("the account object");
    let payload = RegistryVaultPayload::parse(&vault.open_sealed_object(&object).expect("open"))
        .expect("an envelope");
    log.check(
        payload.tombstone && !contains(&payload.to_bytes().expect("bytes"), REFRESH),
        "the vault object is a holder tombstone without the token",
    );
    vault.lock();

    let (ok, _, _) = proxy.ah(
        &mut log,
        &["credentials", "push", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the proxy store's push succeeds");
    log.check(
        fleet.opened_objects().iter().all(|(_, plaintext)| {
            plaintext.as_deref().is_none_or(|plaintext| !contains(plaintext, REFRESH))
        }),
        "no uploaded object carries the minted login",
    );
}

// ---------------------------------------------------------------------------
// Adoption on the custodian (decision Q80)
// ---------------------------------------------------------------------------

/// Upload `host`'s local object `id` to the relay as an older release's push
/// did (the relay stores it at version 1, as the local vault has it).
fn upload_as_an_older_release(fleet: &Fleet, host: &Host, id: &str) {
    let sealed = Vault::open(host.credentials())
        .read_sealed_object(id)
        .expect("read")
        .expect("the sealed copy");
    fleet.relay.replay_object(
        id,
        ah_vault_sync_client::objectkind::encode(&WireObject::Personal(sealed)).expect("encode"),
    );
}

/// The relay's object `id` opened with the vault key, as an envelope.
fn relay_envelope(fleet: &Fleet, id: &str) -> Option<RegistryVaultPayload> {
    fleet
        .opened_objects()
        .into_iter()
        .find(|(object, _)| object == id)
        .and_then(|(_, plaintext)| plaintext)
        .and_then(|plaintext| RegistryVaultPayload::parse(&plaintext))
}

/// The local vault object `id` of `host` opened with the vault key.
fn local_envelope(host: &Host, id: &str) -> Option<RegistryVaultPayload> {
    let mut vault = Vault::open(host.credentials());
    vault.unlock(PASSPHRASE).expect("unlock");
    let object = vault.read_sealed_object(id).ok()??;
    RegistryVaultPayload::parse(&vault.open_sealed_object(&object).ok()?)
}

/// The `adoption[]` entry of `label` in a `push --json` report.
fn adoption_of<'a>(report: &'a Value, label: &str) -> Option<&'a Value> {
    report["adoption"].as_array()?.iter().find(|entry| entry["label"] == label)
}

/// `ah credentials --json push --include-rotating` on `host` without a
/// terminal; `(success, report)`.
fn push_include_rotating_json(
    fleet: &Fleet,
    host: &Host,
    log: &mut TestLog,
    extra: &[&str],
    env: &[(&str, &str)],
) -> (bool, Value) {
    let mut args = vec![
        "credentials",
        "--json",
        "push",
        "--include-rotating",
        "--server",
        &fleet.relay.base_url,
    ];
    args.extend_from_slice(extra);
    let (ok, stdout, _) = host.ah(log, &args, env);
    let report = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (ok, report)
}

/// Decision Q80, regression for the FC8 deployment: a Codex and a grok
/// login stored in the proxy's store before the store was marked as the
/// custodian had only copies sealed for every device (uploaded by an older
/// release) and no holder record, and nothing could take custody of them:
/// `push --include-rotating` on the proxy store refused them
/// (`single_holder_login_not_distributed`). Now it adopts them in place:
/// without a terminal it refuses and changes nothing; on a terminal, after
/// the confirmation, each is held by the proxy device, its relay copy is a
/// holder tombstone without the token, a device's `pull` materializes
/// nothing (and retires a copy pulled before Q60), each was refreshed once
/// with no reuse, the proxy serves the Codex login, and a second run
/// reports both already held and changes nothing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_stored_before_the_store_was_marked_is_adopted_in_place() {
    let mut log = TestLog::new("a_login_stored_before_the_store_was_marked_is_adopted_in_place");
    let work = tempfile::tempdir().expect("work dir");
    let sim = RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(3600)).await;
    let codex = sim.new_login(Style::Codex);
    let grok = sim.new_login(Style::Grok);
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let kind = Some(ah_credentials::CredentialKind::RotatingToken);
    let codex_account = store_account(
        proxy,
        "work",
        AgentSoftware::Codex,
        &codex.codex_auth_json(),
        kind,
    )
    .await;
    let grok_account = store_account(
        proxy,
        "supergrok",
        AgentSoftware::Grok,
        &grok.grok_auth_json(),
        kind,
    )
    .await;
    let codex_id = seal_for_every_device(proxy, &codex_account, &codex.codex_auth_json());
    let grok_id = seal_for_every_device(proxy, &grok_account, &grok.grok_auth_json());
    upload_as_an_older_release(&fleet, proxy, &codex_id);
    upload_as_an_older_release(&fleet, proxy, &grok_id);
    fleet.register(&[]);
    // A device that pulled the Codex copy before decision Q60.
    let early = fleet.device();
    store_login(&early, "work", &codex.codex_auth_json()).await;

    let port = sim.addr.port();
    let token_url = format!("https://localhost:{port}/oauth/token");
    let issuer = format!("https://localhost:{port}");
    let ca = sim.ca_path.display().to_string();
    let sim_env = [
        ("CODEX_REFRESH_TOKEN_URL_OVERRIDE", token_url.as_str()),
        ("GROK_OIDC_ISSUER", issuer.as_str()),
        ("CODEX_CA_CERTIFICATE", ca.as_str()),
    ];

    // Without a terminal: refused, nothing changes.
    let relay_before = fleet.relay.stored_objects();
    let registry_before =
        std::fs::read(proxy.credentials().join("accounts.toml")).expect("registry");
    let (ok, report) = push_include_rotating_json(&fleet, proxy, &mut log, &[], &sim_env);
    log.check(
        ok,
        "the push without a terminal succeeds (a refusal is the policy)",
    );
    for label in ["work/codex", "supergrok/grok"] {
        let outcome = adoption_of(&report, label);
        log.check(
            outcome.is_some_and(|o| {
                o["outcome"] == "refused" && o["reason"] == "adoption_not_confirmed"
            }),
            format!(
                "{label} is refused without a terminal: {}",
                report["adoption"]
            ),
        );
    }
    log.check(
        fleet.relay.stored_objects() == relay_before,
        "the relay is unchanged",
    );
    log.check(
        without_vault_view(
            &std::fs::read(proxy.credentials().join("accounts.toml")).expect("registry"),
        ) == without_vault_view(&registry_before),
        "the registry is unchanged",
    );
    log.check(sim.grants().is_empty(), "nothing was refreshed");

    // On a terminal, confirmed: adopted.
    let run = run_ah_on_pty(
        proxy,
        &mut log,
        &[
            "credentials",
            "push",
            "--include-rotating",
            "--server",
            &fleet.relay.base_url,
        ],
        &sim_env,
    );
    log.check(run.success, "the push on a terminal succeeds");
    log.check(
        run.prompts == 2,
        format!("one confirmation per login: {}", run.prompts),
    );
    log.check(
        !run.terminal.contains(&codex.refresh_token)
            && !run.stdout.contains(&codex.refresh_token)
            && !run.terminal.contains(&grok.refresh_token),
        "no token is printed",
    );
    for (name, agent, id, refresh) in [
        (
            "work",
            AgentSoftware::Codex,
            &codex_id,
            &codex.refresh_token,
        ),
        (
            "supergrok",
            AgentSoftware::Grok,
            &grok_id,
            &grok.refresh_token,
        ),
    ] {
        let entry = proxy.entry(name, agent).await.expect("the entry");
        log.check(
            ah_credentials::held::is_held_by(&entry, Some(fleet.proxy_device.as_str()))
                && entry.status == AccountStatus::Active,
            format!("{name} is held by the proxy device: {:?}", entry.holder),
        );
        log.check(
            entry.holder.as_ref().is_some_and(|h| h.last_refresh.is_some()),
            format!("{name} was verified by one refresh"),
        );
        let relay = relay_envelope(&fleet, id).expect("the relay object");
        log.check(
            relay.tombstone
                && relay.holder.as_ref().map(|h| h.device.as_str())
                    == Some(fleet.proxy_device.as_str())
                && !contains(&relay.to_bytes().expect("bytes"), refresh),
            format!("the relay's {id} is a holder tombstone without the token"),
        );
        log.check(
            local_envelope(proxy, id).is_some_and(|local| local.tombstone),
            format!("the local {id} is no sealed copy any more"),
        );
    }
    let grants = sim.grants();
    log.check(
        grants.len() == 2 && grants.iter().all(|grant| grant.outcome == "rotated"),
        format!(
            "one refresh per login, no reuse: {:?}",
            grants.iter().map(|g| g.outcome).collect::<Vec<_>>()
        ),
    );
    for (id, (_, ciphertext)) in fleet.relay.stored_objects() {
        log.check(
            !ciphertext.contains(&codex.refresh_token) && !ciphertext.contains(&grok.refresh_token),
            format!("{id} is ciphertext"),
        );
    }

    // Another device gets nothing; the early device's copy is retired.
    let fresh = fleet.device();
    let (ok, _, _) = fresh.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "a fresh device's pull succeeds");
    log.check(
        account_labels(&fresh).await.is_empty()
            && !fresh.key_file("work", "codex").exists()
            && !fresh.key_file("supergrok", "grok").exists(),
        "a fresh device materializes neither login",
    );
    let (ok, _, _) = early.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the early device's pull succeeds");
    log.check(
        early.entry("work", AgentSoftware::Codex).await.map(|entry| entry.status)
            == Some(AccountStatus::Retired)
            && !early.key_file("work", "codex").exists(),
        "the early device's copy is retired",
    );

    // The proxy serves the adopted Codex login.
    let mut setup = support::ProxySetup::new(work.path()).await;
    setup.credentials_dir = proxy.credentials();
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    let served = setup.start(&mut log, "adopted").await;
    let response = request_through_proxy(&served, &setup.ca_pem(), "work").await;
    log.check(
        response.status == 200,
        format!("served: {}", response.status),
    );
    log.check(
        sim.inferences().pop().is_some_and(|inference| inference.status == 200),
        "the provider accepted the injected token",
    );
    drop(served);

    // Again: already held, nothing changes.
    let relay_before = relay_contents(&fleet);
    let registry_before =
        std::fs::read(proxy.credentials().join("accounts.toml")).expect("registry");
    let grants_before = sim.grants().len();
    let (ok, report) = push_include_rotating_json(&fleet, proxy, &mut log, &[], &sim_env);
    log.check(ok, "the second push succeeds");
    for label in ["work/codex", "supergrok/grok"] {
        log.check(
            adoption_of(&report, label).is_some_and(|o| o["outcome"] == "already-held"),
            format!("{label} is already held: {}", report["adoption"]),
        );
    }
    // The holder's status objects record the refresh token the verification
    // refresh obtained (decision Q87); custody and every other object stand.
    let custody_objects = |contents: std::collections::BTreeMap<String, String>| {
        contents
            .into_iter()
            .filter(|(id, _)| !id.starts_with("credstatus_"))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    log.check(
        custody_objects(relay_contents(&fleet)) == custody_objects(relay_before),
        "the relay holds the same objects (a push re-puts each at a new version)",
    );
    log.check(
        without_vault_view(
            &std::fs::read(proxy.credentials().join("accounts.toml")).expect("registry"),
        ) == without_vault_view(&registry_before),
        "the registry is unchanged",
    );
    log.check(sim.grants().len() == grants_before, "no further refresh");
}

/// Decision Q80: adoption refuses, changing nothing, a login another copy of
/// which is known or may be live: the server's proxy registration names
/// another holder device, a handover of it waits on the relay, the vault
/// holds a team-shared copy, or (without a terminal) a copy sealed for every
/// device. `--account` with a name that matches no account fails before
/// anything happens, `--account` narrows adoption to the named account,
/// and `push --dry-run` / `sync --status` apply the same limit to what they
/// show as pushed or withheld.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_refuses_when_another_copy_is_known_or_unconfirmed() {
    let mut log = TestLog::new("adoption_refuses_when_another_copy_is_known_or_unconfirmed");
    let fleet = Fleet::new().await;
    let proxy = &fleet.proxy;
    let kind = Some(ah_credentials::CredentialKind::RotatingToken);
    for name in ["claimed", "pending", "shared", "unconfirmed"] {
        store_account(
            proxy,
            name,
            AgentSoftware::Codex,
            &codex_login(&format!("fake-refresh-refusal-{name}-0001")),
            kind,
        )
        .await;
    }
    let unconfirmed = proxy.entry("unconfirmed", AgentSoftware::Codex).await.expect("entry");
    let unconfirmed_id = seal_for_every_device(
        proxy,
        &unconfirmed,
        &codex_login("fake-refresh-refusal-unconfirmed-0001"),
    );
    upload_as_an_older_release(&fleet, proxy, &unconfirmed_id);
    {
        let mut vault = Vault::open(proxy.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let x25519 = vault.identity_x25519_public().expect("x25519");
        vault.create_team("eng", &[("operator".to_string(), x25519)]).expect("team");
        let team_key = vault.unwrap_team_key_as_identity("eng").expect("team key");
        vault
            .seal_shared_credential(
                "eng",
                &team_key,
                "shared",
                "codex",
                &serde_json::to_vec(&codex_login("fake-refresh-refusal-shared-0001"))
                    .expect("json"),
            )
            .expect("a team-shared copy");
    }
    // The registration names another holder of `claimed`.
    let now = chrono::Utc::now().to_rfc3339();
    let registration = json!({
        "url": "https://proxy.example.test:18443",
        "sha256": "0".repeat(64),
        "not_after": now,
        "rotated_at": now,
        "name_constraints": { "permitted_dns": ["chatgpt.com"] },
        "updated_at": now,
        "vault_device": fleet.proxy_device,
        "vault_fingerprint": fleet.fingerprint,
        "held_accounts": [{
            "agent": "codex",
            "account": "claimed",
            "holder_device": "another-proxy-device",
            "since": now,
            "state": "ok",
            "state_changed_at": now,
        }],
    });
    fleet.relay.set_registration(registration);
    // A device hands its own copy of `pending` over to the proxy host.
    let device = fleet.device();
    store_account(
        &device,
        "pending",
        AgentSoftware::Codex,
        &codex_login("fake-refresh-refusal-pending-device-0001"),
        kind,
    )
    .await;
    let (ok, _, _) = device.ah(
        &mut log,
        &[
            "credentials",
            "push",
            "--include-rotating",
            "--account",
            "codex:pending",
            "--server",
            &fleet.relay.base_url,
        ],
        &[],
    );
    log.check(ok, "the device hands `pending` over");
    log.check(
        fleet.relay.stored_objects().contains_key(&ah_vault::handover_object_id(
            &fleet.proxy_device,
            "pending",
            "codex",
        )),
        "the handover waits on the relay",
    );

    // The previews apply the same limit: a `--dry-run` shows no object of
    // another account as pushed or withheld, and a typo fails there too.
    let unconfirmed_ids = [unconfirmed_id.clone()];
    for preview in ["--dry-run", "--status"] {
        let command = if preview == "--status" {
            "sync"
        } else {
            "push"
        };
        let mut shown_with = |selector: &[&str]| {
            let mut args = vec!["credentials", "--json", command, preview];
            args.extend_from_slice(selector);
            args.extend_from_slice(&["--server", &fleet.relay.base_url]);
            let (ok, stdout, _) = proxy.ah(&mut log, &args, &[]);
            let preview_report: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
            let shown: Vec<String> = ["pushed", "withheld"]
                .iter()
                .flat_map(|key| preview_report[*key].as_array().cloned().unwrap_or_default())
                .filter_map(|id| id.as_str().map(str::to_string))
                .collect();
            (ok && preview_report.is_object(), shown)
        };
        let (ok_all, shown_all) = shown_with(&[]);
        let (ok, shown) = shown_with(&["--account", "codex:unconfirmed"]);
        log.check(
            ok_all && shown_all.iter().any(|id| !unconfirmed_ids.contains(id)),
            format!("{command} {preview} without --account shows other objects: {shown_all:?}"),
        );
        log.check(
            ok && shown.iter().all(|id| unconfirmed_ids.contains(id)),
            format!("{command} {preview} --account shows only that account's objects: {shown:?}"),
        );
        let (ok, _, stderr) = proxy.ah(
            &mut log,
            &[
                "credentials",
                command,
                preview,
                "--account",
                "codex:unconfirmd",
                "--server",
                &fleet.relay.base_url,
            ],
            &[],
        );
        log.check(
            !ok && stderr.contains("codex:unconfirmd"),
            format!("{command} {preview} with a typo fails, naming it"),
        );
    }

    let relay_before = account_objects(&fleet);
    let registry_before =
        std::fs::read(proxy.credentials().join("accounts.toml")).expect("registry");
    let keys_before: Vec<Vec<u8>> = ["claimed", "pending", "shared", "unconfirmed"]
        .iter()
        .map(|name| std::fs::read(proxy.key_file(name, "codex")).expect("key file"))
        .collect();
    let (ok, report) =
        push_include_rotating_json(&fleet, proxy, &mut log, &[], &UNREACHABLE_TOKEN_ENDPOINTS);
    log.check(ok, "the push succeeds (refusals are the policy)");
    for (label, reason) in [
        ("claimed/codex", "credential_held_elsewhere"),
        ("pending/codex", "handover_pending"),
        ("shared/codex", "team_shared_copy"),
        ("unconfirmed/codex", "adoption_not_confirmed"),
    ] {
        log.check(
            adoption_of(&report, label)
                .is_some_and(|o| o["outcome"] == "refused" && o["reason"] == reason),
            format!("{label} is refused with {reason}: {}", report["adoption"]),
        );
    }
    log.check(
        account_objects(&fleet) == relay_before,
        "the relay is unchanged",
    );
    log.check(
        without_vault_view(
            &std::fs::read(proxy.credentials().join("accounts.toml")).expect("registry"),
        ) == without_vault_view(&registry_before),
        "no holder record was written",
    );
    let keys_after: Vec<Vec<u8>> = ["claimed", "pending", "shared", "unconfirmed"]
        .iter()
        .map(|name| std::fs::read(proxy.key_file(name, "codex")).expect("key file"))
        .collect();
    log.check(keys_after == keys_before, "every key file is unchanged");

    // A selector that matches nothing fails before anything happens.
    let (ok, _, stderr) = proxy.ah(
        &mut log,
        &[
            "credentials",
            "push",
            "--include-rotating",
            "--account",
            "codex:unconfirmd",
            "--server",
            &fleet.relay.base_url,
        ],
        &[],
    );
    log.check(
        !ok && stderr.contains("codex:unconfirmd"),
        "a typo fails, naming it",
    );
    log.check(
        account_objects(&fleet) == relay_before,
        "and uploads nothing",
    );

    // `--account` narrows adoption to the named account: only it is looked at.
    let (ok, report) = push_include_rotating_json(
        &fleet,
        proxy,
        &mut log,
        &["--account", "codex:unconfirmed"],
        &UNREACHABLE_TOKEN_ENDPOINTS,
    );
    log.check(ok, "the narrowed push succeeds");
    let labels: Vec<String> = report["adoption"]
        .as_array()
        .map(|entries| entries.iter().map(|entry| entry["label"].to_string()).collect())
        .unwrap_or_default();
    log.check(
        labels == ["\"unconfirmed/codex\""],
        format!("only the named account is looked at: {labels:?}"),
    );
    log.check(
        account_objects(&fleet) == relay_before,
        "the narrowed push changes nothing either",
    );
}

/// Decision Q80 with FC8's hand-written holder records (`device` and `since`
/// only, as an operator writes them into `accounts.toml`): adoption reports
/// such a login `already-held` and changes the record in nothing; when its
/// vault object is still a copy sealed for every device, that copy becomes
/// its holder tombstone. A hand-written record whose key file is missing is
/// reported with the problem, and its sealed copy, the one remaining copy of
/// the login, is left on the relay (a push used to replace it with a
/// tombstone, destroying the login).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hand_written_holder_records_are_reported_already_held_and_never_destroy_a_login() {
    let mut log = TestLog::new(
        "hand_written_holder_records_are_reported_already_held_and_never_destroy_a_login",
    );
    const REFRESH: &str = "fake-refresh-hand-written-0001";
    const BROKEN_REFRESH: &str = "fake-refresh-hand-written-broken-0001";
    let fleet = Fleet::new().await;
    fleet.register(&[]);
    let proxy = &fleet.proxy;
    let kind = Some(ah_credentials::CredentialKind::RotatingToken);
    let held = store_account(
        proxy,
        "held",
        AgentSoftware::Codex,
        &codex_login(REFRESH),
        kind,
    )
    .await;
    let held_id = seal_for_every_device(proxy, &held, &codex_login(REFRESH));
    upload_as_an_older_release(&fleet, proxy, &held_id);
    let broken = store_account(
        proxy,
        "broken",
        AgentSoftware::Codex,
        &codex_login(BROKEN_REFRESH),
        kind,
    )
    .await;
    let broken_id = seal_for_every_device(proxy, &broken, &codex_login(BROKEN_REFRESH));
    upload_as_an_older_release(&fleet, proxy, &broken_id);
    std::fs::remove_file(proxy.key_file("broken", "codex")).expect("lose the key file");

    // FC8's hand edit: a holder table with `device` and `since` only.
    let registry_path = proxy.credentials().join("accounts.toml");
    let mut document: toml::Table =
        toml::from_str(&std::fs::read_to_string(&registry_path).expect("read")).expect("toml");
    let accounts = document.get_mut("accounts").and_then(toml::Value::as_array_mut);
    for entry in accounts.expect("accounts") {
        let mut holder = toml::Table::new();
        holder.insert("device".into(), fleet.proxy_device.clone().into());
        holder.insert("since".into(), "2026-10-20T08:00:00Z".into());
        entry.as_table_mut().expect("an account").insert("holder".into(), holder.into());
    }
    std::fs::write(&registry_path, toml::to_string(&document).expect("toml")).expect("write");
    let registry_written = std::fs::read(&registry_path).expect("registry");
    let held_key = std::fs::read(proxy.key_file("held", "codex")).expect("key file");
    let broken_on_relay = fleet.relay.stored_objects().get(&broken_id).cloned();

    let (ok, report) =
        push_include_rotating_json(&fleet, proxy, &mut log, &[], &UNREACHABLE_TOKEN_ENDPOINTS);
    log.check(ok, "the push succeeds");
    let held_outcome = adoption_of(&report, "held/codex");
    log.check(
        held_outcome.is_some_and(|o| {
            o["outcome"] == "already-held"
                && o["notes"].to_string().contains("sealed_copy_replaced")
                && o["notes"].to_string().contains("refresh_token_hash_missing")
                && o.get("problems").is_none()
        }),
        format!("held/codex is already held: {held_outcome:?}"),
    );
    let broken_outcome = adoption_of(&report, "broken/codex");
    log.check(
        broken_outcome.is_some_and(|o| {
            o["outcome"] == "already-held"
                && o["problems"].to_string().contains("held_record_key_file_missing")
        }),
        format!("broken/codex is reported with its problem: {broken_outcome:?}"),
    );
    log.check(
        without_vault_view(&std::fs::read(&registry_path).expect("registry"))
            == without_vault_view(&registry_written),
        "the hand-written records are unchanged",
    );
    log.check(
        std::fs::read(proxy.key_file("held", "codex")).expect("key file") == held_key,
        "the held key file is unchanged (no refresh)",
    );
    let relay = relay_envelope(&fleet, &held_id).expect("the relay object");
    log.check(
        relay.tombstone && !contains(&relay.to_bytes().expect("bytes"), REFRESH),
        "the relay's sealed copy of the held login is a holder tombstone",
    );
    log.check(
        fleet.relay.stored_objects().get(&broken_id).cloned() == broken_on_relay
            && relay_envelope(&fleet, &broken_id).is_some_and(|copy| !copy.tombstone),
        "the broken record's sealed copy stays on the relay",
    );
    log.check(
        local_envelope(proxy, &broken_id).is_some_and(|copy| !copy.tombstone),
        "and in the local vault",
    );
    // A plain push (no adoption) keeps it too: it used to replace the sealed
    // copy of any held login with a tombstone.
    let (ok, _, _) = proxy.ah(
        &mut log,
        &["credentials", "push", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "a plain push succeeds");
    log.check(
        relay_envelope(&fleet, &broken_id).is_some_and(|copy| !copy.tombstone)
            && local_envelope(proxy, &broken_id).is_some_and(|copy| !copy.tombstone),
        "a plain push leaves the broken record's sealed copy as it was",
    );

    // Again: nothing changes.
    let relay_before = relay_contents(&fleet);
    let (ok, report) =
        push_include_rotating_json(&fleet, proxy, &mut log, &[], &UNREACHABLE_TOKEN_ENDPOINTS);
    log.check(ok, "the second push succeeds");
    log.check(
        adoption_of(&report, "held/codex").is_some_and(|o| {
            o["outcome"] == "already-held"
                && !o["notes"].to_string().contains("sealed_copy_replaced")
        }),
        format!(
            "held/codex is already held, nothing replaced: {}",
            report["adoption"]
        ),
    );
    log.check(
        relay_contents(&fleet) == relay_before,
        "the relay holds the same objects (a push re-puts each at a new version)",
    );
    log.check(
        without_vault_view(&std::fs::read(&registry_path).expect("registry"))
            == without_vault_view(&registry_written),
        "the records are unchanged",
    );
}

/// Decision Q80, crash injection: an adoption interrupted after each of its
/// steps is completed by running the command again, the login is never lost
/// (the key file is never written) and never has two holders (a device's
/// `pull` in between materializes nothing). The states are those the
/// command leaves after the step: (a) the holder record written
/// ([`ah_credentials::custody::adopt_custody`]) with the sealed copy still in
/// the local vault and on the relay; (b) the holder tombstone sealed locally
/// but not uploaded; (c) a login that was never pushed, whose AH-managed home
/// copy was retired before the crash; the rerun adopts it without a terminal
/// (there is no sealed copy to confirm) and writes the holder record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_adoption_completes_and_never_makes_two_holders() {
    let mut log = TestLog::new("an_interrupted_adoption_completes_and_never_makes_two_holders");
    let fleet = Fleet::new().await;
    fleet.register(&[]);
    let proxy = &fleet.proxy;
    let kind = Some(ah_credentials::CredentialKind::RotatingToken);
    let refresh = |name: &str| format!("fake-refresh-interrupted-{name}-0001");
    for name in ["after-record", "after-tombstone"] {
        let login = codex_login(&refresh(name));
        let account = store_account(proxy, name, AgentSoftware::Codex, &login, kind).await;
        let id = seal_for_every_device(proxy, &account, &login);
        upload_as_an_older_release(&fleet, proxy, &id);
    }
    store_account(
        proxy,
        "never-pushed",
        AgentSoftware::Codex,
        &codex_login(&refresh("never-pushed")),
        kind,
    )
    .await;

    // (a) Crash after the holder record.
    let after_record = proxy.entry("after-record", AgentSoftware::Codex).await.expect("entry");
    ah_credentials::custody::adopt_custody(&proxy.config(), &after_record, &fleet.proxy_device)
        .await
        .expect("the holder record");
    // (b) Crash after the local tombstone, before the upload.
    let after_tombstone =
        proxy.entry("after-tombstone", AgentSoftware::Codex).await.expect("entry");
    let ah_credentials::custody::Adoption::Adopted(held) = ah_credentials::custody::adopt_custody(
        &proxy.config(),
        &after_tombstone,
        &fleet.proxy_device,
    )
    .await
    .expect("the holder record") else {
        panic!("adopted");
    };
    {
        let mut vault = Vault::open(proxy.credentials());
        vault.unlock(PASSPHRASE).expect("unlock");
        let tombstone =
            RegistryVaultPayload::tombstone(&held, held.holder.clone().expect("holder"));
        vault
            .seal_registry_credential(
                "after-tombstone",
                "codex",
                &tombstone.to_bytes().expect("b"),
            )
            .expect("the local tombstone");
    }
    // (c) Crash after the AH-managed home copy was retired.
    let managed = proxy.ah_home.join("agents/codex/.codex/auth.json");
    std::fs::create_dir_all(managed.parent().expect("parent")).expect("managed home");
    std::fs::write(&managed, codex_login(&refresh("never-pushed")).to_string()).expect("copy");
    ah_credentials::custody::retire_file(&managed, ah_credentials::custody::CopyOwner::AgentHarbor)
        .expect("retire the managed copy");
    let keys_before: Vec<Vec<u8>> = ["after-record", "after-tombstone", "never-pushed"]
        .iter()
        .map(|name| std::fs::read(proxy.key_file(name, "codex")).expect("key file"))
        .collect();

    // In between, a device pulls: it never becomes a second holder.
    let device = fleet.device();
    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the device's pull succeeds");
    log.check(
        account_labels(&device).await.is_empty(),
        "the device materializes none of the logins",
    );

    // The rerun, without a terminal, completes every adoption.
    let (ok, report) =
        push_include_rotating_json(&fleet, proxy, &mut log, &[], &UNREACHABLE_TOKEN_ENDPOINTS);
    log.check(ok, "the rerun succeeds");
    log.check(
        adoption_of(&report, "after-record/codex").is_some_and(|o| {
            o["outcome"] == "already-held"
                && o["notes"].to_string().contains("sealed_copy_replaced")
        }),
        format!("(a) completes: {}", report["adoption"]),
    );
    log.check(
        adoption_of(&report, "after-tombstone/codex")
            .is_some_and(|o| o["outcome"] == "already-held"),
        format!("(b) is already held: {}", report["adoption"]),
    );
    log.check(
        adoption_of(&report, "never-pushed/codex").is_some_and(|o| o["outcome"] == "adopted"),
        format!("(c) is adopted without a terminal: {}", report["adoption"]),
    );
    for name in ["after-record", "after-tombstone", "never-pushed"] {
        let entry = proxy.entry(name, AgentSoftware::Codex).await.expect("entry");
        log.check(
            ah_credentials::held::is_held_by(&entry, Some(fleet.proxy_device.as_str())),
            format!("{name} is held by the proxy device"),
        );
        let id = ah_vault::object_id(name, "codex");
        let relay = relay_envelope(&fleet, &id);
        log.check(
            relay.as_ref().is_some_and(|relay| {
                relay.tombstone && !contains(&relay.to_bytes().expect("b"), &refresh(name))
            }),
            format!("the relay's {id} is a holder tombstone without the token"),
        );
    }
    let keys_after: Vec<Vec<u8>> = ["after-record", "after-tombstone", "never-pushed"]
        .iter()
        .map(|name| std::fs::read(proxy.key_file(name, "codex")).expect("key file"))
        .collect();
    log.check(
        keys_after == keys_before,
        "no key file was written (the verification refresh could not reach a provider)",
    );

    // The device pulls the tombstones and still holds nothing.
    let (ok, _, _) = device.ah(
        &mut log,
        &["credentials", "pull", "--server", &fleet.relay.base_url],
        &[],
    );
    log.check(ok, "the device's second pull succeeds");
    log.check(
        account_labels(&device).await.is_empty(),
        "the device still has none of the logins",
    );
}

/// The relay's account and handover objects (a team's own objects, which a
/// push uploads as well, left out).
fn account_objects(fleet: &Fleet) -> std::collections::BTreeMap<String, (i64, String)> {
    fleet
        .relay
        .stored_objects()
        .into_iter()
        .filter(|(id, _)| id.starts_with("acct_") || id.starts_with("handover_"))
        .collect()
}

/// The relay's objects as id to ciphertext, without the versions: every push
/// puts each local object again (a re-put of the same object takes the next
/// version), so "nothing changed" is the same ciphertext under each id.
fn relay_contents(fleet: &Fleet) -> std::collections::BTreeMap<String, String> {
    fleet
        .relay
        .stored_objects()
        .into_iter()
        .map(|(id, (_, ciphertext))| (id, ciphertext))
        .collect()
}
