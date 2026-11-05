// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A proxy host for the credential shim's tests (`credential_shim_link.rs`,
//! `credential_shim_real_opencode.rs`): the real `serve-remote` with two
//! ChatGPT logins it holds (distinct ChatGPT account ids), routed to the
//! rotating provider simulator, and helpers for the capture session's
//! account events and the device's login stores. Every token is a fake test
//! value.

// Each test binary uses a different subset of the fixtures.
#![allow(dead_code)]

use std::collections::HashMap;

use ah_config_types::llm_proxy::LlmProxyUrl;
use ah_credentials::held_placeholder::{PLACEHOLDER_LIFETIME, PlaceholderDescriptor};
use ah_credentials::switch_shim::ConfigRoot;
use llm_api_proxy::remote::relay::{DeviceRelay, RelayCredential, RelayTarget};
use llm_api_proxy::remote::shim_link::CredentialShimLaunch;
use serde_json::{Value, json};

use super::rotating_provider::{RotatingProviderSim, Style};
use super::support::*;

/// The vault device id of the simulated proxy host (held logins).
pub const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
/// The two held ChatGPT logins and their ChatGPT account ids.
pub const ACCOUNTS: [(&str, &str); 2] = [
    ("held-chatgpt-a", "acct-shim-a"),
    ("held-chatgpt-b", "acct-shim-b"),
];
/// A Goose version the measured strategy switches by M1.
pub const GOOSE_VERSION: &str = "1.50.1";
/// A second device's token (a capture session of another device).
pub const OTHER_TOKEN: &str = "ahpx_test_other_device_token_0003";

/// One proxy host with the two held logins.
pub struct Host {
    pub work: tempfile::TempDir,
    pub sim: RotatingProviderSim,
    pub setup: ProxySetup,
    pub proxy: ProxyProcess,
    pub ca_pem: String,
    /// Account name -> the simulator's login family.
    pub families: HashMap<String, usize>,
}

/// Store `login` as a Codex account `name` held by this host.
pub async fn add_held(setup: &ProxySetup, name: &str, login: Value) {
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");
    setup.add_account(ah_credentials::AgentSoftware::Codex, name, login).await;
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let entry = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name)
        .expect("entry");
    entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
}

impl Host {
    pub async fn start(log: &mut TestLog, run: &str) -> Self {
        Self::start_with(log, run, |_| {}).await
    }

    /// [`Self::start`], letting `configure` add `serve-remote` options (for
    /// example the admin surface's) to the setup before the proxy starts.
    pub async fn start_with(
        log: &mut TestLog,
        run: &str,
        configure: impl FnOnce(&mut ProxySetup),
    ) -> Self {
        let work = tempfile::tempdir().expect("tempdir");
        let sim =
            RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(3600)).await;
        let mut setup = ProxySetup::bare(work.path());
        setup.routes.extend(sim.route_args());
        setup.upstream_ca = Some(sim.ca_path.clone());
        setup.add_device_token(OTHER_TOKEN, "test-device-2");
        let mut families = HashMap::new();
        for (name, account_id) in ACCOUNTS {
            let issued = sim.new_login(Style::Codex);
            let mut login = issued.codex_auth_json();
            login["tokens"]["account_id"] = Value::String(account_id.to_string());
            add_held(&setup, name, login).await;
            families.insert(name.to_string(), issued.family);
        }
        configure(&mut setup);
        let proxy = setup.start(log, run).await;
        let ca_pem = setup.ca_pem();
        Self {
            work,
            sim,
            setup,
            proxy,
            ca_pem,
            families,
        }
    }

    /// Open an unnamed Goose capture session with `token`: its id, its
    /// account and its placeholder descriptor.
    pub async fn open_goose(
        &self,
        log: &mut TestLog,
        token: &str,
        ah_session: &str,
    ) -> (String, String, PlaceholderDescriptor) {
        self.open_session(log, token, ah_session, "goose").await
    }

    /// Open an unnamed capture session of `agent` with `token`: its id, its
    /// account and its placeholder descriptor.
    pub async fn open_session(
        &self,
        log: &mut TestLog,
        token: &str,
        ah_session: &str,
        agent: &str,
    ) -> (String, String, PlaceholderDescriptor) {
        let response = open_capture_session(
            self.proxy.addr(),
            &self.ca_pem,
            token,
            &json!({ "ah_session_id": ah_session, "agent": agent }),
        )
        .await;
        if response.status != 201 {
            log.fail(format!(
                "{agent} capture session: {} {}",
                response.status,
                response.body_text()
            ));
        }
        let issued: Value = serde_json::from_slice(&response.body).expect("201 JSON");
        log.line(format!("{agent} capture session: {issued}"));
        let descriptor: PlaceholderDescriptor =
            serde_json::from_value(issued["placeholder"].clone()).expect("placeholder");
        (
            issued["capture_session_id"].as_str().expect("id").to_string(),
            issued["account"].as_str().expect("account").to_string(),
            descriptor,
        )
    }

    /// The session's account events (`events.jsonl`).
    pub fn events(&self, session: &str) -> Vec<Value> {
        std::fs::read_to_string(
            self.setup.state_dir.join("capture-sessions").join(session).join("events.jsonl"),
        )
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
    }

    pub fn has_event(&self, session: &str, name: &str) -> bool {
        self.events(session).iter().any(|event| event["event"] == name)
    }

    /// Wait until the session records `name`.
    pub async fn wait_for_event(&self, log: &mut TestLog, session: &str, name: &str) {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        while !self.has_event(session, name) {
            if tokio::time::Instant::now() >= deadline {
                log.fail(format!(
                    "no {name} event; events {:?}\nproxy output:\n{}",
                    self.events(session),
                    self.proxy.output()
                ));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// A device relay for `session` presenting `token` (not served: only
    /// its shim link is used), and the link.
    pub async fn relay(&self, session: &str, token: &str) -> DeviceRelay {
        DeviceRelay::bind(
            "127.0.0.1:0".parse().expect("listen"),
            self.target(session, token),
            &[] as &[&str],
        )
        .await
        .expect("bind relay")
    }

    pub fn target(&self, session: &str, token: &str) -> RelayTarget {
        RelayTarget {
            url: LlmProxyUrl::parse(&format!(
                "https://{PUBLIC_NAME}:{}",
                self.proxy.addr().port()
            ))
            .expect("proxy url"),
            ca_pem: self.ca_pem.clone(),
            credential: RelayCredential::new(session.to_string(), token.to_string())
                .expect("credential"),
            dial: Some(self.proxy.addr()),
        }
    }

    /// A model request of Goose's `chatgpt_codex` provider for `session`,
    /// from the login store under `root`: its placeholder bearer and its
    /// `ChatGPT-Account-Id`.
    pub async fn goose_request(&self, session: &str, root: &Path) -> HttpResponse {
        let tokens = read_tokens(root);
        let body = r#"{"model":"gpt-5.5","input":"hi","stream":true}"#;
        let request = format!(
            "POST /backend-api/codex/responses HTTP/1.1\r\nHost: chatgpt.com\r\n\
             content-type: application/json\r\nauthorization: Bearer {}\r\n\
             chatgpt-account-id: {}\r\ncontent-length: {}\r\n\r\n{body}",
            tokens["access_token"].as_str().expect("access_token"),
            tokens["account_id"].as_str().expect("account_id"),
            body.len()
        );
        let auth = basic(session, VALID_TOKEN);
        let (status, head, tunnel) = connect_tunnel(
            self.proxy.addr(),
            &self.ca_pem,
            "chatgpt.com:443",
            Some(&auth),
        )
        .await;
        assert_eq!(status, 200, "CONNECT chatgpt.com: {head}");
        let mut inner = tunnel_tls(tunnel.expect("tunnel"), &self.ca_pem, "chatgpt.com")
            .await
            .expect("tunnel TLS");
        exchange(&mut inner, request.as_bytes()).await
    }
}

/// Goose's ChatGPT login store under a `GOOSE_PATH_ROOT`.
pub fn tokens_path(root: &Path) -> PathBuf {
    root.join("config")
        .join(ah_credentials::goose_login::CHATGPT_PROVIDER)
        .join(ah_credentials::goose_login::TOKENS_FILE)
}

pub fn read_tokens(root: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(tokens_path(root)).expect("tokens.json"))
        .expect("tokens JSON")
}

/// A `GOOSE_PATH_ROOT` holding the placeholder login of `descriptor`, as a
/// remote-mode launch writes it.
pub fn goose_root(descriptor: &PlaceholderDescriptor) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("goose root");
    let (provider, tokens) = descriptor
        .goose_tokens_expiring(chrono::Utc::now(), PLACEHOLDER_LIFETIME)
        .expect("goose tokens");
    assert_eq!(provider, ah_credentials::goose_login::CHATGPT_PROVIDER);
    let path = tokens_path(root.path());
    std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
    std::fs::write(&path, tokens.to_string()).expect("tokens.json");
    root
}

pub fn account_id_of(account: &str) -> &'static str {
    ACCOUNTS
        .iter()
        .find(|(name, _)| *name == account)
        .map(|(_, id)| *id)
        .expect("known account")
}

pub fn launch(root: &Path) -> CredentialShimLaunch {
    CredentialShimLaunch {
        agent: ah_credentials::AgentSoftware::Goose,
        version: GOOSE_VERSION.to_string(),
        root: root.to_path_buf(),
        layout: ConfigRoot::GoosePathRoot,
    }
}

/// Fail when a token the simulated provider issued is in `text`.
pub fn assert_no_issued_token(
    log: &mut TestLog,
    sim: &RotatingProviderSim,
    label: &str,
    text: &str,
) {
    let issued = sim.issued_tokens();
    log.check(!issued.is_empty(), "the provider issued tokens to look for");
    log.check(
        !issued.iter().any(|token| text.contains(token.as_str())),
        format!("no token the provider issued is in {label}"),
    );
}
