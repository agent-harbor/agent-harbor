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
            .stdin(std::process::Stdio::null());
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

    // `ah credentials remove` confirms the retirement.
    let (ok, _, _) = device.ah(&mut log, &["credentials", "remove", "work"], &[]);
    log.check(ok, "remove succeeds");
    log.check(
        device.entry("work", AgentSoftware::Codex).await.is_none(),
        "the entry is gone",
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
        other.entry("work", AgentSoftware::Codex).await.is_none(),
        "it gets nothing",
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
    for (id, plaintext) in fleet.opened_objects() {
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
