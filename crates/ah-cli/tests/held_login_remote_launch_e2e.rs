// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]
// The Linux-only checks (agy, OpenCode, Amp, the stand-in launch) leave
// some helpers unused on macOS.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

//! A device launches Codex and grok in remote mode with a login the proxy
//! host holds (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent sees;
//! Verification 5 and 7, decisions Q20, Q21, Q26 and Q27), and agy with a
//! Google login the proxy serves and refreshes (§ Google OAuth logins (agy),
//! decision Q32), and OpenCode with a held ChatGPT login (decision Q39) and
//! with an OpenCode Zen key (`specs/Remote-LLM-Proxy-Coverage.md` G5).
//!
//! Topology (as `remote_llm_proxy_e2e.rs`, decision Q16): separate processes
//! on separate `127.0.0.1` ports.
//!
//! - **Server:** the real `ah-rest-server` in-process (`RestHarness`); it
//!   issues the device token and reports the proxy's CA fingerprint.
//! - **Proxy:** the real `llm-api-proxy serve-remote` with the server's
//!   introspection verifier and a temporary credential registry on a host
//!   whose vault device id is [`THIS_DEVICE`]; its Codex ChatGPT and grok
//!   OIDC logins carry holder records naming that device.
//! - **Device:** the real `ah agent start` (remote mode from `[llm-proxy]`),
//!   which finds the real `llm-api-proxy` for its relay.
//!
//! # Mocks
//!
//! - **Rotating provider** (llm-api-proxy's `support/rotating_provider.rs`):
//!   a loopback HTTPS server the proxy routes `chatgpt.com`,
//!   `cli-chat-proxy.grok.com`, `api.x.ai`, `auth.openai.com` and
//!   `auth.x.ai` to. Refresh-token rotation with reuse detection, short
//!   access-token lifetimes, forced `401`s, and a minimal Responses SSE
//!   answer so a real agent completes its turn. It records every grant and
//!   every model request; the assertions are taken there, outside the code
//!   under test. Justification: a test must never present a token to a real
//!   provider, and the real ones cannot be driven to a `401` on demand.
//! - **Stand-in agent** (the launch-path test): a script pinned through the
//!   production `AH_CODEX_BINARY` / `AH_GROK_BINARY` seams that copies what
//!   the agent would read (its configuration directory, its login) into a
//!   report, then runs `remote-proxy-probe-agent`, which records the
//!   environment and sends one model request through the relay.
//!   Justification: the properties under test are what the agent process
//!   was given.
//!
//! - **Google simulator** (the same `rotating_provider.rs`, Google style):
//!   `oauth2.googleapis.com`, `www.googleapis.com` and agy's Cloud Code
//!   hosts are routed to it. Cloud Code requests with a current access token
//!   are forwarded to the real `llm-api-proxy test-server` (agy's Cloud Code
//!   protocol, answering from a one-turn scenario). Justification: a test
//!   must never present a token to Google, whose token endpoint cannot be
//!   made to expire tokens on demand.
//! - **The relay's local-tunnel seam** (`_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS`)
//!   in the agy test: agy's feature catalog, telemetry and updater hosts are
//!   not intercepted and would be tunnelled to the internet; the relay
//!   refuses them instead (and still logs them).
//!
//! The real-binary test runs the real Codex CLI and the real grok CLI
//! (`AH_CODEX_BINARY` / `AH_GROK_BINARY`, else `PATH`; grok must be 1.0 or
//! newer) in place of the stand-in, and the real OpenCode
//! (`AH_OPENCODE_BINARY`, else `PATH`; 1.19 or newer). A missing binary skips
//! the test with a message naming it; `AH_TEST_REQUIRE_REAL_AGENTS=1` makes
//! that a failure. Their homes and configuration directories are temporary:
//! nothing reads or writes this host's real `~/.codex`, `~/.grok` or
//! `~/.local/share/opencode`. The OpenCode runs disable OpenCode's model
//! catalogue fetch, update check and LSP downloads, and use the relay's
//! local-tunnel seam, so they reach no real network.
//!
//! Every token here is a fake test value.

use ah_process_output::ReliableOutput;
#[path = "common/codex_acp_bridge.rs"]
mod codex_acp_bridge;
#[path = "../../llm-api-proxy/tests/support/cursor_provider.rs"]
mod cursor_provider;
#[path = "common/host_names.rs"]
mod host_names;
#[path = "common/private_tmux.rs"]
mod private_tmux;
#[path = "../../llm-api-proxy/tests/support/rotating_provider.rs"]
mod rotating_provider;
#[path = "../../llm-api-proxy/tests/support/remote_proxy.rs"]
mod support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use cursor_provider::CursorSim;
use host_names::{HostNames, sandbox_available_under};
use rotating_provider::{RotatingProviderSim, SIM_ANSWER_TEXT, Style};
use serde_json::{Value, json};
use support::TestLog;
use tokio::time::{sleep, timeout};

const PUBLIC_NAME: &str = "localhost";
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
const LAUNCH_DEADLINE: Duration = Duration::from_secs(300);
/// The vault device id of the simulated proxy host.
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
const PLACEHOLDER: &str = "ah-proxy-managed";
const HELD_CODEX: &str = "held-codex";
const HELD_GROK: &str = "held-grok";
/// The agy Google login the proxy host serves (not held: Google refresh
/// tokens do not rotate, decision Q32).
const AGY_GOOGLE: &str = "agy-google";
/// The Gemini CLI Google login the proxy host serves (not held: Google
/// refresh tokens do not rotate, decision Q48).
const GEMINI_GOOGLE: &str = "gemini-google";
/// A Gemini API key account (static; no custody).
const GEMINI_KEY_ACCOUNT: &str = "gemini-key";
/// The Gemini API key it stores (a fake test value the simulated Gemini API
/// accepts).
const GEMINI_KEY: &str = "fake-proxy-host-gemini-api-key-for-tests";
/// An OpenCode Zen key account (static; no custody).
const OPENCODE_ZEN: &str = "opencode-zen";
/// The Zen key it stores (a fake test value the simulated gateway accepts).
const ZEN_KEY: &str = "fake-opencode-zen-key-for-tests";
/// An OpenCode account that is an OpenAI API key (static; no custody), as
/// `ah credentials import opencode` stores OpenCode's `openai` API entry.
const OPENCODE_OPENAI_KEY_ACCOUNT: &str = "opencode-openai-key";
/// The OpenAI key it stores (a fake test value the simulated API accepts).
const OPENCODE_OPENAI_KEY: &str = "sk-fake-opencode-account-openai-key-for-tests";
/// An Amp API key account (static; no custody; G6).
const AMP_KEY_ACCOUNT: &str = "amp-key";
/// The Amp API key it stores (a fake test value the simulated Amp accepts).
const AMP_KEY: &str = "sgamp_user_fake_proxy_host_key_for_tests";
/// An Amp OAuth (WorkOS) login the proxy host holds (G6).
const HELD_AMP: &str = "held-amp";
/// Claude Code's claude.ai login the proxy host holds (G2, Q40).
const HELD_CLAUDE: &str = "held-claude";
/// An Anthropic API key account (static; no custody).
const CLAUDE_KEY_ACCOUNT: &str = "claude-key";
/// The Anthropic API key it stores (a fake test value the simulator accepts).
const CLAUDE_KEY: &str = "sk-ant-api03-fake-proxy-host-key-for-tests";
/// A minted setup token account (static; no custody).
const CLAUDE_SETUP_ACCOUNT: &str = "claude-setup-token";
/// The setup token it stores (a fake test value the simulator accepts).
const CLAUDE_SETUP_TOKEN: &str = "sk-ant-oat01-fake-proxy-host-setup-token-for-tests";
/// A Cursor user API key account (static; exchanged on the proxy host, Q45).
const CURSOR_KEY_ACCOUNT: &str = "cursor-key";
/// The Cursor API key it stores (a fake test value the simulated Cursor
/// accepts).
const CURSOR_KEY: &str = "key_fake_proxy_host_cursor_key_for_tests";
/// A Cursor login account (served without custody, Q46).
const CURSOR_LOGIN_ACCOUNT: &str = "cursor-login";
/// The refresh token the Cursor login stores (never presented).
const CURSOR_LOGIN_REFRESH: &str = "fake-cursor-login-refresh-token-for-tests";
/// Keys the operator exported on the device; a held-login launch removes
/// every one of them.
const OPERATOR_KEYS: &[(&str, &str)] = &[
    ("OPENAI_API_KEY", "sk-fake-operator-exported-openai-key"),
    ("CODEX_API_KEY", "sk-fake-operator-exported-codex-key"),
    ("XAI_API_KEY", "xai-fake-operator-exported-key"),
    (
        "GROK_CODE_XAI_API_KEY",
        "xai-fake-operator-exported-legacy-key",
    ),
];
/// Set to `1` to fail, rather than skip, when a real agent CLI is missing.
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

struct Server {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
    service_token: String,
}

impl Server {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let mut server = Self {
            harness,
            http: reqwest::Client::builder().no_proxy().build().expect("http"),
            owner_key,
            service_token: String::new(),
        };
        let (status, body) = server
            .call(
                reqwest::Method::POST,
                "/service-tokens",
                Some(json!({"name": "held-login-e2e-proxy"})),
            )
            .await;
        assert_eq!(status, 201, "mint service token: {body}");
        server.service_token = body["token"].as_str().expect("token").to_string();
        server
    }

    fn url(&self) -> String {
        self.harness.rest_url.clone()
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}/api/v1/llm-proxy{path}", self.url()))
            .header("authorization", format!("ApiKey {}", self.owner_key));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("server request");
        let status = response.status().as_u16();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Wait until the server reports the CA `sha256`; the last answer when
    /// it does not.
    async fn wait_for_registration(&self, sha256: &str) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let (status, body) = self.call(reqwest::Method::GET, "/registration", None).await;
            if status == 200 && body["sha256"] == sha256 {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("{status} {body}"));
            }
            sleep(Duration::from_millis(100)).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Proxy host
// ---------------------------------------------------------------------------

/// The vault of the simulated proxy host in `credentials_dir`: its device id
/// ([`THIS_DEVICE`], the holder of its held logins) and the vault identity
/// the registration's `vault_fingerprint` is the hash of (an enrolled vault
/// device always has one; a fake key).
fn write_proxy_host_vault(credentials_dir: &Path) {
    let vault = credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");
    std::fs::write(
        vault.join("umk.json"),
        json!({ "ed25519_public": "11".repeat(32) }).to_string(),
    )
    .expect("umk.json");
}

struct Proxy {
    child: Option<Child>,
    port: u16,
    /// The name the proxy's certificate carries and the device's URL names
    /// (`--public-name`).
    public_name: &'static str,
    work: PathBuf,
    credentials_dir: PathBuf,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Proxy {
    /// A proxy host whose registry holds a Codex ChatGPT and a grok OIDC
    /// login issued by `sim`, both held by this host, served through
    /// `serve-remote` routed to `sim`.
    async fn start(
        server: &Server,
        sim: &RotatingProviderSim,
        work: &Path,
        log: &mut TestLog,
    ) -> Self {
        Self::start_with(server, sim, None, None, work, log).await
    }

    /// [`Proxy::start`], with Cursor's API host routed to `cursor` and its
    /// accounts ([`CURSOR_KEY_ACCOUNT`], [`CURSOR_LOGIN_ACCOUNT`] with
    /// `cursor.1` as its access token) in the registry, when given, and the
    /// hosts and accounts of `keyed` (G9), when given.
    async fn start_with(
        server: &Server,
        sim: &RotatingProviderSim,
        cursor: Option<(&CursorSim, &str)>,
        keyed: Option<&KeyedProvider>,
        work: &Path,
        log: &mut TestLog,
    ) -> Self {
        Self::start_full(server, sim, cursor, keyed, PUBLIC_NAME, work, log).await
    }

    /// [`Proxy::start`], with the proxy known to the device as `public_name`.
    async fn start_named(
        server: &Server,
        sim: &RotatingProviderSim,
        public_name: &'static str,
        work: &Path,
        log: &mut TestLog,
    ) -> Self {
        Self::start_full(server, sim, None, None, public_name, work, log).await
    }

    /// [`Proxy::start_with`], with the proxy known to the device as
    /// `public_name`.
    async fn start_full(
        server: &Server,
        sim: &RotatingProviderSim,
        cursor: Option<(&CursorSim, &str)>,
        keyed: Option<&KeyedProvider>,
        public_name: &'static str,
        work: &Path,
        log: &mut TestLog,
    ) -> Self {
        let credentials_dir = work.join("proxy-host-credentials");
        write_proxy_host_vault(&credentials_dir);
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_dir.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load registry");
        for (agent, name, login) in [
            (
                ah_credentials::AgentSoftware::Codex,
                HELD_CODEX,
                sim.new_login(Style::Codex).codex_auth_json(),
            ),
            (
                ah_credentials::AgentSoftware::Grok,
                HELD_GROK,
                sim.new_login(Style::Grok).grok_auth_json(),
            ),
            (
                ah_credentials::AgentSoftware::AntiGravity,
                AGY_GOOGLE,
                sim.new_login(Style::Google).agy_stored_token(),
            ),
            // As `ah credentials import gemini` stores Gemini CLI's login
            // (its OAuth client is recorded by the Gemini test).
            (
                ah_credentials::AgentSoftware::Gemini,
                GEMINI_GOOGLE,
                sim.new_login(Style::Google).gemini_stored_login(),
            ),
            // As `GEMINI_API_KEY=… ah credentials add gemini` stores a key.
            (
                ah_credentials::AgentSoftware::Gemini,
                GEMINI_KEY_ACCOUNT,
                json!({ "GEMINI_API_KEY": GEMINI_KEY }),
            ),
            // As `ah credentials import opencode` stores a Zen key.
            (
                ah_credentials::AgentSoftware::Opencode,
                OPENCODE_ZEN,
                json!({ "opencode": { "type": "api", "key": ZEN_KEY } }),
            ),
            // As `ah credentials add amp` stores an API key.
            (
                ah_credentials::AgentSoftware::Amp,
                AMP_KEY_ACCOUNT,
                json!({
                    "auth_mode": "api-key",
                    "server_url": "https://ampcode.com/",
                    "api_key": AMP_KEY,
                }),
            ),
            // As `ah credentials import amp` stores an OAuth login on the
            // proxy host (held below).
            (
                ah_credentials::AgentSoftware::Amp,
                HELD_AMP,
                sim.new_login(Style::Amp).amp_stored_login(),
            ),
            // As `ah credentials import opencode` stores OpenCode's `openai`
            // API-key entry (Q106 as amended: the session names the key's
            // provider).
            (
                ah_credentials::AgentSoftware::Opencode,
                OPENCODE_OPENAI_KEY_ACCOUNT,
                json!({ "openai": { "type": "api", "key": OPENCODE_OPENAI_KEY } }),
            ),
            // As `ah credentials import claude` stores Claude Code's
            // claude.ai login on the proxy host (held below).
            (
                ah_credentials::AgentSoftware::Claude,
                HELD_CLAUDE,
                sim.new_login(Style::Claude).claude_credentials_json(),
            ),
            (
                ah_credentials::AgentSoftware::Claude,
                CLAUDE_KEY_ACCOUNT,
                json!({ "ANTHROPIC_API_KEY": CLAUDE_KEY }),
            ),
            // As `ah credentials mint claude` stores a setup token.
            (
                ah_credentials::AgentSoftware::Claude,
                CLAUDE_SETUP_ACCOUNT,
                json!({ "CLAUDE_CODE_OAUTH_TOKEN": CLAUDE_SETUP_TOKEN }),
            ),
        ] {
            let account = ah_credentials::Account::new(name.to_string(), agent);
            registry.add_account(account.clone()).await.expect("add account");
            registry.save().await.expect("save registry");
            ah_credentials::storage::write_account_credentials(
                &config, &account, &login, None, None,
            )
            .await
            .expect("write account credentials");
        }
        sim.add_gateway_key(ZEN_KEY);
        sim.add_openai_key(OPENCODE_OPENAI_KEY);
        sim.add_gemini_key(GEMINI_KEY);
        sim.add_amp_key(AMP_KEY);
        sim.add_claude_key(CLAUDE_KEY);
        sim.add_claude_key(CLAUDE_SETUP_TOKEN);
        let mut stored = ah_credentials::storage::load_registry(&config).await.expect("registry");
        for entry in &mut stored.accounts {
            entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
            if entry.agent == ah_credentials::AgentSoftware::Opencode
                || [
                    AMP_KEY_ACCOUNT,
                    CLAUDE_KEY_ACCOUNT,
                    CLAUDE_SETUP_ACCOUNT,
                    GEMINI_KEY_ACCOUNT,
                ]
                .contains(&entry.name.as_str())
            {
                entry.credential_kind = None;
            } else if entry.agent != ah_credentials::AgentSoftware::AntiGravity
                && entry.agent != ah_credentials::AgentSoftware::Gemini
            {
                entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
            }
        }
        ah_credentials::storage::save_registry(&config, &stored)
            .await
            .expect("save registry");

        // Cursor (decisions Q45, Q46): an API key as `CURSOR_API_KEY=… ah
        // credentials add cursor` stores it, and a login as `ah credentials
        // import cursor` stores the GUI's, recorded as rotating.
        let mut upstream_ca = sim.ca_path.clone();
        if let Some((_, login_token)) = cursor {
            // A fresh registry: the one above predates the holder records.
            let registry = ah_credentials::AccountRegistry::new(config.clone());
            registry.load().await.expect("load registry");
            for (name, payload, kind) in [
                (
                    CURSOR_KEY_ACCOUNT,
                    json!({ "CURSOR_API_KEY": CURSOR_KEY, "token_kind": "issued-token" }),
                    None,
                ),
                (
                    CURSOR_LOGIN_ACCOUNT,
                    json!({
                        "cursorAuth/accessToken": login_token,
                        "cursorAuth/refreshToken": CURSOR_LOGIN_REFRESH,
                    }),
                    Some(ah_credentials::CredentialKind::RotatingToken),
                ),
            ] {
                let mut account = ah_credentials::Account::new(
                    name.to_string(),
                    ah_credentials::AgentSoftware::CursorCli,
                );
                account.credential_kind = kind;
                registry.add_account(account.clone()).await.expect("add account");
                registry.save().await.expect("save registry");
                ah_credentials::storage::write_account_credentials(
                    &config, &account, &payload, None, None,
                )
                .await
                .expect("write account credentials");
            }
        }
        // G9: the keyed provider's accounts, as `ah credentials add
        // goose|qwen|copilot` stores them.
        if let Some(keyed) = keyed {
            let registry = ah_credentials::AccountRegistry::new(config.clone());
            registry.load().await.expect("load registry");
            for (agent, name, payload) in &keyed.accounts {
                let account = ah_credentials::Account::new(name.clone(), *agent);
                registry.add_account(account.clone()).await.expect("add account");
                registry.save().await.expect("save registry");
                ah_credentials::storage::write_account_credentials(
                    &config, &account, payload, None, None,
                )
                .await
                .expect("write account credentials");
            }
        }
        // One upstream CA file for every simulator.
        let extra_cas: Vec<&Path> = cursor
            .map(|(cursor, _)| cursor.ca_path.as_path())
            .into_iter()
            .chain(keyed.map(|keyed| keyed.sim.ca_path.as_path()))
            .collect();
        if !extra_cas.is_empty() {
            upstream_ca = work.join("upstream-cas.pem");
            let mut bundle = std::fs::read_to_string(&sim.ca_path).expect("provider CA");
            for ca in extra_cas {
                bundle.push('\n');
                bundle.push_str(&std::fs::read_to_string(ca).expect("simulator CA"));
            }
            std::fs::write(&upstream_ca, bundle).expect("upstream CA bundle");
        }
        let extra_routes: Vec<String> = cursor
            .map(|(cursor, _)| cursor.route_args())
            .unwrap_or_default()
            .into_iter()
            .chain(keyed.map(KeyedProvider::route_args).unwrap_or_default())
            .collect();
        Self::spawn(
            server,
            sim,
            credentials_dir,
            &upstream_ca,
            &extra_routes,
            public_name,
            work,
            log,
        )
        .await
    }

    /// Start `serve-remote` on the registry in `credentials_dir`, routed to
    /// `sim` (and `extra_routes`), trusting `upstream_ca` upstream, and wait
    /// until the server reports its CA.
    #[allow(clippy::too_many_arguments)]
    async fn spawn(
        server: &Server,
        sim: &RotatingProviderSim,
        credentials_dir: PathBuf,
        upstream_ca: &Path,
        extra_routes: &[String],
        public_name: &'static str,
        work: &Path,
        log: &mut TestLog,
    ) -> Self {
        let service_file = work.join("service-token");
        std::fs::write(&service_file, format!("{}\n", server.service_token)).expect("token file");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let stdout_path = work.join("proxy.stdout");
        let stderr_path = work.join("proxy.stderr");
        let mut command = Command::new(ah_test_paths::require_executable("llm-api-proxy"));
        command
            .arg("serve-remote")
            // The key stays in ca-key.pem (debug builds only): a test never
            // touches the login Keychain or the Secret Service (RLP-AREQ3).
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args(["--listen", "127.0.0.1:0"])
            .args(["--public-name", public_name])
            .arg("--state-dir")
            .arg(work.join("proxy-state"))
            .arg("--token-verifier")
            .arg(format!("server:{}", server.url()))
            .arg("--server-service-token-file")
            .arg(&service_file)
            .args(["--token-cache-ttl", "0", "--ca-watch-interval", "1"])
            .arg("--credentials-dir")
            .arg(&credentials_dir)
            .arg("--upstream-ca-cert")
            .arg(upstream_ca);
        // OpenCode's gateway, and `api.openai.com`, which an OpenCode request
        // the ChatGPT plugin does not rewrite would reach: both stay on the
        // simulator, never the internet.
        let openai = format!("api.openai.com=https://localhost:{}", sim.addr.port());
        for route in sim
            .route_args()
            .into_iter()
            .chain(sim.google_route_args())
            .chain(sim.gemini_route_args())
            .chain(sim.gateway_route_args())
            .chain(sim.amp_route_args())
            .chain(sim.claude_route_args())
            .chain([openai])
            .chain(extra_routes.iter().cloned())
        {
            command.args(["--route", &route]);
        }
        let child = command
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path).expect("stdout"))
            .stderr(std::fs::File::create(&stderr_path).expect("stderr"))
            .spawn()
            .expect("spawn serve-remote");
        let mut proxy = Self {
            child: Some(child),
            port: 0,
            public_name,
            work: work.to_path_buf(),
            credentials_dir,
            stdout_path,
            stderr_path,
        };
        const MARKER: &str = "serve-remote listening on ";
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        let sha = loop {
            let stdout = std::fs::read_to_string(&proxy.stdout_path).unwrap_or_default();
            if let Some(line) = stdout.lines().find(|line| line.contains(MARKER)) {
                let rest = &line[line.find(MARKER).expect("marker") + MARKER.len()..];
                let mut parts = rest.split_whitespace();
                let addr: std::net::SocketAddr =
                    parts.next().and_then(|addr| addr.parse().ok()).expect("proxy addr");
                proxy.port = addr.port();
                break parts
                    .next()
                    .and_then(|field| field.strip_prefix("ca_sha256="))
                    .expect("ca_sha256")
                    .to_string();
            }
            if tokio::time::Instant::now() >= deadline {
                log.fail(format!("serve-remote did not start: {}", proxy.output()));
            }
            sleep(Duration::from_millis(50)).await;
        };
        if let Err(last) = server.wait_for_registration(&sha).await {
            log.fail(format!(
                "the server reports CA {sha}; last answer {last}; proxy output:\n{}",
                proxy.output()
            ));
        }
        proxy
    }

    fn url(&self) -> String {
        format!("https://{}:{}", self.public_name, self.port)
    }

    fn output(&self) -> String {
        format!(
            "{}\n{}",
            std::fs::read_to_string(&self.stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
        )
    }

    /// Every capture-session log line (`requests.jsonl`) of this proxy.
    fn capture_log(&self) -> Vec<Value> {
        files_under(&[&self.work.join("proxy-state").join("capture-sessions")])
            .into_iter()
            .filter(|path| path.file_name().is_some_and(|name| name == "requests.jsonl"))
            .flat_map(|path| {
                std::fs::read_to_string(path)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Record `client` as account `name`'s Google OAuth client in the proxy
    /// host's store (what `ah credentials import agy` / `import gemini` does;
    /// the proxy re-reads the registry per connection, so it applies without
    /// a restart).
    async fn record_google_oauth_client(
        &self,
        name: &str,
        client: &ah_credentials::google_login::GoogleOauthClient,
    ) {
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(self.credentials_dir.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
        let account = registry
            .accounts
            .into_iter()
            .find(|account| account.name == name)
            .expect("account");
        let mut payload =
            ah_credentials::storage::read_account_credentials(&config, &account, None)
                .await
                .expect("key file");
        client.record_into(&mut payload);
        ah_credentials::storage::write_account_credentials(&config, &account, &payload, None, None)
            .await
            .expect("record oauth client");
    }

    /// The held login `name` as the proxy host stores it now.
    async fn stored_login(&self, name: &str) -> Value {
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(self.credentials_dir.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
        let account = registry
            .accounts
            .into_iter()
            .find(|account| account.name == name)
            .expect("held account");
        ah_credentials::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("key file")
    }
}

// ---------------------------------------------------------------------------
// Device
// ---------------------------------------------------------------------------

struct Device {
    dir: tempfile::TempDir,
    ah_home: PathBuf,
    home: PathBuf,
    work: PathBuf,
    state: PathBuf,
    relay_out: PathBuf,
}

impl Device {
    fn new(server: &Server, proxy: &Proxy) -> Self {
        let dir = tempfile::tempdir().expect("device dir");
        let root = dir.path().to_path_buf();
        let device = Self {
            ah_home: root.join("ah-home"),
            home: root.join("home"),
            work: root.join("work"),
            state: root.join("state"),
            relay_out: root.join("relay-out"),
            dir,
        };
        for path in [&device.ah_home, &device.home, &device.work, &device.state] {
            std::fs::create_dir_all(path).expect("device dir");
        }
        let key_file = root.join("server.apikey");
        std::fs::write(&key_file, &server.owner_key).expect("key file");
        std::fs::write(
            device.ah_home.join("config.toml"),
            format!(
                "[servers.home]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\n\
                 enabled = true\n\n[enrollment]\nstate-dir = \"{}\"\n\n[llm-proxy]\nurl = \"{}\"\n\
                 server = \"home\"\n",
                server.url(),
                key_file.display(),
                root.join("enrollment-state").display(),
                proxy.url()
            ),
        )
        .expect("config");
        for git in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=e2e@localhost",
                "-c",
                "user.name=E2E",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let status =
                Command::new("git").args(git).current_dir(&device.work).status().expect("git");
            assert!(status.success(), "git {git:?}");
        }
        device
    }
}

/// What one launch did, observed from outside `ah`.
struct Launch {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Run `ah agent start --agent <agent> --account <account>` on `device` with
/// `binary` as the agent (`AH_CODEX_BINARY` / `AH_GROK_BINARY`).
async fn launch(
    device: &Device,
    agent: &str,
    account: &str,
    binary: &Path,
    run: &str,
    extra_env: &[(&str, &str)],
    log: &mut TestLog,
) -> Launch {
    launch_with_agent_args(device, agent, account, binary, run, extra_env, &[], log).await
}

/// [`launch`], handing `agent_args` to the agent CLI: with any, through the
/// direct launcher (`ah <agent> --no-sandbox --fs-snapshots disable … --
/// <agent_args>`, as `ai --ah-lite` passes them), which takes no
/// `--session-id`.
#[allow(clippy::too_many_arguments)]
async fn launch_with_agent_args(
    device: &Device,
    agent: &str,
    account: &str,
    binary: &Path,
    run: &str,
    extra_env: &[(&str, &str)],
    agent_args: &[&str],
    log: &mut TestLog,
) -> Launch {
    launch_as(
        device, agent, account, binary, run, extra_env, agent_args, None, log,
    )
    .await
}

/// [`launch_with_agent_args`]; with `sandboxed_under`, through the direct
/// launcher with its default Linux namespace sandbox (`ah <agent>` without
/// `--no-sandbox`), `ah` running under that private name service.
///
/// With `agent` `"acp"` the launch is the ACP client
/// (`ah agent start --agent acp`) bridged to `binary` run with `agent_args`
/// (`--acp-agent-cmd "<binary> <agent_args>"`, decision Q96).
#[allow(clippy::too_many_arguments)]
async fn launch_as(
    device: &Device,
    agent: &str,
    account: &str,
    binary: &Path,
    run: &str,
    extra_env: &[(&str, &str)],
    agent_args: &[&str],
    sandboxed_under: Option<&HostNames>,
    log: &mut TestLog,
) -> Launch {
    launch_with(
        device,
        agent,
        account,
        binary,
        run,
        extra_env,
        agent_args,
        sandboxed_under,
        LaunchOptions::default(),
        log,
    )
    .await
}

/// How [`launch_with`] departs from the usual test launch.
struct LaunchOptions {
    /// Pass the test's fixed `--model` for agents that get one (OpenCode,
    /// agy, Copilot CLI). Off, the launch chooses the model itself.
    test_model: bool,
    /// The provider keys the operator has exported ([`OPERATOR_KEYS`]).
    operator_keys: &'static [(&'static str, &'static str)],
    /// Launch as `ai --ah-lite` does: the direct launcher with
    /// `--home-isolation host`, the caller's HOME being the device's scratch
    /// one (`_AH_TEST_HOME`). For the ACP client, `ah agent start` with
    /// `--home-isolation host`.
    host_home: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            test_model: true,
            operator_keys: OPERATOR_KEYS,
            host_home: false,
        }
    }
}

/// [`launch_as`] with `options`.
#[allow(clippy::too_many_arguments)]
async fn launch_with(
    device: &Device,
    agent: &str,
    account: &str,
    binary: &Path,
    run: &str,
    extra_env: &[(&str, &str)],
    agent_args: &[&str],
    sandboxed_under: Option<&HostNames>,
    options: LaunchOptions,
    log: &mut TestLog,
) -> Launch {
    let ah = Path::new(env!("CARGO_BIN_EXE_ah"));
    let mut command = match sandboxed_under {
        Some(names) => names.command(ah),
        None => tokio::process::Command::new(ah),
    };
    // Free the launch from the test runner's own session and credentials.
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = [
            "AH_",
            "_AH_",
            "ANTHROPIC_",
            "CLAUDE",
            "XDG_",
            "OPENAI_",
            "CODEX_",
            "GROK_",
            "XAI_",
            "OPENCODE_",
            "AMP_",
            "CURSOR_",
            "AGENT_CLI_",
            "GEMINI_",
            "GOOGLE_",
            "GOOSE_",
            "QWEN_",
            "COPILOT_",
            "GH_",
            "GITHUB_",
            "DASHSCOPE_",
            "OPENROUTER_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY";
        // The test run's own isolation stays: the suite identity binds the
        // daemon this launch starts to the run (it ends with the run, and the
        // suite guard sees it), and `AH_MANAGED_CONFIG` keeps the host's
        // managed configuration, which declares the production server, out
        // of it. Without them, test daemons of this file signed in to the
        // production hub and outlived their run (issues/2026-12-03-test-
        // daemons-signed-in-to-the-production-hub-through-the-hosts-managed-
        // config-security.org).
        let test_run_isolation = name.starts_with("AH_TEST_SUITE_")
            || ["AH_TEST_HARNESS", "AH_MANAGED_CONFIG"].contains(&name);
        if ambient
            && !test_run_isolation
            && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name)
        {
            command.env_remove(name);
        }
    }
    let acp = agent == "acp";
    // The ACP client runs `binary` itself, from its bridged command.
    let binary_var = match agent {
        "acp" => None,
        "codex" => Some("AH_CODEX_BINARY"),
        "agy" => Some("AH_AGY_BINARY"),
        "gemini" => Some("AH_GEMINI_BINARY"),
        "opencode" => Some("AH_OPENCODE_BINARY"),
        "amp" => Some("AH_AMP_BINARY"),
        "claude" => Some("AH_CLAUDE_BINARY"),
        "cursor-cli" => Some("AH_CURSOR_BINARY"),
        "goose" => Some("AH_GOOSE_BINARY"),
        "qwen" => Some("AH_QWEN_BINARY"),
        "copilot" => Some("AH_COPILOT_BINARY"),
        _ => Some("AH_GROK_BINARY"),
    };
    // Agent arguments go after `--` to the agent CLI, except the ACP
    // client's, which are its bridged command's.
    let passes_agent_args = !acp && !agent_args.is_empty();
    if acp {
        let bridge = shell_words::join(
            std::iter::once(binary.to_string_lossy().into_owned())
                .chain(agent_args.iter().map(|arg| arg.to_string())),
        );
        // Unsandboxed, as `ah agent start` was by default before Sandbox
        // Profiles SBP-M3 made the `local` profile its default.
        command.args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            &bridge,
        ]);
        if options.host_home {
            command.args(["--home-isolation", "host"]);
        }
    } else if sandboxed_under.is_some() {
        // The default launch: `ah <agent>` sandboxes by default on Linux.
        command.arg(agent).args(["--fs-snapshots", "disable"]);
    } else if options.host_home {
        // `ai --ah-lite`: the direct launcher on the caller's own HOME, which
        // is the device's scratch HOME (`_AH_TEST_HOME`, below), never the
        // real one of the user running the tests.
        command.arg(agent).args([
            "--no-sandbox",
            "--fs-snapshots",
            "disable",
            "--home-isolation",
            "host",
        ]);
    } else if agent_args.is_empty() {
        command.args(["agent", "start", "--no-sandbox", "--agent", agent]);
    } else {
        // Never `--home-isolation host`: that runs the agent in the real
        // home of the user running the tests, not in the device's `HOME`.
        command.arg(agent).args(["--no-sandbox", "--fs-snapshots", "disable"]);
    }
    command
        .args([
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--cwd",
        ])
        .arg(&device.work)
        // An empty account leaves the capture session unnamed: the proxy
        // selects its account, and may switch it.
        .args(if account.is_empty() {
            Vec::new()
        } else {
            vec!["--account", account]
        })
        // agy selects its model from the Cloud Code catalog; the test
        // server lists its deterministic fixture model.
        .args(match (agent, account) {
            _ if !options.test_model => &[][..],
            ("agy", _) => &["--model", "agent-harbor-test"][..],
            // OpenCode on a held ChatGPT login runs an `openai/` model (its
            // ChatGPT plugin rewrites the request to chatgpt.com); on a Zen
            // key an `opencode/` one (the gateway's Responses endpoint).
            // An unnamed session of the credential-shim checks runs on held
            // ChatGPT logins too.
            ("opencode", HELD_CODEX | "") => &["--model", "openai/gpt-5.5"][..],
            ("opencode", _) => &["--model", "opencode/gpt-5.5"][..],
            // Copilot CLI picks its model from the simulated `/models` (G9).
            ("copilot", _) => &["--model", KEYED_MODEL][..],
            _ => &[][..],
        })
        // Only `ah agent start` takes `--session-id` and `--prompt`; the
        // direct launcher takes the prompt as its positional argument.
        .args(
            if sandboxed_under.is_none() && !passes_agent_args && (acp || !options.host_home) {
                vec![
                    "--session-id".to_string(),
                    format!("ses-held-login-{run}"),
                    "--prompt".to_string(),
                ]
            } else {
                Vec::new()
            },
        )
        .arg("Reply with one short sentence.")
        .args(if passes_agent_args {
            &["--"][..]
        } else {
            &[][..]
        })
        .args(if passes_agent_args {
            agent_args
        } else {
            &[][..]
        })
        .current_dir(&device.work)
        .env("HOME", &device.home)
        .env("XDG_CONFIG_HOME", device.home.join(".config"))
        .env("XDG_DATA_HOME", device.home.join(".local/share"))
        .env("XDG_CACHE_HOME", device.home.join(".cache"))
        .env("XDG_STATE_HOME", &device.state)
        .env("AH_HOME", &device.ah_home)
        .env(
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy"),
        )
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &device.relay_out)
        .env("AH_LOG_LEVEL", "info")
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The agy launch adapter reads `AH_ANTIGRAVITY_BINARY` (`AH_AGY_BINARY`
    // names agy for its OAuth client only); without it the launch would run
    // whatever agy is on `PATH` instead of the binary under test.
    // No session bus address for the agent; agy runs file-only anyway,
    // because the launch makes its keyring-unavailable markers fresh, so this
    // host's keyring is never read. A sandboxed launch keeps it for `ah`
    // alone: the sandbox asks the user's systemd for its delegated cgroup
    // scope over the bus, and its environment allowlist does not pass the
    // address on to the agent.
    if let Some(binary_var) = binary_var {
        command.env(binary_var, binary);
    }
    if sandboxed_under.is_none() {
        command.env_remove("DBUS_SESSION_BUS_ADDRESS");
    }
    if agent == "agy" {
        command.env("AH_ANTIGRAVITY_BINARY", binary);
    }
    for (name, value) in options.operator_keys {
        command.env(name, value);
    }
    if options.host_home {
        command.env("_AH_TEST_HOME", &device.home);
    }
    for (name, value) in extra_env {
        command.env(name, value);
    }
    let child = command.spawn().expect("spawn ah agent start");
    let output = timeout(LAUNCH_DEADLINE, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("ah agent start did not finish (log {})", log.path.display()))
        .expect("wait for ah");
    let launch = Launch {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    log.line(format!(
        "launch {run} ({agent}): {}\nstdout:\n{}\nstderr:\n{}",
        launch.status, launch.stdout, launch.stderr
    ));
    launch
}

/// Every regular file under `dirs` (symbolic links are not followed).
fn files_under(dirs: &[&Path]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}

/// The placeholder login directories anywhere on `device` (symbolic links
/// are not followed): the session-scoped configuration directories
/// (`held-login-*`) and Claude Code's secure-storage directories
/// (`claude-login-*`, one per placeholder shape, decision Q43).
fn placeholder_homes(device: &Device) -> Vec<PathBuf> {
    placeholder_dirs(device, &["held-login-", CLAUDE_SECURE_STORAGE_PREFIX])
}

/// Prefix of Claude Code's secure-storage directories on the device
/// (`held_placeholder::CLAUDE_SECURE_STORAGE_DIR_PREFIX`).
const CLAUDE_SECURE_STORAGE_PREFIX: &str = "claude-login-";

/// The directories named with one of `prefixes` anywhere on `device`.
fn placeholder_dirs(device: &Device, prefixes: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![device.dir.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if prefixes.iter().any(|prefix| name.starts_with(prefix)) {
                found.push(entry.path());
            } else {
                stack.push(entry.path());
            }
        }
    }
    found
}

/// Fail if the device relay tunnelled any connection of the real agent to
/// its target directly (a host the remote proxy does not intercept), which
/// would reach the real internet: the real-binary checks must be hermetic.
/// The relay names every such tunnel in its log
/// (`llm_api_proxy::remote::relay`, "tunnelling locally").
fn assert_nothing_tunnelled_locally(log: &mut TestLog, launched: &Launch) {
    let tunnelled: Vec<&str> = launched
        .stdout
        .lines()
        .chain(launched.stderr.lines())
        .filter(|line| line.contains("tunnelling locally"))
        .collect();
    log.check(
        tunnelled.is_empty(),
        format!("the agent reached no host outside the simulated provider: {tunnelled:?}"),
    );
}

/// Fail if any token the simulator issued appears in any file under `dirs`
/// (symbolic links included: their targets are read too) or in `extra`.
fn assert_no_issued_token_on_device(
    log: &mut TestLog,
    sim: &RotatingProviderSim,
    dirs: &[&Path],
    extra: &str,
) {
    let issued = sim.issued_tokens();
    log.check(
        !issued.is_empty(),
        "the simulator issued tokens to look for",
    );
    let mut scanned = 0;
    let mut stack: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
    let mut seen = std::collections::HashSet::new();
    while let Some(path) = stack.pop() {
        let Ok(canonical) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        if canonical.is_dir() {
            for entry in std::fs::read_dir(&canonical).into_iter().flatten().flatten() {
                stack.push(entry.path());
            }
            continue;
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            continue;
        };
        scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        if let Some(token) = issued.iter().find(|token| text.contains(token.as_str())) {
            let _ = token;
            log.fail(format!(
                "a token the provider issued is on the device in {}",
                canonical.display()
            ));
        }
    }
    log.check(scanned > 0, format!("scanned {scanned} device files"));
    log.check(
        !issued.iter().any(|token| extra.contains(token.as_str())),
        "no issued token in the agent's environment, argv or output",
    );
}

// ---------------------------------------------------------------------------
// Verification 5 (device side): the launch path
// ---------------------------------------------------------------------------

/// Write the stand-in for `agent` (`codex` or `grok`): it reports its
/// configuration directory and login, then runs the probe agent, which
/// records its environment and sends one model request through the relay.
fn stand_in_agent(dir: &Path, agent: &str) -> (PathBuf, PathBuf) {
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let report = dir.join(format!("{agent}-probe-report.json"));
    let (version, home_var, host, path) = match agent {
        "codex" => (
            "codex-cli 0.162.1",
            "CODEX_HOME",
            "chatgpt.com",
            "/backend-api/codex/responses",
        ),
        _ => (
            "grok 1.0.52 (stand-in)",
            "GROK_HOME",
            "cli-chat-proxy.grok.com",
            "/v1/responses",
        ),
    };
    let script = dir.join(format!("{agent}-stand-in"));
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version|-V) echo '{version}'; exit 0 ;; esac\n\
             home=\"${home_var}\"\n\
             echo \"$home\" > {dir}/{agent}-config-dir.txt\n\
             cp \"$home/auth.json\" {dir}/{agent}-login.json 2>/dev/null\n\
             ls -la \"$home\" > {dir}/{agent}-config-dir-listing.txt 2>&1\n\
             exec {probe} --report {report} --host {host} --path {path} \
             --api-key-env AH_STAND_IN_NO_KEY --api-key-header authorization -- \"$@\"\n",
            dir = shell_words::quote(&dir.to_string_lossy()),
            probe = shell_words::quote(&probe.to_string_lossy()),
            report = shell_words::quote(&report.to_string_lossy()),
        ),
    )
    .expect("stand-in agent");
    (script, report)
}

/// Spec § What the device's agent sees: a remote-mode launch whose capture
/// session selects a held login writes the placeholder login in the agent's
/// own format into a session-scoped configuration directory (never the
/// persistent AH-managed home), points the agent at it, removes every
/// credential variable the operator exported, and leaves no real refresh or
/// access token anywhere on the device. The agent's request is presented
/// upstream with the proxy-held access token.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_held_login_launch_writes_the_placeholder_and_scrubs_credentials() {
    let mut log = TestLog::new("e2e_held_login_launch_writes_the_placeholder");
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;

    for (agent, account, home_var, login_key) in [
        ("codex", HELD_CODEX, "CODEX_HOME", None),
        (
            "grok",
            HELD_GROK,
            "GROK_HOME",
            Some(format!(
                "https://auth.x.ai::{}",
                rotating_provider::GROK_CLIENT_ID
            )),
        ),
    ] {
        let device = Device::new(&server, &proxy);
        let probe_dir = device.dir.path().join("probe");
        std::fs::create_dir_all(&probe_dir).expect("probe dir");
        let (stand_in, report_path) = stand_in_agent(&probe_dir, agent);
        let read_report = || -> Value {
            std::fs::read_to_string(&report_path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or(Value::Null)
        };

        // A first launch shows the agent's isolated session HOME (the
        // device's persistent AH-managed home for the agent).
        let first = launch(
            &device,
            agent,
            account,
            &stand_in,
            &format!("{agent}-1"),
            &[],
            &mut log,
        )
        .await;
        log.check(
            first.status.success(),
            format!("the first {agent} launch succeeded: {}", first.stderr),
        );
        let session_home = PathBuf::from(read_report()["env"]["HOME"].as_str().unwrap_or_default());
        log.check(
            session_home.starts_with(device.dir.path()),
            format!("{agent}: the agent's HOME is the device's managed home {session_home:?}"),
        );
        // The agent's own configuration directory there holds a login of the
        // device's own non-remote launches and its settings: the login is
        // neither used nor changed, the settings are.
        let managed = session_home.join(format!(".{agent}"));
        std::fs::create_dir_all(&managed).expect("managed configuration directory");
        let own_login = json!({ "device_own_login_marker": true }).to_string();
        std::fs::write(managed.join("auth.json"), &own_login).expect("own login");
        std::fs::write(managed.join("ah-test-settings.toml"), "marker = true\n").expect("settings");
        let inferences_before = sim.inferences().len();

        let launched = launch(
            &device,
            agent,
            account,
            &stand_in,
            &format!("{agent}-2"),
            &[],
            &mut log,
        )
        .await;
        let report = read_report();
        log.line(format!("{agent} probe request: {}", report["request"]));
        log.check(
            launched.status.success(),
            format!("the {agent} launch succeeded: {}", launched.stderr),
        );
        log.check(
            report["request"]["status"] == 200,
            format!("{agent}: the agent's request was served through the proxy"),
        );

        // The agent was pointed at a session-scoped directory...
        let env = &report["env"];
        let config_dir = PathBuf::from(env[home_var].as_str().unwrap_or_default());
        log.check(
            config_dir
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("held-login-"))
                && config_dir.starts_with(session_home.join(".agent-harbor/held-login")),
            format!("{agent}: {home_var} is a session-scoped directory {config_dir:?}"),
        );
        log.check(
            !config_dir.starts_with(&managed),
            format!("{agent}: the directory is not the agent's persistent configuration directory"),
        );
        log.check(
            std::fs::read_link(config_dir.join("ah-test-settings.toml")).ok()
                == Some(managed.join("ah-test-settings.toml")),
            format!("{agent}: the agent's settings are linked from its own directory"),
        );
        let login: Value = std::fs::read(config_dir.join("auth.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        // ...holding the placeholder in the agent's own format.
        let entry = match &login_key {
            None => login["tokens"].clone(),
            Some(key) => login[key].clone(),
        };
        log.check(
            entry["refresh_token"] == PLACEHOLDER,
            format!("{agent}: the login's refresh token is the placeholder: {login}"),
        );
        log.check(
            ah_credentials::held_placeholder::is_placeholder_login(
                if agent == "codex" {
                    ah_credentials::AgentSoftware::Codex
                } else {
                    ah_credentials::AgentSoftware::Grok
                },
                &login,
            ),
            format!("{agent}: the login is placeholder material"),
        );
        if agent == "codex" {
            log.check(
                login["auth_mode"] == "chatgpt"
                    && login["OPENAI_API_KEY"].is_null()
                    && login["tokens"]["account_id"] == rotating_provider::CHATGPT_ACCOUNT_ID,
                "codex: a ChatGPT-mode login carrying the held login's account id",
            );
        } else {
            log.check(
                entry["auth_mode"] == "oidc"
                    && entry["oidc_issuer"] == "https://auth.x.ai"
                    && entry["user_id"] == PLACEHOLDER
                    && entry.get("principal_id").is_none()
                    && entry.get("email").is_none(),
                "grok: one OIDC entry with a placeholder user id and no personal fields",
            );
        }
        // G3: grok trusts the proxy's CA through its own extra-CA variable,
        // which the launch points at the verified CA (on macOS as here).
        if agent == "grok" {
            let bundle = PathBuf::from(env["GROK_EXTRA_CA_BUNDLE"].as_str().unwrap_or_default());
            log.check(
                bundle.ends_with("verified-proxy-ca.pem")
                    && std::fs::read_to_string(&bundle)
                        .is_ok_and(|pem| pem.contains("BEGIN CERTIFICATE")),
                format!("grok: GROK_EXTRA_CA_BUNDLE is the verified proxy CA ({bundle:?})"),
            );
        }
        // Every credential variable was removed rather than set.
        for name in ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS {
            log.check(
                env.get(*name).is_none(),
                format!("{agent}: {name} is not in the agent's environment"),
            );
        }
        // The device's own login is untouched.
        log.check(
            std::fs::read_to_string(managed.join("auth.json")).ok().as_deref()
                == Some(own_login.as_str()),
            format!("{agent}: the managed home's own login is unchanged"),
        );
        // Upstream, the request carried the proxy-held access token.
        let served: Vec<_> = sim.inferences().into_iter().skip(inferences_before).collect();
        log.check(
            served.iter().any(|record| record.status == 200 && record.generation.is_some()),
            format!("{agent}: the simulated provider saw the held access token"),
        );
        // No real token anywhere on the device: the configuration directory
        // (and the files its links lead to), the relay directory, the home,
        // `AH_HOME`, and the agent's environment and argv.
        assert_no_issued_token_on_device(
            &mut log,
            &sim,
            &[
                &device.relay_out,
                &device.home,
                &device.ah_home,
                &device.state,
                &probe_dir,
            ],
            &format!("{}\n{}\n{}", report, launched.stdout, launched.stderr),
        );
    }
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "the provider never saw the placeholder",
    );
}

/// `AH_CODEX_DISABLE_WEBSOCKETS=1` on a held Codex login puts Codex on the
/// HTTP-only ChatGPT provider, bound to the placeholder login
/// (issues/2026-11-14-ah-codex-cannot-name-a-fleet-codex-account-and-ah-codex-disable-websockets-does-nothing-for-a-held-login.org).
///
/// The adapter prepares the launch before the placeholder exists, so it binds
/// the provider to whatever login the prepared configuration directory holds:
/// none (Codex stays on the built-in provider, whose Responses transport is a
/// WebSocket whatever `--disable` says), or, as here, the device's own,
/// whose token the provider would carry instead of the placeholder's.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_codex_without_websockets_on_a_held_login_runs_the_http_provider_on_the_placeholder() {
    let mut log = TestLog::new("e2e_codex_without_websockets_on_a_held_login");
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let probe_dir = device.dir.path().join("probe");
    std::fs::create_dir_all(&probe_dir).expect("probe dir");
    let (stand_in, report_path) = stand_in_agent(&probe_dir, "codex");
    let read_report = || -> Value {
        std::fs::read_to_string(&report_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null)
    };
    let no_websockets = [("AH_CODEX_DISABLE_WEBSOCKETS", "1")];

    // A first launch, on an empty managed `~/.codex`: there is no login to
    // bind at preparation.
    let first = launch(
        &device,
        "codex",
        HELD_CODEX,
        &stand_in,
        "codex-1",
        &no_websockets,
        &mut log,
    )
    .await;
    log.check(
        first.status.success(),
        format!("the first launch succeeded: {}", first.stderr),
    );
    let first_report = read_report();
    check_http_provider_on_placeholder(&mut log, &first_report, "no login of its own");
    let session_home = PathBuf::from(first_report["env"]["HOME"].as_str().unwrap_or_default());

    // A second launch, the managed `~/.codex` holding a ChatGPT login of the
    // device's own.
    let managed = session_home.join(".codex");
    std::fs::create_dir_all(&managed).expect("managed configuration directory");
    let own_login = json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "access_token": "device-own-access-token",
            "id_token": "device-own-id-token",
            "refresh_token": "device-own-refresh-token",
            "account_id": "device-own-account",
        },
    });
    std::fs::write(managed.join("auth.json"), own_login.to_string()).expect("own login");
    let second = launch(
        &device,
        "codex",
        HELD_CODEX,
        &stand_in,
        "codex-2",
        &no_websockets,
        &mut log,
    )
    .await;
    log.check(
        second.status.success(),
        format!("the second launch succeeded: {}", second.stderr),
    );
    let second_report = read_report();
    check_http_provider_on_placeholder(&mut log, &second_report, "a device-own login");
    log.check(
        !second_report.to_string().contains("device-own-"),
        "the device's own login reaches neither the agent's arguments nor its environment",
    );
}

/// The checks of [`e2e_codex_without_websockets_on_a_held_login_runs_the_http_provider_on_the_placeholder`]
/// on one stand-in Codex `report`, whose managed home held `case`.
#[cfg(target_os = "linux")]
fn check_http_provider_on_placeholder(log: &mut TestLog, report: &Value, case: &str) {
    let args: Vec<&str> = report["agent_args"]
        .as_array()
        .map(|args| args.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    log.line(format!("{case}: codex arguments {args:?}"));
    log.check(
        args.windows(2).any(|pair| pair == ["--disable", "responses_websockets"]),
        format!("{case}: the WebSocket transport is disabled"),
    );
    log.check(
        args.windows(2)
            .any(|pair| pair == ["-c", "model_provider=\"agent_harbor_openai_http\""]),
        format!("{case}: Codex runs on the HTTP-only provider"),
    );
    log.check(
        args.iter()
            .filter(|arg| arg.starts_with("model_providers.agent_harbor_openai_http="))
            .count()
            == 1,
        format!("{case}: the provider is defined once"),
    );
    let env = &report["env"];
    let config_dir = PathBuf::from(env["CODEX_HOME"].as_str().unwrap_or_default());
    let login: Value = std::fs::read(config_dir.join("auth.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    log.check(
        ah_credentials::held_placeholder::is_placeholder_login(
            ah_credentials::AgentSoftware::Codex,
            &login,
        ),
        format!("{case}: CODEX_HOME holds the placeholder login"),
    );
    log.check(
        login["tokens"]["access_token"].is_string()
            && env["AH_CODEX_OPENAI_ACCESS_TOKEN"] == login["tokens"]["access_token"],
        format!("{case}: the provider's bearer token is the placeholder's access token"),
    );
    log.check(
        env["AH_CODEX_CHATGPT_ACCOUNT_ID"] == login["tokens"]["account_id"],
        format!("{case}: the provider's ChatGPT-Account-ID is the held login's"),
    );
}

// ---------------------------------------------------------------------------
// Verification 7: the real Codex and grok CLIs
// ---------------------------------------------------------------------------

/// The real agent CLI for `agent`: `override_var` when set, else `name` on
/// `PATH`; with its `--version` output. `None` (with the reason) when it is
/// absent or does not run.
fn real_agent(override_var: &str, name: &str) -> Result<(PathBuf, String), String> {
    let path = match std::env::var_os(override_var).filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => which::which(name)
            .map_err(|_| format!("`{name}` is not on PATH and {override_var} is unset"))?,
    };
    // The version probe runs the real agent too: with a cleared environment
    // and a temporary HOME, so it can read no login or configuration of the
    // operator's (`~/.claude.json`, `~/.codex`, ...) and has no route to a
    // provider credential.
    let home = tempfile::tempdir().map_err(|error| format!("version probe HOME: {error}"))?;
    let output = Command::new(&path)
        .arg("--version")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("XDG_DATA_HOME", home.path().join(".local/share"))
        .env("XDG_CACHE_HOME", home.path().join(".cache"))
        .env("XDG_STATE_HOME", home.path().join(".local/state"))
        .env("DISABLE_AUTOUPDATER", "1")
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|error| format!("{} does not run: {error}", path.display()))?;
    let version = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .trim()
    .to_string();
    Ok((path, version))
}

/// The major version in a `--version` line (`grok 1.0.52 (…)` → 1).
fn major_version(version: &str) -> Option<u64> {
    version.split_whitespace().find_map(|word| {
        word.split('.')
            .next()
            .and_then(|major| major.parse().ok())
            .filter(|_| word.contains('.'))
    })
}

/// Skip (or, with [`REQUIRE_REAL_AGENTS_ENV`], fail) for a missing agent.
fn missing_agent(reason: &str) -> bool {
    let test = ci_skip_tracker::current_test_name();
    println!("SKIPPED {test}: {reason}. Set {REQUIRE_REAL_AGENTS_ENV}=1 to make this a failure.");
    assert!(
        std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() != Ok("1"),
        "{REQUIRE_REAL_AGENTS_ENV}=1 but {reason}"
    );
    ci_skip_tracker::record_skipped_test(&test, reason);
    true
}

/// An inference's token generation as the simulator records it
/// (`InferenceRecord::generation`): the access token's generation within its
/// family and the family's newest generation when the request arrived.
type TokenGeneration = Option<(usize, usize)>;

/// The model requests (`POST .../responses`) the simulator received from
/// index `from` on, as `(status, generation)`.
fn model_requests(sim: &RotatingProviderSim, from: usize) -> Vec<(u16, TokenGeneration)> {
    sim.inferences()
        .into_iter()
        .skip(from)
        .filter(|record| record.method == "POST" && record.path.ends_with("/responses"))
        .map(|record| (record.status, record.generation))
        .collect()
}

/// The capture-log entries for `host` logged after `since` (the logs of
/// several capture sessions are read in no particular order), as
/// `(method, path, status)`, in time order.
fn auth_host_requests(
    proxy: &Proxy,
    host: &str,
    since: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, String, u64)> {
    let at = |entry: &Value| {
        entry["at"]
            .as_str()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.with_timezone(&chrono::Utc))
    };
    let mut entries: Vec<Value> = proxy
        .capture_log()
        .into_iter()
        .filter(|entry| entry["host"] == host && at(entry).is_some_and(|at| at > since))
        .collect();
    entries.sort_by_key(|entry| at(entry));
    entries
        .into_iter()
        .map(|entry| {
            (
                entry["method"].as_str().unwrap_or_default().to_string(),
                entry["path"].as_str().unwrap_or_default().to_string(),
                entry["status"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

/// Log the simulator's and the proxy's records of a launch.
fn log_records(log: &mut TestLog, sim: &RotatingProviderSim, proxy: &Proxy) {
    log.line(format!(
        "inferences: {:?}",
        sim.inferences()
            .iter()
            .map(|record| format!(
                "{} {} {} {:?}",
                record.method, record.path, record.status, record.generation
            ))
            .collect::<Vec<_>>()
    ));
    log.line(format!(
        "grants: {:?}",
        sim.grants().iter().map(|grant| grant.outcome).collect::<Vec<_>>()
    ));
    log.line(format!(
        "capture log: {:?}",
        proxy
            .capture_log()
            .iter()
            .map(|entry| format!(
                "{} {}{} {}",
                entry["method"], entry["host"], entry["path"], entry["status"]
            ))
            .collect::<Vec<_>>()
    ));
}

/// The placeholder login a launch on `device` left in its session-scoped
/// configuration directory (the one directory not in `before`).
fn launched_placeholder_login(device: &Device, before: &[PathBuf], log: &mut TestLog) -> Value {
    let new: Vec<PathBuf> = placeholder_homes(device)
        .into_iter()
        .filter(|dir| !before.contains(dir))
        .collect();
    log.check(
        new.len() == 1,
        format!("the launch made one session-scoped configuration directory: {new:?}"),
    );
    std::fs::read(new[0].join("auth.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

/// Spec § Verification 7, Codex: the real Codex CLI, launched in remote mode
/// with the held ChatGPT login, starts from the placeholder in ChatGPT mode
/// (its model requests reach the simulated `chatgpt.com/backend-api/codex`,
/// after its workspace routing discovery found the held login's account),
/// and completes its turns across proxy-side refreshes (access tokens fall
/// due every second).
///
/// 1. Two forced `401`s: Codex's `UnauthorizedRecovery` reloads `auth.json`
///    and retries (the proxy refreshed after the first `401`), then sends its
///    own refresh grant with the placeholder, which the proxy answers without
///    forwarding, and its retry is served. With the one-year placeholder it
///    never refreshes otherwise.
/// 2. A placeholder that expires within Codex's five-minute window: Codex
///    refreshes it before its first request; the proxy answers, and Codex
///    stores the one-year answer and keeps its login.
///
/// The simulated token endpoint never sees the placeholder, and no token the
/// provider issued reaches the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider() {
    real_codex_runs_on_a_held_login().await;
}

/// G3 on macOS: the same run of the real Codex CLI. The test's proxy CA is a
/// fresh CA the macOS trust settings have never seen, so a completed turn
/// shows that Codex trusts it per process (`CODEX_CA_CERTIFICATE`, which
/// Codex adds to the native roots it reads with `rustls-native-certs`).
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_macos_real_codex_cli_runs_on_a_held_login_trusting_the_proxy_ca_per_process() {
    real_codex_runs_on_a_held_login().await;
}

/// The body of [`e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`] (and of its macOS counterpart).
async fn real_codex_runs_on_a_held_login() {
    let (codex, version) = match real_agent("AH_CODEX_BINARY", "codex") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real Codex CLI is unavailable: {reason}"));
            return;
        }
    };
    let mut log = TestLog::new("e2e_real_codex_cli_runs_on_a_held_login");
    log.line(format!("codex: {} ({version})", codex.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(1)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    // Codex's built-in metrics exporter posts to `ab.chatgpt.com`, a host the
    // remote proxy does not intercept, so the relay would tunnel it to the
    // real internet. The test must not depend on (or reach) the internet:
    // analytics is turned off in the agent's own configuration directory of
    // the device's managed home, which the session-scoped directory links
    // (`codex-rs/config/src/types.rs`: the `statsig` metrics exporter
    // "follows `analytics.enabled`").
    let managed_codex = device.ah_home.join("agents/codex/.codex");
    std::fs::create_dir_all(&managed_codex).expect("managed codex home");
    std::fs::write(
        managed_codex.join("config.toml"),
        "[analytics]\nenabled = false\n",
    )
    .expect("codex config");

    // --- 1. Two consecutive 401s.
    sim.force_401(Style::Codex);
    sim.force_401(Style::Codex);
    // The stored access token falls due, so the proxy also refreshes before
    // the first request.
    sleep(Duration::from_secs(2)).await;
    let launched = launch(
        &device,
        "codex",
        HELD_CODEX,
        &codex,
        "codex-401",
        &[],
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success(),
        format!("the real codex launch succeeded ({})", launched.status),
    );
    log.check(
        launched.stdout.contains(SIM_ANSWER_TEXT),
        "codex printed the simulated model's answer",
    );
    assert_nothing_tunnelled_locally(&mut log, &launched);
    let requests = model_requests(&sim, 0);
    log.check(
        sim.inferences()
            .iter()
            .any(|record| record.path.starts_with("/backend-api/codex/")),
        "codex ran in ChatGPT mode: its requests reached chatgpt.com/backend-api/codex",
    );
    log.check(
        requests.iter().filter(|(status, _)| *status == 401).count() == 2,
        "both forced 401s reached codex",
    );
    log.check(
        requests.last().is_some_and(|(status, generation)| {
            *status == 200 && generation.is_some_and(|(used, newest)| used == newest)
        }),
        format!("codex's final request carried the proxy's current access token: {requests:?}"),
    );
    let grants = sim.grants();
    log.check(
        grants.iter().filter(|grant| grant.outcome == "rotated").count() >= 3,
        "the proxy refreshed the held login several times (when due and after each 401)",
    );
    log.check(
        grants
            .iter()
            .all(|grant| grant.presented != PLACEHOLDER && grant.outcome == "rotated"),
        "no grant carried the placeholder, and none was refused or reused",
    );
    let refreshes = auth_host_requests(&proxy, "auth.openai.com", chrono::DateTime::UNIX_EPOCH);
    log.check(
        refreshes == vec![("POST".to_string(), "/oauth/token".to_string(), 200)],
        format!(
            "codex sent exactly one refresh grant (after the second 401) and the proxy answered \
             it: {refreshes:?}"
        ),
    );
    log.check(
        proxy.output().contains("answered a device agent's placeholder refresh"),
        "the proxy log records the placeholder refresh it answered",
    );
    let login = launched_placeholder_login(&device, &[], &mut log);
    log.check(
        login["tokens"]["refresh_token"] == PLACEHOLDER
            && login["auth_mode"] == "chatgpt"
            && ah_credentials::held_placeholder::is_placeholder_token(
                login["tokens"]["access_token"].as_str().unwrap_or_default(),
            ),
        format!("codex kept its placeholder login: {login}"),
    );

    // --- 2. A placeholder inside Codex's refresh window.
    let homes_before = placeholder_homes(&device);
    let since = chrono::Utc::now();
    let grants_before = sim.grants().len();
    let launched = launch(
        &device,
        "codex",
        HELD_CODEX,
        &codex,
        "codex-near-expiry",
        &[("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "120")],
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(SIM_ANSWER_TEXT),
        format!(
            "codex with a near-expiry placeholder completed its turn ({})",
            launched.status
        ),
    );
    assert_nothing_tunnelled_locally(&mut log, &launched);
    let refreshes = auth_host_requests(&proxy, "auth.openai.com", since);
    log.check(
        refreshes == vec![("POST".to_string(), "/oauth/token".to_string(), 200)],
        format!(
            "codex refreshed its near-expiry placeholder once, through the proxy: {refreshes:?}"
        ),
    );
    log.check(
        sim.grants()
            .iter()
            .skip(grants_before)
            .all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder grant never reached the simulated provider",
    );
    let login = launched_placeholder_login(&device, &homes_before, &mut log);
    let access = login["tokens"]["access_token"].as_str().unwrap_or_default();
    log.check(
        login["tokens"]["refresh_token"] == PLACEHOLDER
            && ah_credentials::held_placeholder::is_placeholder_token(access)
            && ah_credentials::held::jwt_exp(access)
                .is_some_and(|exp| exp > chrono::Utc::now() + chrono::Duration::days(300)),
        format!("codex stored the proxy's one-year placeholder answer and kept its login: {login}"),
    );

    let stored = proxy.stored_login(HELD_CODEX).await;
    log.check(
        stored["tokens"]["refresh_token"].as_str() != Some(PLACEHOLDER),
        "the proxy host's held login was never replaced by the placeholder",
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// Spec § Verification 7, grok: the real grok CLI (1.0 or newer), launched
/// in remote mode with the held OIDC login, starts from the placeholder and
/// completes its turns across proxy-side refreshes.
///
/// 1. Three forced upstream `401`s: grok recovers by re-reading its login and
///    retrying; the proxy refreshed after each `401`, so a retry is served
///    with the new token. With the one-year placeholder grok sends nothing
///    to `auth.x.ai` at all: it never refreshes proactively, and its `401`
///    recovery adopts the unchanged on-disk token instead of refreshing.
/// 2. A placeholder inside grok's 300-second early-invalidation window: grok
///    refreshes it (OpenID discovery and the form-encoded placeholder grant,
///    both answered by the proxy), stores the one-year answer and does not
///    clear its login.
///
/// This settles Q27: grok needs a `user_id` in the entry (a placeholder
/// value suffices) and no principal fields.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider() {
    real_grok_runs_on_a_held_login().await;
}

/// G3 on macOS: the same run of the real grok CLI. The CA is not in the
/// macOS trust settings, so a completed turn shows that grok trusts it per
/// process (its own `xai-grok-extra-ca` loader adds `GROK_EXTRA_CA_BUNDLE` /
/// `SSL_CERT_FILE` to its HTTP client, whatever the platform verifier).
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_macos_real_grok_cli_runs_on_a_held_login_trusting_the_proxy_ca_per_process() {
    real_grok_runs_on_a_held_login().await;
}

/// The body of [`e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`] (and of its macOS counterpart).
async fn real_grok_runs_on_a_held_login() {
    let (grok, version) = match real_agent("AH_GROK_BINARY", "grok") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real grok CLI is unavailable: {reason}"));
            return;
        }
    };
    if major_version(&version).is_none_or(|major| major < 1) {
        missing_agent(&format!(
            "the grok CLI at {} is {version:?}; the held-login design was read from grok 1.0.52 \
             (set AH_GROK_BINARY to a grok 1.x)",
            grok.display()
        ));
        return;
    }
    let mut log = TestLog::new("e2e_real_grok_cli_runs_on_a_held_login");
    log.line(format!("grok: {} ({version})", grok.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(1)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);

    // --- 1. Forced 401s with the one-year placeholder.
    for _ in 0..3 {
        sim.force_401(Style::Grok);
    }
    sleep(Duration::from_secs(2)).await;
    let launched = launch(&device, "grok", HELD_GROK, &grok, "grok-401", &[], &mut log).await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success(),
        format!("the real grok launch succeeded ({})", launched.status),
    );
    log.check(
        launched.stdout.contains(SIM_ANSWER_TEXT),
        "grok printed the simulated model's answer",
    );
    assert_nothing_tunnelled_locally(&mut log, &launched);
    let requests = model_requests(&sim, 0);
    log.check(
        requests.iter().filter(|(status, _)| *status == 401).count() == 3,
        format!("the forced 401s reached grok: {requests:?}"),
    );
    log.check(
        requests.last().is_some_and(|(status, generation)| {
            *status == 200 && generation.is_some_and(|(used, newest)| used == newest)
        }),
        "grok's final request carried the proxy's current access token",
    );
    let grants = sim.grants();
    log.check(
        grants.len() >= 3 && grants.iter().all(|grant| grant.outcome == "rotated"),
        "the proxy refreshed the held login after each 401, with no refusal or reuse",
    );
    let auth_requests = auth_host_requests(&proxy, "auth.x.ai", chrono::DateTime::UNIX_EPOCH);
    log.check(
        auth_requests.is_empty(),
        format!(
            "with the one-year placeholder grok never contacted auth.x.ai, not even to recover \
             from the 401s: {auth_requests:?}"
        ),
    );
    let key = format!("https://auth.x.ai::{}", rotating_provider::GROK_CLIENT_ID);
    let login = launched_placeholder_login(&device, &[], &mut log);
    log.check(
        login[&key]["refresh_token"] == PLACEHOLDER,
        format!("grok kept its placeholder login: {login}"),
    );

    // --- 2. A placeholder inside grok's early-invalidation window.
    let homes_before = placeholder_homes(&device);
    let since = chrono::Utc::now();
    let grants_before = sim.grants().len();
    let launched = launch(
        &device,
        "grok",
        HELD_GROK,
        &grok,
        "grok-near-expiry",
        &[("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "120")],
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(SIM_ANSWER_TEXT),
        format!(
            "grok with a near-expiry placeholder completed its turn ({})",
            launched.status
        ),
    );
    assert_nothing_tunnelled_locally(&mut log, &launched);
    let auth_requests = auth_host_requests(&proxy, "auth.x.ai", since);
    let grants_answered: Vec<_> =
        auth_requests.iter().filter(|(method, _, _)| method == "POST").collect();
    log.check(
        grants_answered.len() == 1 && grants_answered[0].2 == 200,
        format!("grok refreshed its near-expiry placeholder once, answered by the proxy: {auth_requests:?}"),
    );
    log.check(
        auth_requests.iter().all(|(_, _, status)| *status == 200),
        "every request grok sent to auth.x.ai (discovery included) was answered",
    );
    log.check(
        sim.grants()
            .iter()
            .skip(grants_before)
            .all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder grant never reached the simulated provider",
    );
    let login = launched_placeholder_login(&device, &homes_before, &mut log);
    let entry = &login[&key];
    log.check(
        entry["refresh_token"] == PLACEHOLDER
            && entry["expires_at"]
                .as_str()
                .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                .is_some_and(|expires| {
                    expires.with_timezone(&chrono::Utc)
                        > chrono::Utc::now() + chrono::Duration::days(300)
                }),
        format!("grok stored the proxy's one-year answer and did not clear its login: {login}"),
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// Decision Q96 (gap G10 of `specs/Remote-LLM-Proxy-Coverage.md`): the real
/// grok CLI behind the ACP client (`ah agent start --agent acp
/// --acp-agent-cmd "<grok> agent stdio"`) in remote mode is served as grok:
/// the launch's capture session is grok's, so the proxy host serves it its
/// held SuperGrok login, and grok, the ACP client's child, starts from the
/// placeholder login in a session-scoped `GROK_HOME` it inherits from the
/// relay. Its turn completes on the simulated xAI API with the proxy's
/// current access token; grok never contacts `auth.x.ai`, nothing is
/// tunnelled around the proxy, and no token the provider issued reaches the
/// device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_grok_behind_the_acp_client_runs_on_a_held_login() {
    let (grok, version) = match real_agent("AH_GROK_BINARY", "grok") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real grok CLI is unavailable: {reason}"));
            return;
        }
    };
    if major_version(&version).is_none_or(|major| major < 1) {
        missing_agent(&format!(
            "the grok CLI at {} is {version:?}; its ACP mode (`grok agent stdio`) was read from \
             grok 1.0.52 (set AH_GROK_BINARY to a grok 1.x)",
            grok.display()
        ));
        return;
    }
    let mut log = TestLog::new("e2e_real_grok_behind_the_acp_client_runs_on_a_held_login");
    log.line(format!("grok: {} ({version})", grok.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);

    let launched = launch_as(
        &device,
        "acp",
        HELD_GROK,
        &grok,
        "grok-acp",
        &[],
        &["agent", "stdio"],
        None,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success(),
        format!(
            "the ACP client bridged to the real grok succeeded ({})",
            launched.status
        ),
    );
    log.check(
        launched.stdout.contains(SIM_ANSWER_TEXT),
        "the ACP client printed the simulated model's answer, which grok relayed",
    );
    assert_nothing_tunnelled_locally(&mut log, &launched);
    let requests = model_requests(&sim, 0);
    log.check(
        requests.last().is_some_and(|(status, generation)| {
            *status == 200 && generation.is_some_and(|(used, newest)| used == newest)
        }),
        format!("grok's model request carried the proxy's current access token: {requests:?}"),
    );
    let auth_requests = auth_host_requests(&proxy, "auth.x.ai", chrono::DateTime::UNIX_EPOCH);
    log.check(
        auth_requests.is_empty(),
        format!("with the one-year placeholder grok never contacted auth.x.ai: {auth_requests:?}"),
    );
    let key = format!("https://auth.x.ai::{}", rotating_provider::GROK_CLIENT_ID);
    let login = launched_placeholder_login(&device, &[], &mut log);
    log.check(
        login[&key]["refresh_token"] == PLACEHOLDER,
        format!("grok ran on its placeholder login: {login}"),
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

// ---------------------------------------------------------------------------
// Decision Q32: agy's Google login, with the real agy
// ---------------------------------------------------------------------------

/// The text the Cloud Code test server answers agy's turn with.
const AGY_ANSWER_TEXT: &str = "simulated agy answer through the remote proxy";

/// The `llm-api-proxy test-server` process answering agy's Cloud Code
/// protocol from a one-turn scenario.
struct CloudCodeBackend {
    child: Child,
    port: u16,
}

impl Drop for CloudCodeBackend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl CloudCodeBackend {
    async fn start(work: &Path, log: &mut TestLog) -> Self {
        // Two identical answers: agy 1.4.5 first asks for a conversation
        // title (a side request the scenario engine does not classify), which
        // consumes one; the turn itself gets the other.
        Self::start_for(work, log, "agy", AGY_ANSWER_TEXT, 2).await
    }

    /// The test server for `agent_type`, answering its first `answers`
    /// model turns with `text`.
    async fn start_for(
        work: &Path,
        log: &mut TestLog,
        agent_type: &str,
        text: &str,
        answers: usize,
    ) -> Self {
        let scenario = work.join(format!("{agent_type}-scenario.yaml"));
        let answer = format!("  - llmResponse:\n      - assistant:\n          - [0, '{text}']\n");
        std::fs::write(
            &scenario,
            format!(
                "name: {agent_type}_remote_proxy\ntimeline:\n{}",
                answer.repeat(answers)
            ),
        )
        .expect("scenario");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let output = work.join(format!("{agent_type}-backend.log"));
        let child = Command::new(ah_test_paths::require_executable("llm-api-proxy"))
            .args(["test-server", "--host", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .args(["--agent-type", agent_type, "--scenario-file"])
            .arg(&scenario)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&output).expect("backend log"))
            .stderr(Stdio::from(
                std::fs::OpenOptions::new().append(true).open(&output).expect("backend log"),
            ))
            .spawn()
            .expect("spawn test-server");
        let http = reqwest::Client::builder().no_proxy().build().expect("http");
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            if http
                .get(format!("http://127.0.0.1:{port}/health"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                log.fail(format!(
                    "the Cloud Code test server did not start: {}",
                    std::fs::read_to_string(&output).unwrap_or_default()
                ));
            }
            sleep(Duration::from_millis(100)).await;
        }
        Self { child, port }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// The `(major, minor)` of a `--version` line (`1.4.5` → `(1, 4)`).
fn major_minor(version: &str) -> Option<(u64, u64)> {
    version.split_whitespace().find_map(|word| {
        let mut parts = word.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        Some((major, minor))
    })
}

/// The hosts the relay tunnelled (or, with the test seam, refused to tunnel)
/// from the device directly during `launched`, from its log.
fn locally_tunnelled_hosts(launched: &Launch) -> Vec<String> {
    launched
        .stdout
        .lines()
        .chain(launched.stderr.lines())
        .filter(|line| line.contains("tunnelling locally"))
        .map(strip_ansi)
        .filter_map(|line| {
            line.split("target_host=").nth(1).map(|rest| {
                rest.split_whitespace().next().unwrap_or_default().trim_matches('"').to_string()
            })
        })
        .collect()
}

/// `line` without ANSI SGR sequences (the relay's log is coloured).
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The agy placeholder `StoredToken` a launch on `device` left in its
/// session-scoped home (the one directory not in `before`).
fn launched_agy_placeholder(device: &Device, before: &[PathBuf], log: &mut TestLog) -> Value {
    let new: Vec<PathBuf> = placeholder_homes(device)
        .into_iter()
        .filter(|dir| !before.contains(dir))
        .collect();
    log.check(
        new.len() == 1,
        format!("the launch made one session-scoped home: {new:?}"),
    );
    std::fs::read(new[0].join(".gemini/antigravity-cli/antigravity-oauth-token"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

/// A stand-in agy (`AH_AGY_BINARY`) that looks for its login where agy
/// does: `$HOME/.gemini/<last --app_data_dir, else antigravity-cli>/
/// antigravity-oauth-token` (observed with agy 1.2.3 to 1.4.7, decision
/// Q58). It records the path it read in `<dir>/agy-login-path.txt`; with the
/// placeholder there it copies it to `<dir>/agy-login.json` and succeeds,
/// otherwise it starts agy's browser sign-in (prints agy's prompt) and fails.
fn agy_login_stand_in(dir: &Path) -> PathBuf {
    let script = dir.join("agy-stand-in");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 'agy 1.4.7 (stand-in)'; exit 0 ;; esac\n\
             app_data_dir=antigravity-cli\nnext=\n\
             for arg in \"$@\"; do\n\
             \x20 if [ -n \"$next\" ]; then app_data_dir=\"$arg\"; next=; continue; fi\n\
             \x20 case \"$arg\" in\n\
             \x20   --app_data_dir=*|-app_data_dir=*) app_data_dir=\"${{arg#*=}}\" ;;\n\
             \x20   --app_data_dir|-app_data_dir) next=1 ;;\n\
             \x20 esac\n\
             done\n\
             login=\"$HOME/.gemini/$app_data_dir/antigravity-oauth-token\"\n\
             printf '%s\\n' \"$login\" > {dir}/agy-login-path.txt\n\
             if grep -q '\"refresh_token\": *\"{PLACEHOLDER}\"' \"$login\" 2>/dev/null; then\n\
             \x20 cp \"$login\" {dir}/agy-login.json\n\
             \x20 echo 'stand-in agy: signed in'\n\
             \x20 exit 0\n\
             fi\n\
             echo 'Authentication required. Please visit the URL to log in:' >&2\n\
             echo '  https://accounts.google.com/o/oauth2/auth?stand-in=1' >&2\n\
             exit 1\n",
            dir = shell_words::quote(&dir.to_string_lossy()),
        ),
    )
    .expect("stand-in agy");
    script
}

/// One remote-mode launch of the [`agy_login_stand_in`] on `device` with
/// `agent_args`: it must succeed without a browser sign-in, having read the
/// placeholder from `expected_dir` (relative to `HOME`) of the session home
/// the launch made, which is returned.
async fn stand_in_agy_launch(
    device: &Device,
    probe_dir: &Path,
    stand_in: &Path,
    run: &str,
    agent_args: &[&str],
    expected_dir: &str,
    log: &mut TestLog,
) -> PathBuf {
    let before = placeholder_homes(device);
    let _ = std::fs::remove_file(probe_dir.join("agy-login-path.txt"));
    let _ = std::fs::remove_file(probe_dir.join("agy-login.json"));
    let launched = launch_with_agent_args(
        device,
        "agy",
        AGY_GOOGLE,
        stand_in,
        run,
        &[("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")],
        agent_args,
        log,
    )
    .await;
    log.check(
        !launched.stderr.contains("Authentication required"),
        format!("{run}: agy did not start a browser sign-in"),
    );
    log.check(
        launched.status.success(),
        format!("{run}: the launch succeeded: {}", launched.stderr),
    );
    let new: Vec<PathBuf> = placeholder_homes(device)
        .into_iter()
        .filter(|dir| !before.contains(dir))
        .collect();
    log.check(
        new.len() == 1,
        format!("{run}: the launch made one session home: {new:?}"),
    );
    let read = std::fs::read_to_string(probe_dir.join("agy-login-path.txt"))
        .map(|path| PathBuf::from(path.trim()))
        .unwrap_or_default();
    log.check(
        read == new[0].join(expected_dir).join("antigravity-oauth-token"),
        format!("{run}: agy read its login from the session home's {expected_dir}: {read:?}"),
    );
    let login: Value = std::fs::read(probe_dir.join("agy-login.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    log.check(
        ah_credentials::held_placeholder::is_placeholder_login(
            ah_credentials::AgentSoftware::AntiGravity,
            &login,
        ),
        format!("{run}: the login agy read is the placeholder: {login}"),
    );
    new[0].clone()
}

/// Decision Q58 (FC8): agy reads its login from the app data directory its
/// `--app_data_dir` names, so a remote-mode launch handing agy one
/// (`ah agy … -- --app_data_dir=antigravity`, as `ai --ah-lite` does) writes
/// the placeholder there: the launched agy finds it instead of starting a
/// browser sign-in, and never reads the device's own login in that
/// directory, which is left unchanged. A directory named out of agy's home
/// is refused before agy starts.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agy_placeholder_is_written_where_its_app_data_dir_reads_it() {
    let mut log = TestLog::new("e2e_agy_placeholder_app_data_dir");
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    // A fake OAuth client, so the proxy can refresh the login if it must.
    let client = ah_credentials::google_login::GoogleOauthClient {
        client_id: "ah-test-agy-client.apps.googleusercontent.com".to_string(),
        client_secret_candidates: vec![format!(
            "{}{}",
            concat!("GOCS", "PX-"),
            "fakeAgyClientSecretForTest01"
        )],
    };
    sim.set_google_client(&client.client_id, &client.client_secret_candidates);
    proxy.record_google_oauth_client(AGY_GOOGLE, &client).await;

    let own_login = json!({
        "auth_method": "consumer",
        "token": { "access_token": "device-own-access", "refresh_token": "device-own-refresh" },
    })
    .to_string();
    for (run, agent_args, expected_dir) in [
        (
            "named",
            &["--app_data_dir=antigravity"][..],
            ".gemini/antigravity",
        ),
        (
            "nested",
            &["--app_data_dir", "first", "-app_data_dir", "sub/dir"][..],
            ".gemini/sub/dir",
        ),
    ] {
        let device = Device::new(&server, &proxy);
        let probe_dir = device.dir.path().join("probe");
        std::fs::create_dir_all(&probe_dir).expect("probe dir");
        let stand_in = agy_login_stand_in(&probe_dir);
        let first = stand_in_agy_launch(
            &device,
            &probe_dir,
            &stand_in,
            &format!("{run}-1"),
            agent_args,
            expected_dir,
            &mut log,
        )
        .await;
        // The session home is `<managed home>/.agent-harbor/held-login/
        // held-login-<id>`: the device's own agy login goes in the managed
        // home's directory the arguments name, with its other data.
        let managed = first.ancestors().nth(3).map(Path::to_path_buf).unwrap_or_default();
        log.check(
            first.parent().and_then(Path::parent).and_then(Path::file_name)
                == Some(std::ffi::OsStr::new(".agent-harbor")),
            format!("{run}: the session home is in agy's managed home: {first:?}"),
        );
        let device_dir = managed.join(expected_dir);
        std::fs::create_dir_all(device_dir.join("conversations")).expect("own data dir");
        std::fs::write(device_dir.join("antigravity-oauth-token"), &own_login).expect("own login");
        let second = stand_in_agy_launch(
            &device,
            &probe_dir,
            &stand_in,
            &format!("{run}-2"),
            agent_args,
            expected_dir,
            &mut log,
        )
        .await;
        log.check(
            std::fs::read_to_string(device_dir.join("antigravity-oauth-token")).ok()
                == Some(own_login.clone()),
            format!("{run}: the device's own login in {expected_dir} is unchanged"),
        );
        let linked = std::fs::read_link(second.join(expected_dir).join("conversations")).ok();
        log.check(
            linked == Some(device_dir.join("conversations")),
            format!("{run}: the directory's other entries are the device's own: {linked:?}"),
        );
    }

    // Out of agy's home: refused before agy starts.
    let device = Device::new(&server, &proxy);
    let probe_dir = device.dir.path().join("probe");
    std::fs::create_dir_all(&probe_dir).expect("probe dir");
    let stand_in = agy_login_stand_in(&probe_dir);
    let launched = launch_with_agent_args(
        &device,
        "agy",
        AGY_GOOGLE,
        &stand_in,
        "outside",
        &[("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")],
        &["--app_data_dir=../../outside"],
        &mut log,
    )
    .await;
    log.check(
        !launched.status.success()
            && launched.stderr.contains("--app_data_dir ../../outside")
            && launched.stderr.contains("outside its home"),
        format!(
            "an app data directory out of agy's home is refused: {}",
            launched.stderr
        ),
    );
    log.check(
        !probe_dir.join("agy-login-path.txt").exists(),
        "agy was not started",
    );
}

/// Spec § Google OAuth logins (agy), Verification: the real agy (1.4 or
/// newer), launched in remote mode with the Google login the proxy host
/// serves, starts from the placeholder `StoredToken` in its session-scoped
/// home, passes its user-info eligibility check through the proxy, and
/// completes its turn against the simulated Cloud Code while the proxy
/// refreshes the Google access token on expiry (access tokens fall due every
/// few seconds). Its Cloud Code requests upstream carry the proxy's access
/// token, never the placeholder; the device holds no token Google issued.
///
/// A second launch with a placeholder that has already expired drives agy's
/// own refresh grant to `oauth2.googleapis.com`: the proxy answers it, the
/// simulated Google endpoint never sees the placeholder, and agy completes
/// its turn on the one-year answer.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google() {
    let (agy, version) = match real_agent("AH_AGY_BINARY", "agy") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real agy CLI is unavailable: {reason}"));
            return;
        }
    };
    if major_minor(&version).is_none_or(|version| version < (1, 4)) {
        missing_agent(&format!(
            "the agy CLI at {} is {version:?}; the Google-login design was observed with agy \
             1.4.5 (set AH_AGY_BINARY to an agy 1.4 or newer)",
            agy.display()
        ));
        return;
    }
    let mut log = TestLog::new("e2e_real_agy_runs_on_a_proxy_google_login");
    log.line(format!("agy: {} ({version})", agy.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(4)).await;
    let backend = CloudCodeBackend::start(work.path(), &mut log).await;
    sim.set_cloud_code_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let seam = [("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")];
    // Record agy's OAuth client with the login, as `ah credentials import
    // agy` does on a proxy store: the secret is scanned from the agy binary
    // under test, never hard-coded. The simulated Google endpoint accepts
    // exactly those candidates, so the proxy's refresh (trying each) is
    // served.
    let client = ah_agents::antigravity::agy_google_oauth_client_from_binary(&agy)
        .expect("the agy binary embeds a Google OAuth client secret");
    log.check(
        !client.client_secret_candidates.is_empty(),
        "extracted at least one OAuth client secret from the agy binary",
    );
    // The simulated endpoint accepts whatever was extracted, so the shape is
    // checked here: Google's installed-app secrets are 35 characters, and a
    // candidate run into a neighbouring Go string literal would be refused by
    // the real endpoint as `invalid_client`.
    log.check(
        client.client_secret_candidates.iter().all(|secret| {
            secret.len() == 35
                && secret.matches(concat!("GOCS", "PX-")).count() == 1
                && secret.starts_with(concat!("GOCS", "PX-"))
        }),
        format!(
            "every extracted candidate has the installed-app secret shape (lengths {:?})",
            client.client_secret_candidates.iter().map(String::len).collect::<Vec<_>>()
        ),
    );
    sim.set_google_client(&client.client_id, &client.client_secret_candidates);
    proxy.record_google_oauth_client(AGY_GOOGLE, &client).await;
    let google_requests = |from: usize| -> Vec<rotating_provider::InferenceRecord> {
        sim.inferences()
            .into_iter()
            .skip(from)
            .filter(|record| record.style == Style::Google)
            .collect()
    };
    // The hosts that carry the login (token endpoint, identity, Cloud Code):
    // the relay must forward them to the proxy, never tunnel them. Anything
    // else agy reaches (its feature catalog, telemetry, updater, browser
    // download hosts) is refused by the relay seam here.
    let login_host = |host: &str| {
        matches!(
            host,
            "oauth2.googleapis.com"
                | "www.googleapis.com"
                | "cloudcode-pa.googleapis.com"
                | "daily-cloudcode-pa.googleapis.com"
        )
    };

    // --- 1. The one-year placeholder, refreshes on the proxy host.
    // The stored access token falls due first, so the proxy refreshes it.
    sleep(Duration::from_secs(5)).await;
    let launched = launch(&device, "agy", AGY_GOOGLE, &agy, "agy", &seam, &mut log).await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(AGY_ANSWER_TEXT),
        format!(
            "the real agy completed its turn through the proxy ({})",
            launched.status
        ),
    );
    // The relay shares stdout with the agent, so it logs to stderr; on
    // stdout its lines landed inside agy's answer, mid-line.
    log.check(
        !launched.stdout.contains("llm_api_proxy::remote::relay"),
        "the relay's log stays out of the agent's stdout",
    );
    let requests = google_requests(0);
    log.check(
        requests
            .iter()
            .any(|record| record.path.starts_with("/v1internal:") && record.status == 200),
        "agy's Cloud Code requests reached the simulated Cloud Code",
    );
    log.check(
        requests
            .iter()
            .any(|record| record.path == "/oauth2/v2/userinfo" && record.status == 200),
        "agy's user-info eligibility check was served with the login's token",
    );
    log.check(
        requests.iter().all(|record| {
            !record.authorization.contains(PLACEHOLDER)
                && !record.authorization.contains("agent-harbor-llm-proxy-placeholder")
        }),
        "no request upstream carried the placeholder",
    );
    let grants: Vec<_> =
        sim.grants().into_iter().filter(|grant| grant.style == Style::Google).collect();
    log.check(
        !grants.is_empty() && grants.iter().all(|grant| grant.outcome == "refreshed"),
        format!(
            "the proxy refreshed the Google access token on expiry ({} grants)",
            grants.len()
        ),
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| login_host(host)),
        "no host that carries the login was tunnelled around the proxy",
    );
    let login = launched_agy_placeholder(&device, &[], &mut log);
    log.check(
        ah_credentials::held_placeholder::is_placeholder_login(
            ah_credentials::AgentSoftware::AntiGravity,
            &login,
        ),
        format!("agy ran with the placeholder StoredToken: {login}"),
    );

    // --- 2. An expired placeholder: agy's own refresh, answered by the proxy.
    // A fresh backend: the scenario's answers belong to one session.
    let second_work = work.path().join("second-backend");
    std::fs::create_dir_all(&second_work).expect("second backend dir");
    let backend = CloudCodeBackend::start(&second_work, &mut log).await;
    sim.set_cloud_code_backend(&backend.url());
    let homes_before = placeholder_homes(&device);
    let since = chrono::Utc::now();
    let grants_before = sim.grants().len();
    let launched = launch(
        &device,
        "agy",
        AGY_GOOGLE,
        &agy,
        "agy-expired",
        &[
            ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
            ("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "1"),
        ],
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(AGY_ANSWER_TEXT),
        format!(
            "agy with an expired placeholder completed its turn ({})",
            launched.status
        ),
    );
    let token_requests = auth_host_requests(&proxy, "oauth2.googleapis.com", since);
    log.check(
        !token_requests.is_empty()
            && token_requests
                .iter()
                .all(|(method, path, status)| method == "POST" && path == "/token" && *status == 200),
        format!("agy refreshed its placeholder at oauth2.googleapis.com, answered by the proxy: {token_requests:?}"),
    );
    log.check(
        sim.grants()
            .iter()
            .skip(grants_before)
            .all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder grant never reached the simulated Google token endpoint",
    );
    log.check(
        proxy.output().contains("answered a device agent's placeholder refresh"),
        "the proxy log records the answered refresh",
    );
    let login = launched_agy_placeholder(&device, &homes_before, &mut log);
    log.check(
        login["token"]["refresh_token"] == PLACEHOLDER,
        format!("agy kept the placeholder refresh token: {login}"),
    );

    // --- 3. Decision Q58 (FC8): agy handed `--app_data_dir=antigravity`
    // reads its login from `.gemini/antigravity`, where the launch writes the
    // placeholder too; it completes its turn instead of starting a browser
    // sign-in. The managed home's `antigravity` directory is one a device's
    // agy has used: settings and onboarding, no login file (the device's
    // login is in its keyring).
    let session_home = placeholder_homes(&device).into_iter().next().unwrap_or_default();
    let managed = session_home.ancestors().nth(3).map(Path::to_path_buf).unwrap_or_default();
    let named = managed.join(".gemini/antigravity");
    std::fs::create_dir_all(named.join("cache")).expect("named app data dir");
    for file in ["settings.json", "cache/onboarding.json"] {
        std::fs::copy(
            managed.join(".gemini/antigravity-cli").join(file),
            named.join(file),
        )
        .unwrap_or_else(|error| panic!("seed {file}: {error}"));
    }
    let third_work = work.path().join("third-backend");
    std::fs::create_dir_all(&third_work).expect("third backend dir");
    let backend = CloudCodeBackend::start(&third_work, &mut log).await;
    sim.set_cloud_code_backend(&backend.url());
    let homes_before = placeholder_homes(&device);
    let launched = launch_with_agent_args(
        &device,
        "agy",
        AGY_GOOGLE,
        &agy,
        "agy-app-data-dir",
        &seam,
        &["--app_data_dir=antigravity"],
        &mut log,
    )
    .await;
    log.check(
        !launched.stderr.contains("Authentication required"),
        "agy with --app_data_dir=antigravity did not start a browser sign-in",
    );
    log.check(
        launched.status.success() && launched.stdout.contains(AGY_ANSWER_TEXT),
        format!(
            "agy with --app_data_dir=antigravity completed its turn ({})",
            launched.status
        ),
    );
    let new: Vec<PathBuf> = placeholder_homes(&device)
        .into_iter()
        .filter(|dir| !homes_before.contains(dir))
        .collect();
    let login: Value = new
        .first()
        .and_then(|home| {
            std::fs::read(home.join(".gemini/antigravity/antigravity-oauth-token")).ok()
        })
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    log.check(
        login["token"]["refresh_token"] == PLACEHOLDER,
        format!("the named app data directory held the placeholder: {login}"),
    );
    log.check(
        !named.join("antigravity-oauth-token").exists(),
        "no login was written to the managed home's named directory",
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

// ---------------------------------------------------------------------------
// Gemini CLI (`specs/Remote-LLM-Proxy-Coverage.md` G8, decision Q48)
// ---------------------------------------------------------------------------

/// The text the simulated Code Assist and Gemini API answer Gemini CLI's
/// turn with.
const GEMINI_ANSWER_TEXT: &str = "simulated gemini answer through the remote proxy";

/// The Gemini CLI variables of a hermetic run: the relay refuses every host
/// the proxy does not intercept (Gemini CLI's telemetry, its update check)
/// instead of tunnelling it, and still logs each such target.
const GEMINI_HERMETIC_ENV: &[(&str, &str)] = &[("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")];

/// The real Gemini CLI (`AH_GEMINI_BINARY`, else `PATH`); `None` after
/// skipping. The Google-login design was read from Gemini CLI 0.64.0 and the
/// open-source tree of 0.65.
fn real_gemini() -> Option<(PathBuf, String)> {
    match real_agent("AH_GEMINI_BINARY", "gemini") {
        Ok(found) => Some(found),
        Err(reason) => {
            missing_agent(&format!("the real Gemini CLI is unavailable: {reason}"));
            None
        }
    }
}

/// The placeholder `oauth_creds.json` a Gemini CLI launch on `device` left
/// in its session-scoped home (the one directory not in `before`).
fn launched_gemini_placeholder(device: &Device, before: &[PathBuf], log: &mut TestLog) -> Value {
    let new: Vec<PathBuf> = placeholder_homes(device)
        .into_iter()
        .filter(|dir| !before.contains(dir))
        .collect();
    log.check(
        new.len() == 1,
        format!("the launch made one session-scoped home: {new:?}"),
    );
    std::fs::read(new[0].join(".gemini/oauth_creds.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

/// The hosts that carry a Gemini CLI account (token endpoint, identity,
/// Code Assist, the Gemini API): the relay must forward them to the proxy,
/// never tunnel them.
fn gemini_login_host(host: &str) -> bool {
    matches!(
        host,
        "oauth2.googleapis.com"
            | "www.googleapis.com"
            | "cloudcode-pa.googleapis.com"
            | "generativelanguage.googleapis.com"
    )
}

/// Spec § Gemini CLI (decision Q48), Verification: the real Gemini CLI,
/// launched in remote mode with the Gemini CLI Google login the proxy host
/// serves, starts from the placeholder `oauth_creds.json` in its
/// session-scoped home, passes its token-info check of the placeholder
/// (answered by the proxy), and completes its turn against the simulated
/// Code Assist while the proxy refreshes the Google access token on expiry
/// with the OAuth client recorded from the Gemini CLI installation under
/// test (no secret in the test or the product). Its Code Assist requests
/// upstream carry the proxy's access token, never the placeholder; the
/// device holds no token Google issued.
///
/// A second launch with a placeholder that expires at once drives Gemini
/// CLI's own refresh grant to `oauth2.googleapis.com`: the proxy answers it,
/// the simulated Google endpoint never sees the placeholder, and Gemini CLI
/// completes its turn on the one-year answer.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_gemini_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google() {
    let Some((gemini, version)) = real_gemini() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_gemini_runs_on_a_proxy_google_login");
    log.line(format!("gemini: {} ({version})", gemini.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(4)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "gemini", GEMINI_ANSWER_TEXT, 4).await;
    sim.set_cloud_code_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    // Record Gemini CLI's OAuth client with the login, as `ah credentials
    // import gemini` does on a proxy store: the secret is read from the
    // installation under test, never hard-coded. The simulated Google
    // endpoint accepts exactly those candidates.
    let client = ah_agents::gemini::gemini_google_oauth_client_from_install(&gemini)
        .expect("the Gemini CLI installation embeds its Google OAuth client secret");
    log.check(
        client.client_id == ah_credentials::google_login::GEMINI_CLIENT_ID
            && !client.client_secret_candidates.is_empty()
            && client
                .client_secret_candidates
                .iter()
                .all(|secret| secret.len() == 35 && secret.starts_with(concat!("GOCS", "PX-"))),
        format!(
            "read {} installed-app secret candidate(s) beside Gemini CLI's client id",
            client.client_secret_candidates.len()
        ),
    );
    sim.set_google_client(&client.client_id, &client.client_secret_candidates);
    proxy.record_google_oauth_client(GEMINI_GOOGLE, &client).await;
    let google_requests = |from: usize| -> Vec<rotating_provider::InferenceRecord> {
        sim.inferences()
            .into_iter()
            .skip(from)
            .filter(|record| record.style == Style::Google)
            .collect()
    };

    // --- 1. The one-year placeholder; refreshes on the proxy host.
    // The stored access token falls due first, so the proxy refreshes it.
    sleep(Duration::from_secs(5)).await;
    let since = chrono::Utc::now();
    let launched = launch(
        &device,
        "gemini",
        GEMINI_GOOGLE,
        &gemini,
        "gemini-google",
        GEMINI_HERMETIC_ENV,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(GEMINI_ANSWER_TEXT),
        format!(
            "the real Gemini CLI completed its turn through the proxy ({})",
            launched.status
        ),
    );
    let requests = google_requests(0);
    log.check(
        requests
            .iter()
            .any(|record| record.path.contains("GenerateContent") && record.status == 200),
        "Gemini CLI's model turn reached the simulated Code Assist",
    );
    log.check(
        requests.iter().all(|record| {
            !record.authorization.contains(PLACEHOLDER)
                && !record.authorization.contains("agent-harbor-llm-proxy-placeholder")
        }),
        "no request upstream carried the placeholder",
    );
    let grants: Vec<_> =
        sim.grants().into_iter().filter(|grant| grant.style == Style::Google).collect();
    log.check(
        !grants.is_empty() && grants.iter().all(|grant| grant.outcome == "refreshed"),
        format!(
            "the proxy refreshed the Google access token with Gemini CLI's client ({} grants)",
            grants.len()
        ),
    );
    let token_host = auth_host_requests(&proxy, "oauth2.googleapis.com", since);
    log.line(format!("oauth2.googleapis.com requests: {token_host:?}"));
    log.check(
        token_host
            .iter()
            .any(|(_, path, status)| path == "/tokeninfo" && *status == 200),
        "Gemini CLI's token-info check of the placeholder was answered by the proxy",
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| gemini_login_host(host)),
        "no host that carries the login was tunnelled around the proxy",
    );
    log.check(
        sim.gemini_api_requests().is_empty(),
        "the Google-login session never reached the Gemini API",
    );
    let login = launched_gemini_placeholder(&device, &[], &mut log);
    log.check(
        ah_credentials::held_placeholder::is_placeholder_login(
            ah_credentials::AgentSoftware::Gemini,
            &login,
        ),
        format!("Gemini CLI ran with the placeholder oauth_creds.json: {login}"),
    );

    // --- 2. An expiring placeholder: Gemini CLI's own refresh, answered by
    // the proxy. A fresh backend: the scenario's answers belong to one
    // session.
    let second_work = work.path().join("second-backend");
    std::fs::create_dir_all(&second_work).expect("second backend dir");
    let backend =
        CloudCodeBackend::start_for(&second_work, &mut log, "gemini", GEMINI_ANSWER_TEXT, 4).await;
    sim.set_cloud_code_backend(&backend.url());
    let homes_before = placeholder_homes(&device);
    let since = chrono::Utc::now();
    let grants_before = sim.grants().len();
    let launched = launch(
        &device,
        "gemini",
        GEMINI_GOOGLE,
        &gemini,
        "gemini-google-expired",
        &[
            ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
            ("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "1"),
        ],
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(GEMINI_ANSWER_TEXT),
        format!(
            "Gemini CLI with an expiring placeholder completed its turn ({})",
            launched.status
        ),
    );
    let token_requests = auth_host_requests(&proxy, "oauth2.googleapis.com", since);
    log.check(
        token_requests
            .iter()
            .any(|(method, path, status)| method == "POST" && path == "/token" && *status == 200)
            && token_requests.iter().all(|(_, _, status)| *status == 200),
        format!(
            "Gemini CLI refreshed its placeholder at oauth2.googleapis.com, answered by the \
             proxy: {token_requests:?}"
        ),
    );
    log.check(
        sim.grants()
            .iter()
            .skip(grants_before)
            .all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder grant never reached the simulated Google token endpoint",
    );
    log.check(
        proxy.output().contains("answered a device agent's placeholder refresh"),
        "the proxy log records the answered refresh",
    );
    let login = launched_gemini_placeholder(&device, &homes_before, &mut log);
    log.check(
        login["refresh_token"] == PLACEHOLDER,
        format!("Gemini CLI kept the placeholder refresh token: {login}"),
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// Spec Coverage G8 (decision Q48): the real Gemini CLI, launched in remote
/// mode on a Gemini API-key account of the proxy host, runs with the
/// remote-mode placeholder key and completes its turn against the simulated
/// Gemini API; every Gemini API request upstream carried the proxy host's
/// key, never the placeholder, and the key is nowhere on the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_gemini_runs_on_a_proxy_api_key_account() {
    let Some((gemini, version)) = real_gemini() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_gemini_runs_on_a_proxy_api_key_account");
    log.line(format!("gemini: {} ({version})", gemini.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "gemini", GEMINI_ANSWER_TEXT, 4).await;
    sim.set_gemini_api_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let launched = launch(
        &device,
        "gemini",
        GEMINI_KEY_ACCOUNT,
        &gemini,
        "gemini-key",
        GEMINI_HERMETIC_ENV,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    let requests = sim.gemini_api_requests();
    log.line(format!(
        "Gemini API requests: {:?}",
        requests
            .iter()
            .map(|record| format!("{} {} {}", record.method, record.path, record.status))
            .collect::<Vec<_>>()
    ));
    log.check(
        launched.status.success() && launched.stdout.contains(GEMINI_ANSWER_TEXT),
        format!(
            "the real Gemini CLI completed its turn on the API key ({})",
            launched.status
        ),
    );
    log.check(
        !requests.is_empty()
            && requests.iter().all(|record| record.key == GEMINI_KEY && record.status == 200),
        "every Gemini API request upstream carried the proxy host's key",
    );
    log.check(
        sim.inferences().iter().all(|record| record.style != Style::Google),
        "the API-key session never reached Code Assist",
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| gemini_login_host(host)),
        "no host that carries the account was tunnelled around the proxy",
    );
    assert_absent_on_device(
        &mut log,
        "the proxy host's Gemini API key",
        GEMINI_KEY,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

// ---------------------------------------------------------------------------
// OpenCode (`specs/Remote-LLM-Proxy-Coverage.md` G5, decision Q39)
// ---------------------------------------------------------------------------

/// The OpenCode variables of a hermetic run: no model catalogue fetch, no
/// update check, no LSP download (each would reach the internet), and the
/// relay refuses every host the proxy does not intercept instead of
/// tunnelling it (OpenCode's background traffic never leaves the test host;
/// the relay still logs each such target).
const OPENCODE_HERMETIC_ENV: &[(&str, &str)] = &[
    ("OPENCODE_DISABLE_MODELS_FETCH", "1"),
    ("OPENCODE_DISABLE_AUTOUPDATE", "1"),
    ("OPENCODE_DISABLE_LSP_DOWNLOAD", "1"),
    ("OPENCODE_DISABLE_SHARE", "1"),
    ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
];

/// The real OpenCode (`AH_OPENCODE_BINARY`, else `PATH`), 1.19 or newer
/// (the release whose logins G5 was designed from); `None` after skipping.
fn real_opencode() -> Option<(PathBuf, String)> {
    let (opencode, version) = match real_agent("AH_OPENCODE_BINARY", "opencode") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real OpenCode is unavailable: {reason}"));
            return None;
        }
    };
    if major_minor(&format!("opencode {version}")).is_none_or(|version| version < (1, 19)) {
        missing_agent(&format!(
            "the OpenCode at {} is {version:?}; G5 was designed from OpenCode 1.19.0 (set \
             AH_OPENCODE_BINARY to an OpenCode 1.19 or newer)",
            opencode.display()
        ));
        return None;
    }
    Some((opencode, version))
}

/// Fail if `needle` appears in any file under `dirs` (symbolic links
/// followed) or in `extra`.
fn assert_absent_on_device(
    log: &mut TestLog,
    label: &str,
    needle: &str,
    dirs: &[&Path],
    extra: &str,
) {
    let mut stack: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
    let mut seen = std::collections::HashSet::new();
    let mut scanned = 0;
    while let Some(path) = stack.pop() {
        let Ok(canonical) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        if canonical.is_dir() {
            for entry in std::fs::read_dir(&canonical).into_iter().flatten().flatten() {
                stack.push(entry.path());
            }
            continue;
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            continue;
        };
        scanned += 1;
        if String::from_utf8_lossy(&bytes).contains(needle) {
            log.fail(format!(
                "{label} is on the device in {}",
                canonical.display()
            ));
        }
    }
    log.check(
        scanned > 0,
        format!("scanned {scanned} device files for {label}"),
    );
    log.check(
        !extra.contains(needle),
        format!("{label} is not in the agent's output"),
    );
}

/// Hosts that carry a login or a model request: none may be tunnelled
/// around the proxy.
fn opencode_login_host(host: &str) -> bool {
    [
        "chatgpt.com",
        "auth.openai.com",
        "api.openai.com",
        "opencode.ai",
        "api.x.ai",
        "auth.x.ai",
        "api.githubcopilot.com",
    ]
    .contains(&host)
}

/// G5 (3) and decision Q39: the real OpenCode, launched in remote mode on a
/// held ChatGPT login (a Codex account the proxy host holds), starts from
/// the `codex-chatgpt` placeholder in OpenCode's `auth.json` layout
/// (delivered in `OPENCODE_AUTH_CONTENT`) and completes its turn on the
/// simulated ChatGPT backend with the proxy-held access token and account
/// id. Its placeholder expires at once, so OpenCode's own refresh (triggered
/// by the stored `expires`) runs: the proxy answers it, the simulated token
/// endpoint never sees the placeholder, and no token the provider issued
/// reaches the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_opencode_runs_on_a_held_chatgpt_login_and_its_refresh_never_reaches_the_provider()
{
    let Some((opencode, version)) = real_opencode() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_opencode_runs_on_a_held_chatgpt_login");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);

    let mut env = OPENCODE_HERMETIC_ENV.to_vec();
    // The placeholder's `expires` is a second ahead: OpenCode refreshes it
    // before its first model request.
    env.push(("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "1"));
    let launched = launch(
        &device,
        "opencode",
        HELD_CODEX,
        &opencode,
        "opencode-chatgpt",
        &env,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success(),
        format!("the real opencode launch succeeded ({})", launched.status),
    );
    log.check(
        launched.stdout.contains(SIM_ANSWER_TEXT),
        "opencode printed the simulated model's answer",
    );
    let served: Vec<_> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.method == "POST" && record.path == "/backend-api/codex/responses")
        .collect();
    log.check(
        served.iter().any(|record| {
            record.status == 200
                && record.chatgpt_account_id.as_deref()
                    == Some(rotating_provider::CHATGPT_ACCOUNT_ID)
                && record.generation.is_some_and(|(used, newest)| used == newest)
        }),
        format!(
            "opencode's model request reached chatgpt.com/backend-api/codex with the proxy's \
             current access token and the held login's account id: {:?}",
            served
                .iter()
                .map(|record| (record.status, record.generation))
                .collect::<Vec<_>>()
        ),
    );
    log.check(
        !sim.inferences().iter().any(|record| record.authorization.contains(PLACEHOLDER)),
        "the placeholder never reached the provider",
    );
    let refreshes = auth_host_requests(&proxy, "auth.openai.com", chrono::DateTime::UNIX_EPOCH);
    log.check(
        !refreshes.is_empty()
            && refreshes.iter().all(|(method, path, status)| {
                method == "POST" && path == "/oauth/token" && *status == 200
            }),
        format!("opencode refreshed its expired placeholder through the proxy: {refreshes:?}"),
    );
    log.check(
        proxy.output().contains("answered a device agent's placeholder refresh"),
        "the proxy log records the placeholder refresh it answered",
    );
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "no grant at the simulated provider carried the placeholder (zero placeholder grants)",
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| opencode_login_host(host)),
        "no host that carries the login was tunnelled around the proxy",
    );
    let stored = proxy.stored_login(HELD_CODEX).await;
    log.check(
        stored["tokens"]["refresh_token"].as_str() != Some(PLACEHOLDER),
        "the proxy host's held login was never replaced by the placeholder",
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// The operator keys of a host that exports no OpenAI key (the fleet's
/// macOS host of UXFIX 8): Agent Harbor's environment-keyed OpenCode model
/// policy then names no model.
const OPERATOR_KEYS_WITHOUT_OPENAI: &[(&str, &str)] = &[
    ("CODEX_API_KEY", "sk-fake-operator-exported-codex-key"),
    ("XAI_API_KEY", "xai-fake-operator-exported-key"),
];

/// UXFIX 8 / decision Q106: the real OpenCode, launched in remote mode on a
/// held ChatGPT login with no `--model` and no OpenAI key exported, runs
/// Agent Harbor's `openai/` policy model, and its turn reaches the simulated
/// ChatGPT backend with the held login; nothing reaches the OpenCode Zen
/// gateway (`opencode.ai`), where the proxy does not present the account.
/// Two devices:
///
/// - a **fresh configuration** (empty scratch HOME and XDG directories);
/// - launched as `ai --ah-lite` does (`--home-isolation host`, the caller's
///   HOME being the scratch one through `_AH_TEST_HOME`), where the
///   operator's OpenCode configuration and state choose an **OpenCode Zen
///   model** (`opencode.json` `model`, `model.json` recents). Agent Harbor
///   used to leave a configured model alone, and the proxy refused the
///   turn on `opencode.ai`.
///
/// Both assert the pinned model in OpenCode's output. In this hermetic run
/// (bundled model catalogue) OpenCode's own default on the fresh device is
/// an `openai` model, which the proxy would accept, so the output check is
/// what fails there without Q106.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_opencode_on_a_fresh_configuration_runs_the_held_chatgpt_logins_provider() {
    let Some((opencode, version)) = real_opencode() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_opencode_on_a_fresh_configuration");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let policy_model = ah_domain_types::model_defaults::provider_model("openai");

    for (run, zen_recent) in [("opencode-fresh", false), ("opencode-zen-host-home", true)] {
        let device = Device::new(&server, &proxy);
        log.check(
            files_under(&[&device.home, &device.state])
                .iter()
                .all(|file| !file.to_string_lossy().contains("opencode")),
            format!("{run}: the device starts with no OpenCode configuration or state"),
        );
        if zen_recent {
            write_opencode_zen_choice(&device);
        }
        let inferences_before = sim.inferences().len();
        let launched = launch_with(
            &device,
            "opencode",
            HELD_CODEX,
            &opencode,
            run,
            OPENCODE_HERMETIC_ENV,
            &[],
            None,
            LaunchOptions {
                test_model: false,
                operator_keys: OPERATOR_KEYS_WITHOUT_OPENAI,
                host_home: zen_recent,
            },
            &mut log,
        )
        .await;
        log_records(&mut log, &sim, &proxy);
        let gateway = sim.gateway_requests();
        log.check(
            launched.status.success(),
            format!(
                "{run}: the real opencode launch succeeded ({})",
                launched.status
            ),
        );
        log.check(
            launched.stdout.contains(SIM_ANSWER_TEXT),
            format!("{run}: opencode printed the simulated model's answer"),
        );
        log.check(
            // OpenCode names the session's model in its header on stderr.
            launched.stderr.contains(&format!("\u{b7} {policy_model}\n")),
            format!("{run}: opencode ran Agent Harbor's openai/{policy_model}"),
        );
        log.check(
            sim.inferences().iter().skip(inferences_before).any(|record| {
                record.method == "POST"
                    && record.path == "/backend-api/codex/responses"
                    && record.status == 200
                    && record.chatgpt_account_id.as_deref()
                        == Some(rotating_provider::CHATGPT_ACCOUNT_ID)
            }),
            format!(
                "{run}: opencode's model request reached chatgpt.com/backend-api/codex with the \
                 held login"
            ),
        );
        log.check(
            gateway.is_empty(),
            format!(
                "{run}: nothing reached the OpenCode Zen gateway: {:?}",
                gateway
                    .iter()
                    .map(|record| format!("{} {} {}", record.method, record.path, record.status))
                    .collect::<Vec<_>>()
            ),
        );
        log.check(
            !launched.stdout.contains("is not presented to")
                && !launched.stderr.contains("is not presented to"),
            format!("{run}: the proxy refused no request for another provider"),
        );
        let tunnelled = locally_tunnelled_hosts(&launched);
        log.line(format!("{run}: refused local tunnels: {tunnelled:?}"));
        log.check(
            !tunnelled.iter().any(|host| opencode_login_host(host)),
            format!("{run}: no host that carries the login was tunnelled around the proxy"),
        );
    }
}

/// Make the device's OpenCode choose an OpenCode Zen model on its own, as
/// an operator's files would: OpenCode's TUI state (`model.json` recents,
/// where the launch's OpenCode reads it under `XDG_STATE_HOME` and where a
/// managed home copies it from) and its global configuration (`model`).
fn write_opencode_zen_choice(device: &Device) {
    let recents = r#"{"recent":[{"providerID":"opencode","modelID":"big-pickle"}],"favorite":[],"variant":{}}"#;
    for dir in [
        device.state.join("opencode"),
        device.home.join(".local/state/opencode"),
    ] {
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(dir.join("model.json"), recents).expect("model.json");
    }
    let config = device.home.join(".config/opencode");
    std::fs::create_dir_all(&config).expect("config dir");
    std::fs::write(
        config.join("opencode.json"),
        r#"{"$schema":"https://opencode.ai/config.json","model":"opencode/big-pickle"}"#,
    )
    .expect("opencode.json");
}

/// The Zen gateway's inference paths, by OpenCode generation: 1.19.4 sends
/// `POST /inference/openai/v1/responses` (one base per protocol, from its
/// bundled model catalogue), 1.19.0 sent `POST /zen/v1/responses`. The proxy
/// passes both (`llm_api_proxy::remote::path_policy`).
const ZEN_RESPONSES_PATHS: [&str; 2] = ["/inference/openai/v1/responses", "/zen/v1/responses"];

/// G5 (2): the real OpenCode, launched in remote mode on an OpenCode Zen key
/// account of the proxy host, runs with the placeholder `opencode` entry
/// and completes its turn on the simulated gateway's Responses endpoint
/// ([`ZEN_RESPONSES_PATHS`]); the proxy presented the Zen key, which never
/// reaches the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_opencode_runs_on_a_zen_key_account() {
    let Some((opencode, version)) = real_opencode() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_opencode_runs_on_a_zen_key_account");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);

    let launched = launch(
        &device,
        "opencode",
        OPENCODE_ZEN,
        &opencode,
        "opencode-zen",
        OPENCODE_HERMETIC_ENV,
        &mut log,
    )
    .await;
    let gateway = sim.gateway_requests();
    log.line(format!(
        "gateway: {:?}",
        gateway
            .iter()
            .map(|record| format!(
                "{} {} {} {:?}",
                record.method, record.path, record.status, record.header
            ))
            .collect::<Vec<_>>()
    ));
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success(),
        format!("the real opencode launch succeeded ({})", launched.status),
    );
    log.check(
        launched.stdout.contains(SIM_ANSWER_TEXT),
        "opencode printed the simulated model's answer",
    );
    log.check(
        gateway.iter().any(|record| {
            record.method == "POST"
                && ZEN_RESPONSES_PATHS.contains(&record.path.as_str())
                && record.status == 200
                && record.header.as_deref() == Some("authorization")
                && record.key == ZEN_KEY
        }),
        format!(
            "opencode's model request reached the gateway's Responses endpoint ({}) with the \
             proxy's Zen key",
            ZEN_RESPONSES_PATHS.join(" or ")
        ),
    );
    log.check(
        !gateway.iter().any(|record| record.key == PLACEHOLDER),
        "the placeholder key never reached the gateway",
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| opencode_login_host(host)),
        "no host that carries the key was tunnelled around the proxy",
    );
    assert_absent_on_device(
        &mut log,
        "the Zen key",
        ZEN_KEY,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// How many `CONNECT`s to the refused host a one-shot OpenCode may make before
/// it gives up on the proxy's final refusal (decision Q111): OpenCode 1.19.4
/// retries a `CONNECT` `403` once (two in all) and fails within 5 s; a `502`
/// it retried with backoff for about a minute (nine `CONNECT`s) and only the
/// 120 s silence watchdog ended a launch that had more patience.
const REFUSED_CONNECTS_AT_MOST: usize = 3;

/// How long OpenCode's retries of the refused `CONNECT` may span, first to
/// last (the launch's own start-up on a loaded host is not counted): well
/// under the minute a `502` was retried for.
const REFUSAL_RETRIES_END_WITHIN: Duration = Duration::from_secs(20);

/// Decision Q111: the real OpenCode, launched in remote mode on a held
/// ChatGPT login with an explicit OpenCode Zen model after `--` (the
/// operator's word, which Q106 leaves alone), is refused by the proxy on
/// `opencode.ai` with a **final** `403` and ends at once, reporting the
/// refusal, instead of retrying a `502` silently until the one-shot
/// silence watchdog stops it two minutes in (the FC4 failure). The proxy
/// log carries one or two refusals, not a flood, and nothing reaches the
/// gateway or the ChatGPT backend.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_opencode_reports_a_refused_account_at_once() {
    let Some((opencode, version)) = real_opencode() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_opencode_reports_a_refused_account_at_once");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let started = std::time::Instant::now();
    let launched = launch_with(
        &device,
        "opencode",
        HELD_CODEX,
        &opencode,
        "opencode-refused",
        OPENCODE_HERMETIC_ENV,
        &["--model", "opencode/big-pickle"],
        None,
        LaunchOptions {
            test_model: false,
            operator_keys: OPERATOR_KEYS_WITHOUT_OPENAI,
            host_home: false,
        },
        &mut log,
    )
    .await;
    let elapsed = started.elapsed();
    log_records(&mut log, &sim, &proxy);
    // The relay's tunnel log (Q104) is the measure: every `CONNECT
    // opencode.ai` the agent made, with the status the proxy answered and
    // when. Before Q111 OpenCode retried the `502` with backoff for about a
    // minute (nine `CONNECT`s); on the `403` it gives up after one retry.
    let zen_connects: Vec<Value> = relay_tunnel_log(&device)
        .into_iter()
        .filter(|line| line["host"] == "opencode.ai")
        .collect();
    let times: Vec<chrono::DateTime<chrono::Utc>> = zen_connects
        .iter()
        .filter_map(|line| line["time"].as_str())
        .filter_map(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&chrono::Utc))
        .collect();
    let retry_window = match (times.iter().min(), times.iter().max()) {
        (Some(first), Some(last)) => (*last - *first).to_std().unwrap_or_default(),
        _ => Duration::ZERO,
    };
    let proxy_refusals = proxy
        .output()
        .lines()
        .filter(|line| line.contains("remote_proxy_host_not_served_by_account"))
        .count();
    log.line(format!(
        "launch took {elapsed:?}; {} CONNECT(s) to opencode.ai over {retry_window:?}: {:?}; the \
         proxy logged {proxy_refusals} refusal(s)",
        zen_connects.len(),
        zen_connects
            .iter()
            .map(|line| format!("{} {}", line["status"], line["code"]))
            .collect::<Vec<_>>()
    ));
    log.check(
        !launched.status.success(),
        format!("the launch failed ({})", launched.status),
    );
    log.check(
        !zen_connects.is_empty()
            && zen_connects.iter().all(|line| {
                line["status"] == 403 && line["code"] == "remote_proxy_host_not_served_by_account"
            }),
        "every CONNECT to opencode.ai was answered a final 403 naming the refusal",
    );
    log.check(
        zen_connects.len() <= REFUSED_CONNECTS_AT_MOST,
        format!(
            "opencode gave up after at most {REFUSED_CONNECTS_AT_MOST} CONNECTs, not a retry loop \
             ({})",
            zen_connects.len()
        ),
    );
    log.check(
        retry_window < REFUSAL_RETRIES_END_WITHIN,
        format!(
            "opencode's retries ended within {REFUSAL_RETRIES_END_WITHIN:?}, not at the watchdog"
        ),
    );
    log.check(
        launched.stderr.contains("Proxy refused to open a tunnel: 403 Forbidden"),
        "opencode reported the proxy's final refusal of the tunnel",
    );
    log.check(
        launched
            .stderr
            .contains("opencode.ai (remote_proxy_host_not_served_by_account)"),
        "the launch named the refused host and the proxy's code when the agent exited (Q104)",
    );
    log.check(
        !launched.stderr.contains("502 Bad Gateway")
            && !launched.stdout.contains("502 Bad Gateway"),
        "no refusal was answered 502",
    );
    log.check(
        sim.gateway_requests().is_empty(),
        "nothing reached the OpenCode Zen gateway",
    );
    log.check(
        !sim.inferences()
            .iter()
            .any(|record| record.path == "/backend-api/codex/responses"),
        "no turn reached the ChatGPT backend: the operator's model stood",
    );
}

/// Decision Q106, as amended for provider keys: the real OpenCode, launched
/// as `ai --ah-lite` does (`--home-isolation host` on a scratch HOME whose
/// `opencode.json` and `model.json` choose an OpenCode Zen model) on an
/// OpenCode account that is an **OpenAI API key**, with no `--model` and no
/// OpenAI key exported, runs Agent Harbor's built-in `openai/` model (the
/// remote-proxy exception of `specs/Model-Selection.md`): the capture
/// session names the key's provider in its `opencode-key`
/// descriptor, so the device's OpenCode runs with the `openai` placeholder
/// entry alone. Its turn reaches the simulated `api.openai.com` with the
/// proxy host's key, which never reaches the device; nothing reaches the
/// Zen gateway. Before the amendment such a session carried no descriptor,
/// OpenCode ran the configured `opencode/big-pickle`, and the proxy refused
/// it on `opencode.ai`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_opencode_on_an_api_key_account_runs_the_keys_provider() {
    let Some((opencode, version)) = real_opencode() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_opencode_on_an_api_key_account_runs_the_keys_provider");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let pinned_model = ah_domain_types::model_defaults::provider_model("openai");
    let device = Device::new(&server, &proxy);
    write_opencode_zen_choice(&device);
    let launched = launch_with(
        &device,
        "opencode",
        OPENCODE_OPENAI_KEY_ACCOUNT,
        &opencode,
        "opencode-openai-key-host-home",
        OPENCODE_HERMETIC_ENV,
        &[],
        None,
        LaunchOptions {
            test_model: false,
            operator_keys: OPERATOR_KEYS_WITHOUT_OPENAI,
            host_home: true,
        },
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    let openai = sim.openai_api_requests();
    log.line(format!(
        "api.openai.com: {:?}",
        openai
            .iter()
            .map(|record| format!(
                "{} {} {} {:?}",
                record.method, record.path, record.status, record.header
            ))
            .collect::<Vec<_>>()
    ));
    log.check(
        launched.status.success(),
        format!("the real opencode launch succeeded ({})", launched.status),
    );
    log.check(
        launched.stdout.contains(SIM_ANSWER_TEXT),
        "opencode printed the simulated model's answer",
    );
    log.check(
        launched.stderr.contains(&format!("\u{b7} {pinned_model}\n")),
        format!("opencode ran Agent Harbor's openai/{pinned_model}, not the configured Zen model"),
    );
    log.check(
        openai.iter().any(|record| {
            record.method == "POST"
                && record.path == "/v1/responses"
                && record.status == 200
                && record.header.as_deref() == Some("authorization")
                && record.key == OPENCODE_OPENAI_KEY
        }),
        "opencode's model request reached api.openai.com/v1/responses with the proxy host's key",
    );
    log.check(
        !openai.iter().any(|record| record.key == PLACEHOLDER),
        "the placeholder key never reached api.openai.com",
    );
    log.check(
        sim.gateway_requests().is_empty(),
        "nothing reached the OpenCode Zen gateway",
    );
    log.check(
        !launched.stdout.contains("is not presented to")
            && !launched.stderr.contains("is not presented to"),
        "the proxy refused no request for another provider",
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| opencode_login_host(host)),
        "no host that carries the key was tunnelled around the proxy",
    );
    assert_absent_on_device(
        &mut log,
        "the OpenAI key",
        OPENCODE_OPENAI_KEY,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

// ---------------------------------------------------------------------------
// Amp (`specs/Remote-LLM-Proxy-Coverage.md` G6)
// ---------------------------------------------------------------------------

/// The Amp variables of a hermetic run: the relay refuses every host the
/// proxy does not intercept (`static.ampcode.com`'s update check,
/// telemetry) instead of tunnelling it, and still logs it.
const AMP_HERMETIC_ENV: &[(&str, &str)] = &[("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")];

/// The real Amp CLI (`AH_AMP_BINARY`, else `PATH`); `None` after skipping.
fn real_amp() -> Option<(PathBuf, String)> {
    match real_agent("AH_AMP_BINARY", "amp") {
        Ok(found) => Some(found),
        Err(reason) => {
            missing_agent(&format!("the real Amp CLI is unavailable: {reason}"));
            None
        }
    }
}

/// Hosts that carry Amp's credential: none may be tunnelled around the
/// proxy.
fn amp_login_host(host: &str) -> bool {
    ["ampcode.com", "authapi.ampcode.com"].contains(&host)
}

/// Amp's requests on its API (`ampcode.com/api/...`) the simulator received.
fn amp_api_requests(sim: &RotatingProviderSim) -> Vec<rotating_provider::InferenceRecord> {
    sim.inferences()
        .into_iter()
        .filter(|record| record.style == Style::Amp)
        .collect()
}

/// Run the real `amp -x` (through `ah agent start --agent amp`) on `account`
/// and check what Amp's API saw and what the device holds.
async fn run_real_amp(account: &str, run: &str) {
    let Some((amp, version)) = real_amp() else {
        return;
    };
    let mut log = TestLog::new(&format!("e2e_real_amp_{run}"));
    log.line(format!("amp: {} ({version})", amp.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let mut env = AMP_HERMETIC_ENV.to_vec();
    // An operator's own Amp key and server are not used in remote mode.
    env.push(("AMP_API_KEY", "sgamp_user_fake_operator_exported_key"));
    let launched = launch(&device, "amp", account, &amp, run, &env, &mut log).await;
    let requests = amp_api_requests(&sim);
    log.line(format!(
        "amp API requests: {:?}",
        requests
            .iter()
            .map(|record| format!(
                "{} {} {} {:?}",
                record.method, record.path, record.status, record.generation
            ))
            .collect::<Vec<_>>()
    ));
    log_records(&mut log, &sim, &proxy);
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.line(format!("amp's exit: {}", launched.status));
    log.check(
        !requests.is_empty() && requests.iter().all(|record| record.status == 200),
        format!(
            "amp's requests reached the simulated ampcode.com and were served ({})",
            requests.len()
        ),
    );
    // How far the run gets: Amp creates its thread on `ampcode.com`
    // (`POST /api/thread-actors`) and then dials the thread gateway
    // WebSocket on the same origin (`wss://ampcode.com/actors/gateway/...`,
    // through the relay and the proxy). That leg is not simulated: the
    // proxy's WebSocket upstream trusts the public web PKI only and the
    // simulator refuses upgrades, and the thread actor behind the gateway
    // (Amp's server-side agent loop) speaks a protocol the binary does not
    // reveal. So no turn completes and Amp exits non-zero ("WebSocket
    // connection failed"): the run verifies the credential up to the
    // gateway, not a turn (`specs/Remote-LLM-Proxy-Coverage.md` G6).
    log.check(
        requests
            .iter()
            .any(|record| record.method == "POST" && record.path == "/api/thread-actors"),
        "amp created its thread on the simulated ampcode.com",
    );
    let presented_ok = |record: &rotating_provider::InferenceRecord| {
        if account == AMP_KEY_ACCOUNT {
            record.authorization == format!("Bearer {AMP_KEY}")
        } else {
            record.generation.is_some_and(|(used, newest)| used == newest)
        }
    };
    log.check(
        requests.iter().all(presented_ok),
        "every request carried the proxy host's credential",
    );
    log.check(
        !requests.iter().any(|record| {
            record.authorization.contains(PLACEHOLDER)
                || record.authorization.contains("fake_operator_exported")
        }),
        "neither the placeholder nor the operator's exported key reached Amp's API",
    );
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "no WorkOS grant carried the placeholder",
    );
    log.check(
        !tunnelled.iter().any(|host| amp_login_host(host)),
        "no host that carries Amp's credential was tunnelled around the proxy",
    );
    let dirs: [&Path; 4] = [
        &device.relay_out,
        &device.home,
        &device.ah_home,
        &device.state,
    ];
    let output = format!("{}\n{}", launched.stdout, launched.stderr);
    if account == AMP_KEY_ACCOUNT {
        assert_absent_on_device(&mut log, "the Amp API key", AMP_KEY, &dirs, &output);
    } else {
        assert_no_issued_token_on_device(&mut log, &sim, &dirs, &output);
        let stored = proxy.stored_login(HELD_AMP).await;
        log.check(
            stored["refresh_token"].as_str() != Some(PLACEHOLDER),
            "the proxy host's held login was never replaced by the placeholder",
        );
    }
}

/// G6: the real Amp CLI, launched in remote mode (`amp -x`) on an Amp API
/// key account of the proxy host, runs with the placeholder `AMP_API_KEY`;
/// every request on the simulated `ampcode.com` carries the proxy host's
/// key, which never reaches the device, up to the thread gateway
/// WebSocket (on `ampcode.com` itself, through the proxy). Neither that
/// WebSocket leg nor the thread actor behind it (Amp's server-side agent
/// loop) is simulated, so **no turn completes**: this verifies the
/// credential path, not a turn (`specs/Remote-LLM-Proxy-Coverage.md` G6).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_amp_api_key_account_credential_reaches_ampcode_up_to_the_gateway() {
    run_real_amp(AMP_KEY_ACCOUNT, "amp-key").await;
}

/// G6: the real Amp CLI on a held Amp OAuth login: every request on the
/// simulated `ampcode.com` carries the proxy's current WorkOS access token,
/// Amp never refreshes on the device (the placeholder `AMP_API_KEY`
/// outranks its saved accounts), and no token WorkOS issued reaches the
/// device, up to the thread gateway WebSocket. As above, **no turn
/// completes**: the thread actor is not simulated.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_amp_held_oauth_login_credential_reaches_ampcode_up_to_the_gateway() {
    run_real_amp(HELD_AMP, "amp-oauth").await;
}

// ---------------------------------------------------------------------------
// Claude Code (`specs/Remote-LLM-Proxy-Coverage.md` G2, decision Q40)
// ---------------------------------------------------------------------------

/// The text the Anthropic test server answers Claude Code's turns with.
const CLAUDE_ANSWER_TEXT: &str = "simulated claude answer through the remote proxy";

/// The Claude Code variables of a hermetic run: no telemetry, error
/// reporting, auto-update or other non-essential traffic (each would reach
/// the internet), and the relay refuses every host the proxy does not
/// intercept instead of tunnelling it (the relay still logs each target).
const CLAUDE_HERMETIC_ENV: &[(&str, &str)] = &[
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("DISABLE_AUTOUPDATER", "1"),
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
    // `ah` itself reads no OS keyring (on macOS its Claude importer would
    // otherwise fall back to the login Keychain; `os_keyring`).
    ("AH_DISABLE_KEYCHAIN_FALLBACK", "1"),
];

/// macOS: Claude Code reaches the Keychain only through the `security`
/// tool, which it runs from `PATH` (`security find-generic-password -a … -w
/// -s "Claude Code-credentials-<hash>"`, writes through `security -i`;
/// Claude Code 2.1.300's `keychain-with-plaintext-fallback` store). A run
/// puts a stand-in first on `PATH` that answers every lookup "not found"
/// (exit `44`, `errSecItemNotFound`, which Claude Code reads as an absent
/// item and falls back to the file) and refuses everything else, recording
/// only the verb it was called with and the service name it names (`-s`;
/// never the other arguments, which can carry a secret). The operator's
/// login Keychain is then never read or written, whatever Claude Code does
/// (`specs/Remote-LLM-Proxy-Trust.md` § Tests: a test never touches the
/// login Keychain). Returns the `PATH` to run with and the file the calls
/// are recorded in, one `verb<TAB>service` line per call.
#[cfg(target_os = "macos")]
fn claude_keychain_stand_in(work: &Path) -> (String, PathBuf) {
    let bin = work.join("keychain-stand-in");
    std::fs::create_dir_all(&bin).expect("stand-in dir");
    let calls = work.join("keychain-stand-in.calls");
    let script = bin.join("security");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\nverb=\"$1\"\nservice=''\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = '-s' ]; then service=\"$2\"; fi\n  shift\ndone\nprintf '%s\\t%s\\n' \"$verb\" \"$service\" >> '{}'\ncase \"$verb\" in\n  find-generic-password|find-internet-password) exit 44 ;;\nesac\necho 'security: refused by the test stand-in' >&2\nexit 1\n",
            calls.display()
        ),
    )
    .expect("write stand-in");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin];
    dirs.extend(std::env::split_paths(&path));
    let joined = std::env::join_paths(dirs).expect("PATH");
    (joined.to_string_lossy().into_owned(), calls)
}

/// The calls Claude Code made to the [`claude_keychain_stand_in`]: lookups
/// only (a write would have gone to the operator's login Keychain without
/// the stand-in). `expect_lookup`: Claude Code's held-login run reads its
/// login through the Keychain first, so a run that made no lookup did not
/// run with the stand-in at all, and the isolation would be unproven.
/// Returns the credentials items Claude Code looked up (`Claude
/// Code-credentials*` service names), in order.
#[cfg(target_os = "macos")]
fn check_claude_keychain_calls(
    log: &mut TestLog,
    calls: &Path,
    expect_lookup: bool,
) -> Vec<String> {
    let recorded = std::fs::read_to_string(calls).unwrap_or_default();
    let calls: Vec<(&str, &str)> = recorded
        .lines()
        .map(|line| line.split_once('\t').unwrap_or((line, "")))
        .collect();
    log.line(format!("keychain stand-in calls: {calls:?}"));
    log.check(
        calls.iter().all(|(verb, _)| verb.starts_with("find-")),
        format!("Claude Code made no Keychain write: {calls:?}"),
    );
    if expect_lookup {
        log.check(
            !calls.is_empty(),
            "Claude Code looked its login up through the stand-in (so it never reached the \
             login Keychain)",
        );
    }
    calls
        .iter()
        .filter(|(_, service)| service.starts_with("Claude Code-credentials"))
        .map(|(_, service)| service.to_string())
        .collect()
}

/// The real Claude Code (`AH_CLAUDE_BINARY`, else `claude` on `PATH`), 2.1
/// or newer (the release line whose login G2 was designed from, which
/// honours `CLAUDE_SECURESTORAGE_CONFIG_DIR`); `None` after skipping.
fn real_claude() -> Option<(PathBuf, String)> {
    let (claude, version) = match real_agent("AH_CLAUDE_BINARY", "claude") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real Claude Code is unavailable: {reason}"));
            return None;
        }
    };
    if major_minor(&version).is_none_or(|version| version < (2, 1)) {
        missing_agent(&format!(
            "Claude Code at {} is {version:?}; the held-login design was read from Claude Code \
             2.1.300 (set AH_CLAUDE_BINARY to a Claude Code 2.1 or newer)",
            claude.display()
        ));
        return None;
    }
    Some((claude, version))
}

/// The hosts that carry a Claude account's credential or its refresh: the
/// relay must forward them to the proxy, never tunnel them.
fn claude_login_host(host: &str) -> bool {
    ["api.anthropic.com", "platform.claude.com"].contains(&host)
}

/// Claude Code's secure-storage directory on `device` and the placeholder
/// `.credentials.json` in it. Every launch with the same placeholder shape
/// uses the one directory (decision Q43: on macOS its path names the
/// Keychain item Claude Code stores a refreshed login in), so there is
/// exactly one however many sessions ran, and no session directory.
fn launched_claude_placeholder(device: &Device, log: &mut TestLog) -> (PathBuf, Value) {
    let dirs = placeholder_homes(device);
    log.check(
        dirs.len() == 1
            && dirs[0].file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with(CLAUDE_SECURE_STORAGE_PREFIX)
            }),
        format!("the launches share one secure-storage directory: {dirs:?}"),
    );
    let login = std::fs::read(dirs[0].join(".credentials.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    (dirs[0].clone(), login)
}

/// Write an `apiKeyHelper` into the local settings of the working directory
/// Claude Code runs in on `device` (`.claude/settings.local.json`). Claude
/// Code prefers a helper to its stored claude.ai login, so a held-login run
/// that still refreshes its placeholder login shows that the launch
/// disabled it (decision Q44). Not the session home's user settings: the
/// launch replaces that file with its own hooks, which would drop the helper
/// and leave the check vacuous. The helper's key is a fake test value.
fn write_claude_api_key_helper(device: &Device) {
    let dir = device.work.join(".claude");
    std::fs::create_dir_all(&dir).expect("claude settings dir");
    std::fs::write(
        dir.join("settings.local.json"),
        json!({ "apiKeyHelper": format!("echo {CLAUDE_HELPER_KEY}") }).to_string(),
    )
    .expect("claude settings");
}

/// The fake key [`write_claude_api_key_helper`]'s helper prints.
const CLAUDE_HELPER_KEY: &str = "sk-ant-api03-fake-device-helper-key";

/// Claude Code routing variables an operator may have exported, which a
/// remote launch removes (decision Q44). With any of them left in place the
/// held-login run fails: the Unix socket and the Bedrock provider take every
/// request away from the relay, and the base URL is unreachable.
const CLAUDE_ROUTING_ENV: &[(&str, &str)] = &[
    ("ANTHROPIC_UNIX_SOCKET", "/nonexistent/ah-test-claude.sock"),
    ("CLAUDE_CODE_USE_BEDROCK", "1"),
    ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"),
];

/// Claude's model requests (`POST /v1/messages`) the simulator received
/// from index `from` on, as `(status, generation, authorization)`.
fn claude_model_requests(
    sim: &RotatingProviderSim,
    from: usize,
) -> Vec<(u16, TokenGeneration, String)> {
    sim.inferences()
        .into_iter()
        .skip(from)
        .filter(|record| {
            record.style == Style::Claude
                && record.method == "POST"
                && record.path.starts_with("/v1/messages")
        })
        .map(|record| (record.status, record.generation, record.authorization))
        .collect()
}

/// The checks every real-Claude run makes: it completed its turn through the
/// proxy with the expected answer, reached no login host around the proxy,
/// and the provider never saw the placeholder.
fn check_claude_turn(
    log: &mut TestLog,
    sim: &RotatingProviderSim,
    launched: &Launch,
    run: &str,
    from: usize,
) {
    log.check(
        launched.status.success() && launched.stdout.contains(CLAUDE_ANSWER_TEXT),
        format!(
            "{run}: the real Claude Code completed its turn through the proxy ({})",
            launched.status
        ),
    );
    let requests = claude_model_requests(sim, from);
    log.check(
        requests.iter().any(|(status, _, _)| *status == 200),
        format!("{run}: Claude Code's model requests reached the simulated API: {requests:?}"),
    );
    log.check(
        requests.iter().all(|(_, _, authorization)| {
            !authorization.contains(PLACEHOLDER)
                && !authorization.contains("agent-harbor-llm-proxy-placeholder")
        }),
        format!("{run}: no request upstream carried the placeholder"),
    );
    let tunnelled = locally_tunnelled_hosts(launched);
    log.line(format!("{run}: refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| claude_login_host(host)),
        format!("{run}: no host that carries the login was tunnelled around the proxy"),
    );
}

/// G2 (Q40): the real Claude Code, launched in remote mode with the
/// claude.ai login the proxy host holds, runs in subscription mode from the
/// placeholder `.credentials.json` in its session-scoped secure-storage
/// directory (`CLAUDE_SECURESTORAGE_CONFIG_DIR`), and completes `claude -p`
/// turns with the proxy-held access token.
///
/// 1. A forced upstream `401`: the proxy refreshes the held login (Q21) and
///    passes the `401` on; Claude Code's recovery refreshes its own
///    placeholder at `platform.claude.com`, which the proxy answers without
///    forwarding, and its retry is served.
/// 2. A placeholder inside Claude Code's five-minute refresh window: Claude
///    Code refreshes it before its first request; the proxy answers with a
///    one-year placeholder carrying the login's scopes, and Claude Code
///    keeps its subscription login.
///
/// The simulated token endpoint never sees the placeholder, every grant it
/// sees is the proxy's and rotates, and no token it issued reaches the
/// device. The device's home is temporary: this host's own `~/.claude` and
/// login Keychain are never read.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_code_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider() {
    real_claude_runs_on_a_held_login(true).await;
}

/// G2 and G3 on macOS: the real Claude Code on the held login, trusting the
/// proxy's CA per process (`NODE_EXTRA_CA_CERTS`, which Bun honours; the CA
/// is not in the macOS trust settings). Claude Code tries the Keychain item
/// named for its session-scoped secure-storage directory first and reads the
/// placeholder file; it reaches the Keychain only through a `security`
/// stand-in ([`claude_keychain_stand_in`]) that answers "not found" and
/// refuses writes, so the operator's login Keychain is never read or
/// written, and the run checks that Claude Code attempted no write. The run
/// uses the one-year placeholder and forces no refresh: a device-side
/// refresh on macOS would store the placeholder answer in the Keychain,
/// which the stand-in refuses, and how Claude Code then falls back is not
/// what this check is about.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_macos_real_claude_code_runs_on_a_held_login_trusting_the_proxy_ca_per_process() {
    real_claude_runs_on_a_held_login(false).await;
}

/// The body of [`e2e_real_claude_code_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`] (and of its macOS counterpart).
async fn real_claude_runs_on_a_held_login(device_refresh: bool) {
    let Some((claude, version)) = real_claude() else {
        return;
    };
    let mut log = TestLog::new("e2e_real_claude_code_runs_on_a_held_login");
    log.line(format!("claude: {} ({version})", claude.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(2)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "claude", CLAUDE_ANSWER_TEXT, 8).await;
    sim.set_anthropic_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);

    if !device_refresh {
        // The one-year placeholder alone: Claude Code never refreshes on the
        // device, while the proxy refreshes the held login when it is due.
        // On macOS Claude Code runs with the Keychain stand-in.
        #[cfg(target_os = "macos")]
        let (stand_in_path, stand_in_calls) = claude_keychain_stand_in(work.path());
        #[allow(unused_mut)]
        let mut env = CLAUDE_HERMETIC_ENV.to_vec();
        #[cfg(target_os = "macos")]
        env.push(("PATH", stand_in_path.as_str()));
        sleep(Duration::from_secs(3)).await;
        // Two sessions on the same held login (decision Q43): both use the
        // one secure-storage directory, so Claude Code names one Keychain
        // item for both, which is the item a refresh would write.
        let mut launched = None;
        for run in ["claude-held", "claude-held-again"] {
            let inferences_before = sim.inferences().len();
            let this = launch(&device, "claude", HELD_CLAUDE, &claude, run, &env, &mut log).await;
            check_claude_turn(&mut log, &sim, &this, run, inferences_before);
            launched = Some(this);
        }
        let launched = launched.expect("launched");
        #[cfg(target_os = "macos")]
        {
            let items = check_claude_keychain_calls(&mut log, &stand_in_calls, true);
            let distinct: std::collections::BTreeSet<&String> = items.iter().collect();
            log.check(
                distinct.len() == 1
                    && distinct.iter().all(|item| item.as_str() != "Claude Code-credentials"),
                format!(
                    "both sessions named one Keychain item of their own, never the operator's \
                     (`Claude Code-credentials`), so no item accumulates per session: \
                     {distinct:?}"
                ),
            );
        }
        log_records(&mut log, &sim, &proxy);
        log.check(
            sim.grants().iter().all(|grant| grant.outcome == "rotated"),
            "the proxy's refreshes of the held login rotated without reuse",
        );
        log.check(
            auth_host_requests(&proxy, "platform.claude.com", chrono::DateTime::UNIX_EPOCH)
                .is_empty(),
            "Claude Code did not refresh its one-year placeholder on the device",
        );
        let (_, login) = launched_claude_placeholder(&device, &mut log);
        log.check(
            ah_credentials::held_placeholder::is_placeholder_login(
                ah_credentials::AgentSoftware::Claude,
                &login,
            ),
            format!("Claude Code ran with the placeholder login: {login}"),
        );
        assert_no_issued_token_on_device(
            &mut log,
            &sim,
            &[
                &device.relay_out,
                &device.home,
                &device.ah_home,
                &device.state,
            ],
            &format!("{}\n{}", launched.stdout, launched.stderr),
        );
        return;
    }

    // --- 1. A forced 401 with the one-year placeholder, launched with an
    // `apiKeyHelper` in the local project settings and Claude Code routing variables
    // exported (decision Q44): the launch disables both, or the turn
    // fails (routing) or never refreshes its login (helper).
    sim.force_401(Style::Claude);
    write_claude_api_key_helper(&device);
    let mut env = CLAUDE_HERMETIC_ENV.to_vec();
    env.extend_from_slice(CLAUDE_ROUTING_ENV);
    // The stored access token falls due, so the proxy also refreshes before
    // the first request.
    sleep(Duration::from_secs(3)).await;
    let launched = launch(
        &device,
        "claude",
        HELD_CLAUDE,
        &claude,
        "claude-401",
        &env,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    check_claude_turn(&mut log, &sim, &launched, "claude-401", 0);
    let requests = claude_model_requests(&sim, 0);
    log.check(
        requests.iter().any(|(status, _, _)| *status == 401),
        "the forced 401 reached Claude Code",
    );
    log.check(
        requests.last().is_some_and(|(status, generation, _)| {
            *status == 200 && generation.is_some_and(|(used, newest)| used == newest)
        }),
        format!(
            "Claude Code's final request carried the proxy's current access token: {requests:?}"
        ),
    );
    let grants = sim.grants();
    log.check(
        grants.iter().filter(|grant| grant.outcome == "rotated").count() >= 2,
        "the proxy refreshed the held login (when due and after the 401)",
    );
    log.check(
        grants
            .iter()
            .all(|grant| grant.presented != PLACEHOLDER && grant.outcome == "rotated"),
        "no grant carried the placeholder, and none was refused or reused",
    );
    let refreshes = auth_host_requests(&proxy, "platform.claude.com", chrono::DateTime::UNIX_EPOCH);
    log.line(format!("platform.claude.com after the 401: {refreshes:?}"));
    log.check(
        !refreshes.is_empty()
            && refreshes.iter().all(|(method, path, status)| {
                method == "POST" && path == "/v1/oauth/token" && *status == 200
            }),
        format!(
            "Claude Code recovered from the 401 with its own refresh grant, which the proxy \
             answered: {refreshes:?}"
        ),
    );
    log.check(
        proxy.output().contains("answered a device agent's placeholder refresh"),
        "the proxy log records the placeholder refresh it answered",
    );
    log.check(
        !sim.inferences()
            .iter()
            .any(|record| record.authorization.contains(CLAUDE_HELPER_KEY)),
        "the apiKeyHelper's key never reached the API",
    );
    let (first_dir, login) = launched_claude_placeholder(&device, &mut log);
    log.check(
        ah_credentials::held_placeholder::is_placeholder_login(
            ah_credentials::AgentSoftware::Claude,
            &login,
        ) && login["claudeAiOauth"]["subscriptionType"] == "max"
            && login["claudeAiOauth"]["scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.contains(&json!("user:inference"))),
        format!("Claude Code kept its placeholder subscription login: {login}"),
    );

    // --- 2. A placeholder inside Claude Code's refresh window.
    let second_work = work.path().join("second-backend");
    std::fs::create_dir_all(&second_work).expect("second backend dir");
    let backend =
        CloudCodeBackend::start_for(&second_work, &mut log, "claude", CLAUDE_ANSWER_TEXT, 8).await;
    sim.set_anthropic_backend(&backend.url());
    let since = chrono::Utc::now();
    let grants_before = sim.grants().len();
    let inferences_before = sim.inferences().len();
    let mut env = CLAUDE_HERMETIC_ENV.to_vec();
    env.push(("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "120"));
    let launched = launch(
        &device,
        "claude",
        HELD_CLAUDE,
        &claude,
        "claude-near-expiry",
        &env,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    check_claude_turn(
        &mut log,
        &sim,
        &launched,
        "claude-near-expiry",
        inferences_before,
    );
    let refreshes = auth_host_requests(&proxy, "platform.claude.com", since);
    log.check(
        !refreshes.is_empty()
            && refreshes.iter().all(|(method, path, status)| {
                method == "POST" && path == "/v1/oauth/token" && *status == 200
            }),
        format!(
            "Claude Code refreshed its near-expiry placeholder through the proxy: {refreshes:?}"
        ),
    );
    log.check(
        sim.grants()
            .iter()
            .skip(grants_before)
            .all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder grant never reached the simulated provider",
    );
    let (second_dir, login) = launched_claude_placeholder(&device, &mut log);
    log.check(
        second_dir == first_dir,
        "the second session reused the secure-storage directory of the first",
    );
    let oauth = &login["claudeAiOauth"];
    log.check(
        oauth["refreshToken"] == PLACEHOLDER
            && oauth["expiresAt"].as_i64().is_some_and(|expires| {
                expires > (chrono::Utc::now() + chrono::Duration::days(300)).timestamp_millis()
            })
            && oauth["scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.contains(&json!("user:inference"))),
        format!(
            "Claude Code stored the proxy's one-year placeholder answer with the login's scopes: \
             {login}"
        ),
    );
    let stored = proxy.stored_login(HELD_CLAUDE).await;
    log.check(
        stored["claudeAiOauth"]["refreshToken"].as_str() != Some(PLACEHOLDER),
        "the proxy host's held login was never replaced by the placeholder",
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// The credential variables a device's Claude Code may read, as the
/// wrapper of [`claude_env_reporter`] records them.
const CLAUDE_REPORTED_VARS: [&str; 3] = [
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// A wrapper around the real Claude Code that appends, per run, which of
/// [`CLAUDE_REPORTED_VARS`] its environment holds and their values (the
/// remote-mode placeholders, or nothing: a remote-mode device never holds
/// the account's credential, which the checks below also assert) to a
/// report, then `exec`s the real binary with its arguments unchanged, so
/// what runs is the real Claude Code. Justification: the property under
/// test includes which variable carries the placeholder, which the process
/// environment alone shows. Returns the wrapper and the report.
fn claude_env_reporter(dir: &Path, claude: &Path) -> (PathBuf, PathBuf) {
    let report = dir.join("claude-env-report.txt");
    let script = dir.join("claude-env-reporter");
    let mut lines = String::from("#!/bin/sh\n");
    lines.push_str(&format!(
        "case \"$1\" in --version|-v) exec {claude} \"$@\" ;; esac\n",
        claude = shell_words::quote(&claude.to_string_lossy())
    ));
    lines.push_str(&format!(
        "echo run >> {report}\n",
        report = shell_words::quote(&report.to_string_lossy())
    ));
    for var in CLAUDE_REPORTED_VARS {
        lines.push_str(&format!(
            "if [ \"${{{var}+set}}\" = set ]; then echo \"{var}=${var}\" >> {report}; fi\n",
            report = shell_words::quote(&report.to_string_lossy())
        ));
    }
    // Claude Code's auto-updater switch (decision Q104), apart from the
    // credential variables: [`updater_report`].
    lines.push_str(&format!(
        "echo \"DISABLE_AUTOUPDATER=${{DISABLE_AUTOUPDATER-unset}}\" >> {updater}\n",
        updater = shell_words::quote(&updater_report(&report).to_string_lossy())
    ));
    lines.push_str(&format!(
        "exec {claude} \"$@\"\n",
        claude = shell_words::quote(&claude.to_string_lossy())
    ));
    ah_test_process_tree::write_executable(&script, lines).expect("claude wrapper");
    (script, report)
}

/// Where [`claude_env_reporter`] records, per run, the value of
/// `DISABLE_AUTOUPDATER` (or `unset`).
fn updater_report(report: &Path) -> PathBuf {
    report.with_extension("updater")
}

/// Whether the last run [`claude_env_reporter`] recorded had Claude Code's
/// auto-updater disabled (`DISABLE_AUTOUPDATER=1`).
fn reported_updater_disabled(report: &Path) -> bool {
    std::fs::read_to_string(updater_report(report))
        .unwrap_or_default()
        .lines()
        .last()
        == Some("DISABLE_AUTOUPDATER=1")
}

/// The credential variables of the last run [`claude_env_reporter`]
/// recorded, by name.
fn reported_claude_env(report: &Path) -> HashMap<String, String> {
    let text = std::fs::read_to_string(report).unwrap_or_default();
    let last = text.rsplit("run\n").next().unwrap_or_default();
    last.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// Run the real Claude Code on the static `account` (an API key or a setup
/// token whose value is `secret`) and check its turn: the proxy presents the
/// account's credential, nothing refreshes, and the credential never reaches
/// the device. On the API key the device's Claude Code runs in API-key mode
/// with the remote-mode placeholder in `ANTHROPIC_AUTH_TOKEN`; on the setup
/// token in subscription mode with the placeholder in
/// `CLAUDE_CODE_OAUTH_TOKEN` and no other credential variable (Q99).
async fn run_real_claude_static(account: &str, run: &str, secret: &str) {
    let Some((real, version)) = real_claude() else {
        return;
    };
    let mut log = TestLog::new(&format!("e2e_real_claude_{run}"));
    log.line(format!("claude: {} ({version})", real.display()));
    let work = tempfile::tempdir().expect("work");
    let (claude, env_report) = claude_env_reporter(work.path(), &real);
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "claude", CLAUDE_ANSWER_TEXT, 8).await;
    sim.set_anthropic_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let mut env = CLAUDE_HERMETIC_ENV.to_vec();
    #[cfg(target_os = "macos")]
    let (stand_in_path, stand_in_calls) = claude_keychain_stand_in(work.path());
    #[cfg(target_os = "macos")]
    env.push(("PATH", stand_in_path.as_str()));
    // An exported key and setup token on the device are scrubbed (Q12).
    env.push((
        "ANTHROPIC_API_KEY",
        "sk-ant-api03-fake-operator-exported-key",
    ));
    env.push((
        "CLAUDE_CODE_OAUTH_TOKEN",
        "sk-ant-oat01-fake-operator-exported",
    ));
    let launched = launch(&device, "claude", account, &claude, run, &env, &mut log).await;
    // In API-key mode Claude Code may not consult the Keychain at all.
    #[cfg(target_os = "macos")]
    check_claude_keychain_calls(&mut log, &stand_in_calls, false);
    log_records(&mut log, &sim, &proxy);
    check_claude_turn(&mut log, &sim, &launched, run, 0);
    log.check(
        sim.grants().is_empty(),
        "nothing refreshed: the account is static",
    );
    log.check(
        placeholder_homes(&device).is_empty(),
        "no placeholder login was written: the account is not held",
    );
    let requests = claude_model_requests(&sim, 0);
    log.check(
        requests
            .iter()
            .all(|(_, _, authorization)| !authorization.contains("fake-operator-exported")),
        "the operator's exported credentials never reached the API",
    );
    // Which variable carried the placeholder (Q99): the setup token's is a
    // subscription token, the API key's a third-party API credential.
    let agent_env = reported_claude_env(&env_report);
    log.line(format!(
        "{run}: the device's Claude Code credential variables: {agent_env:?}"
    ));
    let subscription = secret == CLAUDE_SETUP_TOKEN;
    let expected: HashMap<String, String> = [(
        if subscription {
            "CLAUDE_CODE_OAUTH_TOKEN"
        } else {
            "ANTHROPIC_AUTH_TOKEN"
        }
        .to_string(),
        PLACEHOLDER.to_string(),
    )]
    .into_iter()
    .collect();
    log.check(
        agent_env == expected,
        format!(
            "{run}: Claude Code ran with the placeholder in {:?} and no other credential \
             variable: {agent_env:?}",
            expected.keys().collect::<Vec<_>>()
        ),
    );
    if subscription {
        log.check(
            requests.iter().any(|(status, _, authorization)| {
                *status == 200 && authorization == &format!("Bearer {CLAUDE_SETUP_TOKEN}")
            }),
            format!("{run}: the proxy swapped the placeholder for the setup token: {requests:?}"),
        );
    }
    let dirs: [&Path; 4] = [
        &device.relay_out,
        &device.home,
        &device.ah_home,
        &device.state,
    ];
    let mut found = Vec::new();
    for file in files_under(&dirs) {
        if std::fs::read(&file).is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(secret))
        {
            found.push(file);
        }
    }
    log.check(
        found.is_empty() && !launched.stdout.contains(secret) && !launched.stderr.contains(secret),
        format!("the proxy host's credential is nowhere on the device: {found:?}"),
    );
}

/// G2: the real Claude Code on the proxy host's Anthropic API key: its
/// requests carry the key upstream (`x-api-key`), never the placeholder.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_code_runs_on_a_proxy_api_key_account() {
    run_real_claude_static(CLAUDE_KEY_ACCOUNT, "claude-api-key", CLAUDE_KEY).await;
}

/// G3 on macOS: the same run, trusting the proxy's CA per process.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_macos_real_claude_code_runs_on_a_proxy_api_key_account() {
    run_real_claude_static(CLAUDE_KEY_ACCOUNT, "claude-api-key", CLAUDE_KEY).await;
}

/// G2: the real Claude Code on a minted setup token the proxy host stores:
/// its requests carry the token upstream as a bearer with the OAuth beta.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_code_runs_on_a_proxy_setup_token_account() {
    run_real_claude_static(
        CLAUDE_SETUP_ACCOUNT,
        "claude-setup-token",
        CLAUDE_SETUP_TOKEN,
    )
    .await;
}

/// G3 on macOS: the same run, trusting the proxy's CA per process.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_macos_real_claude_code_runs_on_a_proxy_setup_token_account() {
    run_real_claude_static(
        CLAUDE_SETUP_ACCOUNT,
        "claude-setup-token",
        CLAUDE_SETUP_TOKEN,
    )
    .await;
}

// ---------------------------------------------------------------------------
// The real Claude Code TUI on a static account, with the caller's HOME
// ---------------------------------------------------------------------------

/// Start the private tmux server for one real-TUI run (`common/private_tmux.rs`:
/// its own socket and `TMUX_TMPDIR`, no configuration, killed on drop or
/// when the test process dies), its 160 x 45 pane running `bash script`.
/// `short_dir` holds the server's socket, whose path must stay within the
/// `sun_path` limit (a short directory under `/tmp`).
fn start_tui_tmux(short_dir: &Path, script: &Path) -> private_tmux::PrivateTmux {
    private_tmux::PrivateTmux::start_running(
        &short_dir.join("tmux"),
        "tui",
        &[std::ffi::OsStr::new("bash"), script.as_os_str()],
        160,
        45,
    )
}

/// The screen of `tmux` once `done` holds for it, within `limit`; `None`
/// after it. Every screen seen goes to `seen`. Async (unlike
/// `PrivateTmux::wait_until`), so the servers of this test keep running on
/// the runtime meanwhile.
async fn wait_for_screen(
    tmux: &private_tmux::PrivateTmux,
    seen: &mut String,
    limit: Duration,
    done: impl Fn(&str) -> bool,
) -> Option<String> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let screen = tmux.screen();
        seen.push_str(&screen);
        if done(&screen) {
            return Some(screen);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        sleep(Duration::from_millis(250)).await;
    }
}

/// Claude Code's banner label for a session it does not count as a claude.ai
/// subscriber (Claude Code 2.1.300).
const API_BILLING_LABEL: &str = "API Usage Billing";
/// The start of Claude Code's notice when another auth source takes
/// precedence over a claude.ai login whose scopes include
/// `user:mcp_servers`.
const CONNECTORS_DISABLED_NOTICE: &str = "connectors are disabled";

/// The user's own claude.ai login on the device, as Claude Code stores it:
/// a fake test value with `user:mcp_servers`, so Claude Code would warn that
/// its connectors are disabled if another auth source outranked it. It is
/// never presented upstream as itself: every request is the account's.
fn seed_device_claude_login(device: &Device) {
    let expires_ms = (chrono::Utc::now() + chrono::Duration::days(365)).timestamp_millis();
    let claude_dir = device.home.join(".claude");
    std::fs::create_dir_all(&claude_dir).expect("claude dir");
    std::fs::write(
        claude_dir.join(".credentials.json"),
        json!({ "claudeAiOauth": {
            "accessToken": "sk-ant-oat01-fake-device-users-own-login",
            "refreshToken": "sk-ant-ort01-fake-device-users-own-refresh",
            "expiresAt": expires_ms,
            "scopes": ["user:inference", "user:profile", "user:sessions:claude_code",
                       "user:mcp_servers", "user:file_upload"],
            "subscriptionType": "max",
        }})
        .to_string(),
    )
    .expect("device login");
    let mut projects = serde_json::Map::new();
    projects.insert(
        device.work.to_string_lossy().into_owned(),
        json!({ "hasTrustDialogAccepted": true, "hasCompletedProjectOnboarding": true }),
    );
    std::fs::write(
        device.home.join(".claude.json"),
        json!({
            "numStartups": 3,
            "hasCompletedOnboarding": true,
            "lastOnboardingVersion": "2.1.300",
            "theme": "dark",
            "bypassPermissionsModeAccepted": true,
            "autoUpdates": false,
            "fullscreenUpsellSeenCount": 3,
            "fullscreenDownsellSeenCount": 5,
            "projects": projects,
        })
        .to_string(),
    )
    .expect("device .claude.json");
}

/// The `ai --ah-lite claude` composition, interactive, with the caller's
/// HOME (`--home-isolation host`; `_AH_TEST_HOME` makes the device's
/// temporary HOME the caller's, never the real one), on `account`, as a
/// script for the private tmux pane. Only the variables named here reach
/// it (`env -i`).
fn host_home_tui_script(
    device: &Device,
    root: &Path,
    claude: &Path,
    account: &str,
    runtime: &Path,
    claude_env: &[(&str, &str)],
) -> PathBuf {
    let quote = |value: &str| shell_words::quote(value).into_owned();
    let path = |value: &Path| quote(&value.to_string_lossy());
    let mut vars: Vec<(String, String)> = vec![
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("TERM".into(), "xterm-256color".into()),
        ("HOME".into(), device.home.display().to_string()),
        ("_AH_TEST_HOME".into(), device.home.display().to_string()),
        (
            "XDG_CONFIG_HOME".into(),
            device.home.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME".into(),
            device.home.join(".local/share").display().to_string(),
        ),
        (
            "XDG_CACHE_HOME".into(),
            device.home.join(".cache").display().to_string(),
        ),
        ("XDG_STATE_HOME".into(), device.state.display().to_string()),
        ("XDG_RUNTIME_DIR".into(), runtime.display().to_string()),
        ("AH_HOME".into(), device.ah_home.display().to_string()),
        (
            "AH_LLM_API_PROXY_BIN".into(),
            ah_test_paths::require_executable("llm-api-proxy").display().to_string(),
        ),
        (
            "AH_REQUEST_CAPTURE_OUT_DIR".into(),
            device.relay_out.display().to_string(),
        ),
        ("AH_CLAUDE_BINARY".into(), claude.display().to_string()),
        ("AH_LOG_LEVEL".into(), "info".into()),
    ];
    for name in ["USER", "LOGNAME", "AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"] {
        if let Ok(value) = std::env::var(name) {
            vars.push((name.into(), value));
        }
    }
    if let Some(shim) = ah_test_paths::find_shared_library("ah_command_trace_shim") {
        vars.push(("AH_CMDTRACE_SHIM_PATH".into(), shim.display().to_string()));
    }
    vars.extend(
        claude_env
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
    );
    let assignments: Vec<String> =
        vars.iter().map(|(name, value)| format!("{name}={}", quote(value))).collect();
    let script = format!(
        "#!/usr/bin/env bash\ncd {work}\nenv -i {vars} {ah} claude --no-sandbox --working-copy \
         in-place --fs-snapshots disable --home-isolation host --account {account} -- \
         --dangerously-skip-permissions 2>{stderr}\necho \"AH-EXITED $?\"\nsleep 600\n",
        work = path(&device.work),
        vars = assignments.join(" "),
        ah = path(Path::new(env!("CARGO_BIN_EXE_ah"))),
        account = quote(account),
        stderr = path(&root.join(format!("{account}-ah.stderr"))),
    );
    let file = root.join(format!("{account}-tui.sh"));
    std::fs::write(&file, script).expect("tui script");
    file
}

/// What a real-TUI run on one account showed.
struct TuiRun {
    /// The screen once Claude Code's composer was up.
    banner: String,
    /// Every screen captured during the run.
    seen: String,
    /// The credential variables Claude Code ran with.
    agent_env: HashMap<String, String>,
    /// The relay's tunnel log (decision Q104): one JSON line per request it
    /// answered.
    tunnels: Vec<Value>,
    /// Whether Claude Code ran with `DISABLE_AUTOUPDATER=1`.
    updater_disabled: bool,
}

/// Run the real Claude Code TUI through `ah claude` (the `ai --ah-lite`
/// composition) in a private tmux pane on `account`, with the device's
/// temporary HOME as the caller's HOME and the user's own claude.ai login in
/// it; wait for the composer and watch the screen for `settle`. With
/// `prompt`, submit it and wait for the simulated answer.
#[allow(clippy::too_many_arguments)]
async fn run_real_claude_tui(
    log: &mut TestLog,
    work: &Path,
    real: &Path,
    server: &Server,
    proxy: &Proxy,
    account: &str,
    prompt: Option<&str>,
    claude_env: &[(&str, &str)],
) -> TuiRun {
    let device = Device::new(server, proxy);
    // The real Claude Code runs with `--home-isolation host`, so its HOME is
    // the device's: a temporary directory, never the operator's home, whose
    // `~/.claude` and `~/.claude.json` it would otherwise read and write.
    let operator_home = std::env::var_os("HOME").map(PathBuf::from);
    assert!(
        device.home.starts_with(std::env::temp_dir())
            && operator_home.as_deref().is_none_or(|home| !home.starts_with(&device.home)),
        "the real Claude Code's HOME must be a temporary directory: {}",
        device.home.display()
    );
    seed_device_claude_login(&device);
    let root = work.join(format!("tui-{account}"));
    std::fs::create_dir_all(&root).expect("tui root");
    let (claude, env_report) = claude_env_reporter(&root, real);
    let runtime = tempfile::Builder::new().prefix("ahq98").tempdir_in("/tmp").expect("runtime");
    let script = host_home_tui_script(&device, &root, &claude, account, runtime.path(), claude_env);
    let tmux = start_tui_tmux(runtime.path(), &script);
    let mut seen = String::new();
    let composer =
        |screen: &str| screen.contains("bypass permissions") || screen.contains("AH-EXITED");
    let Some(banner) = wait_for_screen(&tmux, &mut seen, STEP_TIMEOUT, composer).await else {
        log.fail(format!(
            "{account}: Claude Code's composer never appeared; screen:\n{}\nah stderr:\n{}",
            tmux.screen(),
            std::fs::read_to_string(root.join(format!("{account}-ah.stderr"))).unwrap_or_default()
        ));
    };
    log.line(format!("== {account}: the banner\n{banner}"));
    // The evidence a reviewer reads in the run's output: the banner as the
    // terminal showed it.
    eprintln!("== {account}: the banner\n{banner}");
    log.check(
        !banner.contains("AH-EXITED"),
        format!("{account}: the session is running"),
    );
    // Startup notices (the connectors one among them) arrive after the first
    // screen; watch for a while.
    let _ = wait_for_screen(&tmux, &mut seen, Duration::from_secs(8), |_| false).await;
    if let Some(prompt) = prompt {
        tmux.keys(&["-l", prompt]);
        sleep(Duration::from_millis(500)).await;
        tmux.keys(&["Enter"]);
        let answered = wait_for_screen(&tmux, &mut seen, STEP_TIMEOUT, |screen| {
            screen.contains(CLAUDE_ANSWER_TEXT)
        })
        .await;
        log.line(format!("== {account}: after the prompt\n{}", tmux.screen()));
        log.check(
            answered.is_some(),
            format!("{account}: the simulated answer reached the TUI"),
        );
    }
    let agent_env = reported_claude_env(&env_report);
    log.line(format!(
        "{account}: Claude Code's credential variables: {agent_env:?}"
    ));
    let tunnels = relay_tunnel_log(&device);
    let updater_disabled = reported_updater_disabled(&env_report);
    log.line(format!("{account}: the relay's tunnel log: {tunnels:?}"));
    TuiRun {
        banner,
        seen,
        agent_env,
        tunnels,
        updater_disabled,
    }
}

/// Decision Q99, with the real Claude Code TUI (FC4 UXFIX 4): `ah claude
/// --no-sandbox --working-copy in-place --fs-snapshots disable
/// --home-isolation host` in remote mode, interactive in a private tmux
/// pane, the caller's HOME holding the user's own claude.ai login (with
/// `user:mcp_servers`).
///
/// - On the proxy host's **setup token** Claude Code runs in subscription
///   mode on the placeholder `CLAUDE_CODE_OAUTH_TOKEN`: its banner never
///   says "API Usage Billing", no "claude.ai connectors are disabled" notice
///   appears, and a submitted prompt is answered through the proxy, whose
///   upstream request carries the setup token, never the placeholder or the
///   user's own login.
/// - On the proxy host's **API key** the session is API usage: the banner
///   says "API Usage Billing" (the placeholder stays in
///   `ANTHROPIC_AUTH_TOKEN`), and the notice appears, which shows that the
///   setup-token checks above would see it.
///
/// Mocks: as for every test of this file (the rotating provider and the
/// test server behind it); the agent and `ah` are real.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_tui_on_a_proxy_setup_token_shows_a_subscription_session() {
    let name = "e2e_real_claude_tui_on_a_proxy_setup_token_shows_a_subscription_session";
    let Some((real, version)) = real_claude() else {
        return;
    };
    if !Command::new("tmux")
        .arg("-V")
        .reliable_output()
        .is_ok_and(|output| output.status.success())
    {
        missing_agent(&format!("{name}: tmux is not installed"));
        return;
    }
    let mut log = TestLog::new(name);
    log.line(format!("claude: {} ({version})", real.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "claude", CLAUDE_ANSWER_TEXT, 8).await;
    sim.set_anthropic_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;

    let subscription = run_real_claude_tui(
        &mut log,
        work.path(),
        &real,
        &server,
        &proxy,
        CLAUDE_SETUP_ACCOUNT,
        Some("Reply with one short sentence."),
        CLAUDE_HERMETIC_ENV,
    )
    .await;
    log.check(
        !subscription.seen.contains(API_BILLING_LABEL),
        "setup token: the banner never says \"API Usage Billing\"",
    );
    log.check(
        !subscription.seen.contains(CONNECTORS_DISABLED_NOTICE),
        "setup token: no \"claude.ai connectors are disabled\" notice",
    );
    log.check(
        subscription.banner.contains("Claude API"),
        "setup token: the banner names the subscription token's plan as Claude Code does for a \
         setup token (\"Claude API\")",
    );
    log.check(
        subscription.agent_env
            == [(
                "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                PLACEHOLDER.to_string(),
            )]
            .into_iter()
            .collect::<HashMap<_, _>>(),
        format!(
            "setup token: Claude Code ran on the placeholder subscription token alone: {:?}",
            subscription.agent_env
        ),
    );
    let requests = claude_model_requests(&sim, 0);
    log.line(format!(
        "setup token: model requests upstream: {requests:?}"
    ));
    log.check(
        !requests.is_empty()
            && requests.iter().all(|(status, _, authorization)| {
                *status == 200 && authorization == &format!("Bearer {CLAUDE_SETUP_TOKEN}")
            }),
        "setup token: every model request reached the provider with the setup token, never the \
         placeholder or the user's own login",
    );
    let sent = sim.inferences().len();

    let api_key = run_real_claude_tui(
        &mut log,
        work.path(),
        &real,
        &server,
        &proxy,
        CLAUDE_KEY_ACCOUNT,
        None,
        CLAUDE_HERMETIC_ENV,
    )
    .await;
    log.check(
        api_key.banner.contains(API_BILLING_LABEL),
        "API key: the banner says \"API Usage Billing\"",
    );
    log.check(
        api_key.seen.contains(CONNECTORS_DISABLED_NOTICE),
        "API key: the connectors notice appears (the setup-token check is not vacuous)",
    );
    log.check(
        api_key.agent_env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str) == Some(PLACEHOLDER)
            && !api_key.agent_env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"),
        format!(
            "API key: Claude Code ran on the placeholder API credential: {:?}",
            api_key.agent_env
        ),
    );
    log.check(
        sim.inferences().iter().skip(sent).all(|record| {
            !record.authorization.contains("fake-device-users-own-login")
                && !record.authorization.contains(PLACEHOLDER)
        }),
        "API key: nothing upstream carried the user's own login or the placeholder",
    );
}

// ---------------------------------------------------------------------------
// The default Linux sandbox, with the proxy named by this host's name service
// (FC8, decision Q93)
// ---------------------------------------------------------------------------

/// The name the device knows the proxy host by in the sandboxed real-agent
/// runs: one only this host's name service resolves, as an enrolled device
/// knows its proxy host by a `.local` mDNS name (`.test` is reserved, RFC
/// 6761 § 6.2).
#[cfg(target_os = "linux")]
const HOST_RESOLVED_NAME: &str = "remote-llm-proxy.test";

/// The private name service of the sandboxed real-agent runs, when the
/// Linux namespace sandbox can run under it here; otherwise the test is
/// skipped with the reason (it needs nested unprivileged user namespaces,
/// `unshare` and a delegated cgroup, as every sandboxed-launch test does).
#[cfg(target_os = "linux")]
async fn sandbox_host_names() -> Option<HostNames> {
    let names = HostNames::new(&[(HOST_RESOLVED_NAME, std::net::Ipv4Addr::LOCALHOST.into())]);
    match sandbox_available_under(&names, Path::new(env!("CARGO_BIN_EXE_ah"))).await {
        Ok(()) => Some(names),
        Err(reason) => {
            let reason = format!(
                "the local sandbox cannot start under a private name service on this host \
                 ({reason})"
            );
            let test = ci_skip_tracker::current_test_name();
            println!("SKIPPED {test}: {reason}");
            ci_skip_tracker::record_skipped_test(&test, &reason);
            None
        }
    }
}

/// FC8, decision Q93: the real Claude Code, launched the default way (`ah
/// claude`, in the Linux namespace sandbox) in remote mode, on a proxy the
/// device knows by a name only this host's name service resolves. Before
/// Q93 the relay, inside the sandbox, could not reach the proxy and answered
/// Claude Code `502` (`ERR_PROXY_TUNNEL`, or with Claude Code 2.1.272 `API
/// Error: 502 the remote LLM proxy could not be reached`); `--no-sandbox`
/// worked.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_code_runs_in_the_default_sandbox_on_a_proxy_named_by_this_hosts_name_service()
 {
    let Some((claude, version)) = real_claude() else {
        return;
    };
    let Some(names) = sandbox_host_names().await else {
        return;
    };
    let run = "claude-sandboxed";
    let mut log = TestLog::new("e2e_real_claude_code_runs_in_the_default_sandbox");
    log.line(format!("claude: {} ({version})", claude.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "claude", CLAUDE_ANSWER_TEXT, 8).await;
    sim.set_anthropic_backend(&backend.url());
    let proxy = Proxy::start_named(&server, &sim, HOST_RESOLVED_NAME, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let launched = launch_as(
        &device,
        "claude",
        CLAUDE_KEY_ACCOUNT,
        &claude,
        run,
        CLAUDE_HERMETIC_ENV,
        &[],
        Some(&names),
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    // Before Q93: `ERR_PROXY_TUNNEL`, or (Claude Code 2.1.272) `API Error: 502
    // the remote LLM proxy could not be reached`.
    let output = format!("{}{}", launched.stdout, launched.stderr);
    log.check(
        !output.contains("ERR_PROXY_TUNNEL") && !output.contains("proxy could not be reached"),
        "the relay in the sandbox reached the proxy for Claude Code's requests",
    );
    check_claude_turn(&mut log, &sim, &launched, run, 0);
    let mut found = Vec::new();
    for file in files_under(&[&device.relay_out, &device.home, &device.ah_home]) {
        if std::fs::read(&file)
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(CLAUDE_KEY))
        {
            found.push(file);
        }
    }
    log.check(
        found.is_empty()
            && !launched.stdout.contains(CLAUDE_KEY)
            && !launched.stderr.contains(CLAUDE_KEY),
        format!("the proxy host's credential is nowhere on the device: {found:?}"),
    );
}

/// FC8, decision Q93: the real agy, launched the default way (`ah agy`, in
/// the Linux namespace sandbox) in remote mode with the Google login the
/// proxy serves, on a proxy the device knows by a name only this host's name
/// service resolves. Before Q93 the relay, inside the sandbox, could not
/// reach the proxy and answered agy's first Cloud Code call `502`
/// (`loadCodeAssist: Bad Gateway`); `--no-sandbox` worked.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_agy_runs_in_the_default_sandbox_on_a_proxy_named_by_this_hosts_name_service() {
    let (agy, version) = match real_agent("AH_AGY_BINARY", "agy") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real agy CLI is unavailable: {reason}"));
            return;
        }
    };
    if major_minor(&version).is_none_or(|version| version < (1, 4)) {
        missing_agent(&format!(
            "the agy CLI at {} is {version:?}; the Google-login design was observed with agy \
             1.4.5 (set AH_AGY_BINARY to an agy 1.4 or newer)",
            agy.display()
        ));
        return;
    }
    let Some(names) = sandbox_host_names().await else {
        return;
    };
    let mut log = TestLog::new("e2e_real_agy_runs_in_the_default_sandbox");
    log.line(format!("agy: {} ({version})", agy.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let backend = CloudCodeBackend::start(work.path(), &mut log).await;
    sim.set_cloud_code_backend(&backend.url());
    let proxy = Proxy::start_named(&server, &sim, HOST_RESOLVED_NAME, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    // agy's OAuth client, scanned from the binary under test, as in
    // `e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`.
    let client = ah_agents::antigravity::agy_google_oauth_client_from_binary(&agy)
        .expect("the agy binary embeds a Google OAuth client secret");
    sim.set_google_client(&client.client_id, &client.client_secret_candidates);
    proxy.record_google_oauth_client(AGY_GOOGLE, &client).await;
    let seam = [("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")];
    let launched = launch_as(
        &device,
        "agy",
        AGY_GOOGLE,
        &agy,
        "agy-sandboxed",
        &seam,
        &[],
        Some(&names),
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        !launched.stdout.contains("Bad Gateway") && !launched.stderr.contains("Bad Gateway"),
        "the relay in the sandbox reached the proxy (no `502 Bad Gateway`)",
    );
    log.check(
        launched.status.success() && launched.stdout.contains(AGY_ANSWER_TEXT),
        format!(
            "the real agy completed its turn through the proxy from the sandbox ({})",
            launched.status
        ),
    );
    let requests: Vec<_> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.style == Style::Google)
        .collect();
    log.check(
        requests
            .iter()
            .any(|record| record.path.starts_with("/v1internal:") && record.status == 200),
        "agy's Cloud Code requests reached the simulated Cloud Code",
    );
}

// ---------------------------------------------------------------------------
// Cursor CLI (`specs/Remote-LLM-Proxy-Coverage.md` G7, decisions Q45-Q46)
// ---------------------------------------------------------------------------

/// The text the Cursor test server answers cursor-agent's turn with.
const CURSOR_ANSWER_TEXT: &str = "simulated cursor answer through the remote proxy";

/// The variables of a hermetic cursor-agent run: the relay refuses every
/// host the proxy does not intercept (cursor-agent's metrics and repository
/// hosts among them) instead of tunnelling it, and still logs each target.
/// The operator's own Cursor credentials are exported, and must reach
/// nothing.
const CURSOR_HERMETIC_ENV: &[(&str, &str)] = &[
    ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
    ("CURSOR_API_KEY", "key_fake_operator_exported_cursor_key"),
    (
        "CURSOR_AUTH_TOKEN",
        "fake-operator-exported-cursor-auth-token",
    ),
];

fn real_cursor() -> Option<(PathBuf, String)> {
    match real_agent("AH_CURSOR_BINARY", "cursor-agent") {
        Ok(found) => Some(found),
        Err(reason) => {
            missing_agent(&format!("the real cursor-agent is unavailable: {reason}"));
            None
        }
    }
}

/// Run the real cursor-agent (through `ah agent start --agent cursor-cli`)
/// on `account` and check what the simulated `api2.cursor.sh` saw and what
/// the device holds.
async fn run_real_cursor(account: &str, run: &str) {
    let Some((cursor_agent, version)) = real_cursor() else {
        return;
    };
    let mut log = TestLog::new(&format!("e2e_real_cursor_{run}"));
    log.line(format!(
        "cursor-agent: {} ({version})",
        cursor_agent.display()
    ));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let cursor = CursorSim::start(work.path(), Duration::from_secs(3600)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "cursor", CURSOR_ANSWER_TEXT, 4).await;
    cursor.set_backend(&backend.url());
    cursor.add_api_key(CURSOR_KEY);
    let login_token = cursor_provider::unsigned_jwt(json!({
        "sub": "sim-cursor-login",
        "exp": chrono::Utc::now().timestamp() + 30 * 24 * 3600,
    }));
    cursor.add_login_token(&login_token);
    let proxy = Proxy::start_with(
        &server,
        &sim,
        Some((&cursor, &login_token)),
        None,
        work.path(),
        &mut log,
    )
    .await;
    let device = Device::new(&server, &proxy);
    let launched = launch(
        &device,
        "cursor-cli",
        account,
        &cursor_agent,
        run,
        CURSOR_HERMETIC_ENV,
        &mut log,
    )
    .await;
    let exchanges = cursor.exchanges();
    let requests = cursor.requests();
    log.line(format!(
        "exchanges at Cursor: {:?}",
        exchanges.iter().map(|record| record.status).collect::<Vec<_>>()
    ));
    log.line(format!(
        "Cursor API requests: {:?}",
        requests
            .iter()
            .map(|record| format!("{} {} {}", record.method, record.path, record.status))
            .collect::<Vec<_>>()
    ));
    log.line(format!("proxy output:\n{}", proxy.output()));
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        launched.status.success(),
        format!("cursor-agent completed its turn ({})", launched.status),
    );
    log.check(
        launched.stdout.contains(CURSOR_ANSWER_TEXT),
        "cursor-agent printed the simulated answer",
    );
    log.check(
        requests
            .iter()
            .any(|record| record.path.starts_with("/agent.v1.AgentService/Run")),
        "the agent run reached the simulated api2.cursor.sh",
    );
    log.check(
        !requests.is_empty() && requests.iter().all(|record| record.status == 200),
        "every request that reached Cursor was served",
    );
    let issued = cursor.issued_tokens();
    if account == CURSOR_KEY_ACCOUNT {
        log.check(
            !exchanges.is_empty()
                && exchanges
                    .iter()
                    .all(|record| record.bearer == CURSOR_KEY && record.status == 200),
            "the proxy exchanged the proxy host's key; no device exchange reached Cursor",
        );
        log.check(
            requests.iter().all(|record| issued.contains(&record.bearer)),
            "every request carried the access token the proxy obtained",
        );
    } else {
        log.check(exchanges.is_empty(), "a login needs no exchange at Cursor");
        log.check(
            requests.iter().all(|record| record.bearer == login_token),
            "every request carried the login's stored access token",
        );
    }
    log.check(
        !requests.iter().any(|record| {
            record.bearer.contains(PLACEHOLDER)
                || ah_credentials::held_placeholder::is_placeholder_token(&record.bearer)
                || record.bearer.contains("operator_exported")
                || record.bearer.contains("operator-exported")
        }),
        "neither a placeholder nor the operator's exported credentials reached Cursor",
    );
    log.check(
        !tunnelled.iter().any(|host| host == "api2.cursor.sh"),
        "cursor-agent's API host was never tunnelled around the proxy",
    );
    let dirs: [&Path; 4] = [
        &device.relay_out,
        &device.home,
        &device.ah_home,
        &device.state,
    ];
    let output = format!("{}\n{}", launched.stdout, launched.stderr);
    for (label, secret) in [
        ("the Cursor API key", CURSOR_KEY),
        ("the Cursor login's access token", login_token.as_str()),
        ("the Cursor login's refresh token", CURSOR_LOGIN_REFRESH),
    ] {
        assert_absent_on_device(&mut log, label, secret, &dirs, &output);
    }
    for token in &issued {
        assert_absent_on_device(&mut log, "an exchanged Cursor token", token, &dirs, &output);
    }
}

/// G7 (decision Q45): the real cursor-agent, launched in remote mode on a
/// Cursor API key account of the proxy host, runs with the placeholder API
/// key in an in-memory credential store; its exchange of the placeholder is
/// answered by the proxy, the proxy exchanges the real key itself, and the
/// turn completes against the simulated `api2.cursor.sh` (forwarding to the
/// `llm-api-proxy test-server`'s Cursor protocol) with every request carrying
/// the token the proxy obtained, which never reaches the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_cursor_agent_runs_on_a_proxy_api_key_account() {
    run_real_cursor(CURSOR_KEY_ACCOUNT, "cursor-key").await;
}

/// G7 (decision Q46): the real cursor-agent on a Cursor login of the proxy
/// host: the same placeholder exchange, every request carrying the login's
/// stored access token, no custody, and neither the token nor the login's
/// refresh token on the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_cursor_agent_runs_on_a_proxy_login_account() {
    run_real_cursor(CURSOR_LOGIN_ACCOUNT, "cursor-login").await;
}

// ---------------------------------------------------------------------------
// Goose, Qwen Code and GitHub Copilot CLI (`specs/Remote-LLM-Proxy-Coverage.md`
// G9, decisions Q53-Q55)
// ---------------------------------------------------------------------------

/// The model the keyed provider lists and answers as.
const KEYED_MODEL: &str = "sim-model";
/// The answer the keyed provider gives every model request.
const KEYED_ANSWER_TEXT: &str = "simulated keyed-provider answer through the remote proxy";
/// The Goose OpenAI key account (static; decision Q53).
const GOOSE_OPENAI_ACCOUNT: &str = "goose-openai";
const GOOSE_OPENAI_KEY: &str = "sk-fake-proxy-host-goose-openai-key";
/// The Goose Anthropic key account.
const GOOSE_ANTHROPIC_ACCOUNT: &str = "goose-anthropic";
const GOOSE_ANTHROPIC_KEY: &str = "sk-ant-api03-fake-proxy-host-goose-key";
/// The Qwen Code key account on DashScope's default endpoint (decision Q54).
const QWEN_ACCOUNT: &str = "qwen-dashscope";
const QWEN_KEY: &str = "sk-fake-proxy-host-dashscope-key";
/// The Copilot account (decision Q55).
const COPILOT_ACCOUNT: &str = "copilot-main";

/// The fake `gho_` token of the Copilot account, assembled at run time so no
/// token-shaped literal is committed.
fn copilot_token() -> String {
    format!("{}{}", "gho_", "FakeProxyHostCopilotToken0123")
}

/// Every intercepted host of the G9 agents' accounts, routed to the keyed
/// provider.
const KEYED_HOSTS: &[&str] = &[
    "api.openai.com",
    "api.anthropic.com",
    "dashscope.aliyuncs.com",
    "api.githubcopilot.com",
];

/// One request the keyed provider received: its host, method, path, the
/// credential header it carried and that header's value.
#[derive(Debug, Clone)]
struct KeyedRecord {
    host: String,
    method: String,
    path: String,
    header: Option<String>,
    credential: String,
}

/// A simulated OpenAI-compatible, Anthropic and Copilot provider for the G9
/// agents (`support::ProviderSim` with its own answers): a request whose
/// credential header (`authorization: Bearer`, `x-api-key`) carries an
/// accepted key is answered (chat completions, streamed or not; Anthropic
/// messages; a one-model list), anything else `401`. Justification: a test
/// must never present a key to a real provider.
struct KeyedProvider {
    sim: support::ProviderSim,
    accounts: Vec<(ah_credentials::AgentSoftware, String, Value)>,
}

impl KeyedProvider {
    async fn start(work: &Path) -> Self {
        let keys: std::collections::HashSet<String> = [
            GOOSE_OPENAI_KEY.to_string(),
            GOOSE_ANTHROPIC_KEY.to_string(),
            QWEN_KEY.to_string(),
            copilot_token(),
        ]
        .into_iter()
        .collect();
        let dir = work.join("keyed-provider");
        std::fs::create_dir_all(&dir).expect("keyed provider dir");
        let sim = support::ProviderSim::start_with(
            &dir,
            Arc::new(move |request: &support::ObservedRequest| keyed_answer(&keys, request)),
        )
        .await;
        let accounts = vec![
            (
                ah_credentials::AgentSoftware::Goose,
                GOOSE_OPENAI_ACCOUNT.to_string(),
                json!({
                    "GOOSE_PROVIDER": "openai",
                    "OPENAI_API_KEY": GOOSE_OPENAI_KEY,
                    "GOOSE_MODEL": KEYED_MODEL,
                }),
            ),
            (
                ah_credentials::AgentSoftware::Goose,
                GOOSE_ANTHROPIC_ACCOUNT.to_string(),
                json!({
                    "GOOSE_PROVIDER": "anthropic",
                    "ANTHROPIC_API_KEY": GOOSE_ANTHROPIC_KEY,
                    "GOOSE_MODEL": KEYED_MODEL,
                }),
            ),
            (
                ah_credentials::AgentSoftware::Qwen,
                QWEN_ACCOUNT.to_string(),
                json!({
                    "OPENAI_API_KEY": QWEN_KEY,
                    "OPENAI_BASE_URL": "https://dashscope.aliyuncs.com/compatible-mode/v1",
                    "OPENAI_MODEL": KEYED_MODEL,
                }),
            ),
            (
                ah_credentials::AgentSoftware::Copilot,
                COPILOT_ACCOUNT.to_string(),
                ah_credentials::copilot_login::token_payload(&copilot_token()),
            ),
        ];
        Self { sim, accounts }
    }

    fn route_args(&self) -> Vec<String> {
        KEYED_HOSTS.iter().map(|host| self.sim.route_arg_for(host)).collect()
    }

    /// Every request received so far.
    fn records(&mut self) -> Vec<KeyedRecord> {
        self.sim.drain().iter().map(keyed_record).collect()
    }
}

/// The record of `request`.
fn keyed_record(request: &support::ObservedRequest) -> KeyedRecord {
    let mut line = request.request_line().split_whitespace();
    let method = line.next().unwrap_or_default().to_string();
    let path = line
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string();
    let (header, credential) = ["authorization", "x-api-key", "x-goog-api-key"]
        .into_iter()
        .find_map(|name| {
            request.header_values(name).into_iter().next().map(|value| {
                (
                    Some(name.to_string()),
                    value.strip_prefix("Bearer ").unwrap_or(&value).to_string(),
                )
            })
        })
        .unwrap_or((None, String::new()));
    KeyedRecord {
        host: request.header_values("host").into_iter().next().unwrap_or_default(),
        method,
        path,
        header,
        credential,
    }
}

/// The keyed provider's answer to `request` (see [`KeyedProvider`]).
fn keyed_answer(
    keys: &std::collections::HashSet<String>,
    request: &support::ObservedRequest,
) -> support::SimResponse {
    let record = keyed_record(request);
    let json_answer = |status: u16, body: Value| support::SimResponse {
        status,
        headers: vec![("content-type".into(), "application/json".into())],
        body: body.to_string().into_bytes(),
    };
    if !keys.contains(&record.credential) {
        return json_answer(401, json!({ "error": { "message": "invalid key" } }));
    }
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    let stream = body["stream"].as_bool().unwrap_or(false);
    let model = body["model"].as_str().unwrap_or(KEYED_MODEL).to_string();
    let event_stream = |events: Vec<String>| support::SimResponse {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: events.concat().into_bytes(),
    };
    if record.method == "POST" && record.path.ends_with("/chat/completions") {
        let usage = json!({ "prompt_tokens": 5, "completion_tokens": 5, "total_tokens": 10 });
        if stream {
            let chunk = |delta: Value, finish: Value, usage: Option<&Value>| {
                let mut chunk = json!({
                    "id": "chatcmpl-sim", "object": "chat.completion.chunk", "created": 1,
                    "model": model, "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
                });
                if let Some(usage) = usage {
                    chunk["usage"] = usage.clone();
                }
                format!("data: {chunk}\n\n")
            };
            return event_stream(vec![
                chunk(
                    json!({ "role": "assistant", "content": KEYED_ANSWER_TEXT }),
                    Value::Null,
                    None,
                ),
                chunk(json!({}), json!("stop"), Some(&usage)),
                "data: [DONE]\n\n".to_string(),
            ]);
        }
        return json_answer(
            200,
            json!({
                "id": "chatcmpl-sim", "object": "chat.completion", "created": 1, "model": model,
                "choices": [{ "index": 0, "message": { "role": "assistant", "content": KEYED_ANSWER_TEXT },
                              "finish_reason": "stop" }],
                "usage": usage,
            }),
        );
    }
    if record.method == "POST" && record.path == "/v1/messages" {
        let message = json!({
            "id": "msg_sim", "type": "message", "role": "assistant", "model": model,
            "content": [{ "type": "text", "text": KEYED_ANSWER_TEXT }],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": { "input_tokens": 5, "output_tokens": 5 },
        });
        if stream {
            let event = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n");
            let mut start = message.clone();
            start["content"] = json!([]);
            start["stop_reason"] = Value::Null;
            return event_stream(vec![
                event(
                    "message_start",
                    json!({ "type": "message_start", "message": start }),
                ),
                event(
                    "content_block_start",
                    json!({ "type": "content_block_start", "index": 0,
                            "content_block": { "type": "text", "text": "" } }),
                ),
                event(
                    "content_block_delta",
                    json!({ "type": "content_block_delta", "index": 0,
                            "delta": { "type": "text_delta", "text": KEYED_ANSWER_TEXT } }),
                ),
                event(
                    "content_block_stop",
                    json!({ "type": "content_block_stop", "index": 0 }),
                ),
                event(
                    "message_delta",
                    json!({ "type": "message_delta",
                            "delta": { "stop_reason": "end_turn", "stop_sequence": null },
                            "usage": { "output_tokens": 5 } }),
                ),
                event("message_stop", json!({ "type": "message_stop" })),
            ]);
        }
        return json_answer(200, message);
    }
    if record.method == "GET" && record.path.ends_with("/models") {
        return json_answer(
            200,
            json!({
                "object": "list",
                "data": [{
                    "id": KEYED_MODEL, "object": "model", "owned_by": "simulator",
                    "type": "model", "display_name": "Simulated model", "created_at": "2026-01-01T00:00:00Z",
                    "name": "Simulated model", "version": "1", "vendor": "simulator",
                    "model_picker_enabled": true, "policy": { "state": "enabled" },
                    "supported_endpoints": ["/chat/completions"],
                    "capabilities": {
                        "family": "gpt-4.1", "type": "chat", "object": "model_capabilities",
                        "tokenizer": "o200k_base",
                        "limits": { "max_context_window_tokens": 128000, "max_output_tokens": 16000,
                                    "max_prompt_tokens": 100000 },
                        "supports": { "streaming": true, "tool_calls": true, "parallel_tool_calls": true },
                    },
                }],
                "has_more": false,
            }),
        );
    }
    json_answer(404, json!({ "error": { "message": "not simulated" } }))
}

/// The relay refuses every host the proxy does not intercept (telemetry,
/// update checks) instead of tunnelling it, and still logs it; Qwen Code
/// sends no usage statistics.
const KEYED_HERMETIC_ENV: &[(&str, &str)] = &[
    ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
    ("QWEN_USAGE_STATISTICS_ENABLED", "0"),
    ("GOOSE_TELEMETRY_OFF", "1"),
];

/// Run the real `agent` (`binary_var`, else `name` on `PATH`) through `ah
/// agent start` on `account`, against the keyed provider, and check that
/// the turn completed on the proxy host's `secret` presented in `header` on
/// `host`, that the placeholder never reached the provider, that nothing
/// carrying the account was tunnelled around the proxy, and that `secret`
/// is nowhere on the device.
async fn run_real_keyed_agent(
    agent: &str,
    binary_var: &str,
    name: &str,
    account: &str,
    host: &str,
    header: &str,
    secret: &str,
) {
    let (binary, version) = match real_agent(binary_var, name) {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real {name} is unavailable: {reason}"));
            return;
        }
    };
    let mut log = TestLog::new(&format!("e2e_real_{agent}_{account}"));
    log.line(format!("{name}: {} ({version})", binary.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let mut keyed = KeyedProvider::start(work.path()).await;
    let proxy = Proxy::start_with(&server, &sim, None, Some(&keyed), work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let launched = launch(
        &device,
        agent,
        account,
        &binary,
        account,
        KEYED_HERMETIC_ENV,
        &mut log,
    )
    .await;
    let records = keyed.records();
    log.line(format!(
        "keyed provider: {:?}",
        records
            .iter()
            .map(|record| format!(
                "{} {} {} {:?}",
                record.host, record.method, record.path, record.header
            ))
            .collect::<Vec<_>>()
    ));
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(KEYED_ANSWER_TEXT),
        format!(
            "the real {name} completed its turn on the proxy host's account ({})",
            launched.status
        ),
    );
    log.check(
        !records.is_empty()
            && records.iter().all(|record| {
                record.header.as_deref() == Some(header) && record.credential == secret
            }),
        format!("every request upstream carried the proxy host's credential in {header}"),
    );
    log.check(
        !records.iter().any(|record| {
            record.credential == PLACEHOLDER
                || record.credential == ah_credentials::copilot_login::PLACEHOLDER_TOKEN
        }),
        "the placeholder never reached the provider",
    );
    let capture: Vec<String> = proxy
        .capture_log()
        .iter()
        .filter_map(|line| line["host"].as_str().map(str::to_string))
        .collect();
    log.line(format!("capture-session hosts: {capture:?}"));
    log.check(
        capture.iter().all(|logged| logged == host),
        format!("every proxied request went to {host}: {capture:?}"),
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled
            .iter()
            .any(|tunnelled| tunnelled == host || KEYED_HOSTS.contains(&tunnelled.as_str())),
        "no host that carries the account was tunnelled around the proxy",
    );
    assert_absent_on_device(
        &mut log,
        "the proxy host's credential",
        secret,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// G9 (decision Q53): the real Goose, launched in remote mode on a Goose
/// OpenAI key account of the proxy host, runs the account's provider and
/// model with the placeholder key and completes its turn on the simulated
/// `api.openai.com`, every request carrying the proxy host's key.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_goose_runs_on_a_proxy_openai_key_account() {
    run_real_keyed_agent(
        "goose",
        "AH_GOOSE_BINARY",
        "goose",
        GOOSE_OPENAI_ACCOUNT,
        "api.openai.com",
        "authorization",
        GOOSE_OPENAI_KEY,
    )
    .await;
}

/// G9 (decision Q53): the real Goose on a Goose Anthropic key account: the
/// descriptor switches it to the Anthropic provider, and the key is
/// presented as `x-api-key` on the simulated `api.anthropic.com`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_goose_runs_on_a_proxy_anthropic_key_account() {
    run_real_keyed_agent(
        "goose",
        "AH_GOOSE_BINARY",
        "goose",
        GOOSE_ANTHROPIC_ACCOUNT,
        "api.anthropic.com",
        "x-api-key",
        GOOSE_ANTHROPIC_KEY,
    )
    .await;
}

/// G9 (decision Q54): the real Qwen Code, launched in remote mode on a Qwen
/// key account of DashScope's default endpoint, runs in its `openai` auth
/// type against that endpoint with the placeholder key and completes its
/// turn; the proxy presents the key on `dashscope.aliyuncs.com` only.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_qwen_code_runs_on_a_proxy_dashscope_key_account() {
    run_real_keyed_agent(
        "qwen",
        "AH_QWEN_BINARY",
        "qwen",
        QWEN_ACCOUNT,
        "dashscope.aliyuncs.com",
        "authorization",
        QWEN_KEY,
    )
    .await;
}

/// G9 (decision Q55): the real GitHub Copilot CLI, launched in remote mode on
/// a Copilot account of the proxy host, runs on the `openshell:resolve:env:`
/// placeholder (so it never contacts `api.github.com`) with its built-in MCP
/// servers off, and completes its turn on the simulated
/// `api.githubcopilot.com` with the proxy host's GitHub token.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_copilot_cli_runs_on_a_proxy_github_token_account() {
    run_real_keyed_agent(
        "copilot",
        "AH_COPILOT_BINARY",
        "copilot",
        COPILOT_ACCOUNT,
        "api.githubcopilot.com",
        "authorization",
        &copilot_token(),
    )
    .await;
}

/// Decision Q57: the real Goose, launched in remote mode on a held ChatGPT
/// login (a Codex account the proxy host holds), runs its `chatgpt_codex`
/// provider from a placeholder `tokens.json` in a session-scoped
/// `GOOSE_PATH_ROOT` and completes its turn on the simulated ChatGPT backend
/// with the proxy-held access token and account id. Its placeholder expires
/// at once, so Goose's own refresh (60 seconds before `expires_at`) runs:
/// the proxy answers it, the simulated token endpoint never sees the
/// placeholder, and no token the provider issued reaches the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_goose_runs_on_a_held_chatgpt_login_and_its_refresh_never_reaches_the_provider() {
    let (goose, version) = match real_agent("AH_GOOSE_BINARY", "goose") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real goose is unavailable: {reason}"));
            return;
        }
    };
    let mut log = TestLog::new("e2e_real_goose_runs_on_a_held_chatgpt_login");
    log.line(format!("goose: {} ({version})", goose.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let mut env = KEYED_HERMETIC_ENV.to_vec();
    // The placeholder's `expires_at` is a second ahead: Goose refreshes it
    // before its first model request.
    env.push(("_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS", "1"));
    let launched = launch(
        &device,
        "goose",
        HELD_CODEX,
        &goose,
        "goose-chatgpt",
        &env,
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(SIM_ANSWER_TEXT),
        format!(
            "the real goose completed its turn on the held ChatGPT login ({})",
            launched.status
        ),
    );
    let served: Vec<_> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.method == "POST" && record.path == "/backend-api/codex/responses")
        .collect();
    log.check(
        !served.is_empty()
            && served.iter().all(|record| {
                record.status == 200
                    && record.chatgpt_account_id.as_deref()
                        == Some(rotating_provider::CHATGPT_ACCOUNT_ID)
                    && record.generation.is_some_and(|(used, newest)| used == newest)
            }),
        format!(
            "goose's model requests reached chatgpt.com/backend-api/codex with the proxy's \
             current access token and the held login's account id: {:?}",
            served
                .iter()
                .map(|record| (record.status, record.generation))
                .collect::<Vec<_>>()
        ),
    );
    log.check(
        !sim.inferences().iter().any(|record| record.authorization.contains(PLACEHOLDER)),
        "the placeholder never reached the provider",
    );
    let refreshes = auth_host_requests(&proxy, "auth.openai.com", chrono::DateTime::UNIX_EPOCH);
    log.check(
        !refreshes.is_empty()
            && refreshes.iter().all(|(method, path, status)| {
                method == "POST" && path == "/oauth/token" && *status == 200
            }),
        format!("goose refreshed its expired placeholder through the proxy: {refreshes:?}"),
    );
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "no grant at the simulated provider carried the placeholder",
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| {
            ["chatgpt.com", "auth.openai.com", "api.openai.com"].contains(&host.as_str())
        }),
        "no host that carries the login was tunnelled around the proxy",
    );
    let stored = proxy.stored_login(HELD_CODEX).await;
    log.check(
        stored["tokens"]["refresh_token"].as_str() != Some(PLACEHOLDER),
        "the proxy host's held login was never replaced by the placeholder",
    );
    // Goose kept its placeholder in the session-scoped root, never in the
    // device's own Goose configuration.
    let roots = placeholder_dirs(&device, &["held-login-"]);
    log.check(
        roots.iter().any(|root| root.join("config/chatgpt_codex/tokens.json").is_file()),
        format!("the placeholder tokens.json is in a session-scoped Goose root: {roots:?}"),
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

// ---------------------------------------------------------------------------
// The credential switching shim (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`,
// ACS-AREQ1, phase 2)
// ---------------------------------------------------------------------------

/// Two ChatGPT logins the proxy host holds, and their ChatGPT account ids.
const SWITCH_CHATGPT: [(&str, &str); 2] = [
    ("switch-chatgpt-a", "acct-switch-a"),
    ("switch-chatgpt-b", "acct-switch-b"),
];

impl Proxy {
    /// A proxy host whose registry holds only `logins` (agent, name, stored
    /// login), each held by this host, routed to `sim`.
    async fn start_with_held(
        server: &Server,
        sim: &RotatingProviderSim,
        logins: &[(ah_credentials::AgentSoftware, String, Value)],
        work: &Path,
        log: &mut TestLog,
    ) -> Self {
        let credentials_dir = work.join("proxy-host-credentials");
        write_proxy_host_vault(&credentials_dir);
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_dir.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("load registry");
        for (agent, name, login) in logins {
            let account = ah_credentials::Account::new(name.clone(), *agent);
            registry.add_account(account.clone()).await.expect("add account");
            registry.save().await.expect("save registry");
            ah_credentials::storage::write_account_credentials(
                &config, &account, login, None, None,
            )
            .await
            .expect("write account credentials");
        }
        let mut stored = ah_credentials::storage::load_registry(&config).await.expect("registry");
        for entry in &mut stored.accounts {
            entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
            entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
        }
        ah_credentials::storage::save_registry(&config, &stored)
            .await
            .expect("save registry");
        Self::spawn(
            server,
            sim,
            credentials_dir,
            &sim.ca_path,
            &[],
            PUBLIC_NAME,
            work,
            log,
        )
        .await
    }

    /// Every capture session's account events (`events.jsonl`), by session.
    fn session_events(&self) -> Vec<(String, Vec<Value>)> {
        let root = self.work.join("proxy-state").join("capture-sessions");
        std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let text = std::fs::read_to_string(entry.path().join("events.jsonl")).ok()?;
                Some((
                    entry.file_name().to_string_lossy().into_owned(),
                    text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect(),
                ))
            })
            .collect()
    }

    /// The events of the one capture session that recorded `event`.
    fn session_with_event(&self, event: &str) -> Option<(String, Vec<Value>)> {
        self.session_events()
            .into_iter()
            .find(|(_, events)| events.iter().any(|line| line["event"] == event))
    }
}

/// Held logins to seed a proxy host with: each login's agent, account name
/// and login document.
type HeldLogins = Vec<(ah_credentials::AgentSoftware, String, Value)>;

/// Two held ChatGPT logins issued by `sim` with the ids of [`SWITCH_CHATGPT`]
/// (as Codex accounts, which serve Goose and OpenCode sessions), and their
/// login families by account name.
fn switch_chatgpt_logins(sim: &RotatingProviderSim) -> (HeldLogins, HashMap<String, usize>) {
    let mut logins = Vec::new();
    let mut families = HashMap::new();
    for (name, account_id) in SWITCH_CHATGPT {
        let issued = sim.new_login(Style::Codex);
        let mut login = issued.codex_auth_json();
        login["tokens"]["account_id"] = Value::String(account_id.to_string());
        logins.push((
            ah_credentials::AgentSoftware::Codex,
            name.to_string(),
            login,
        ));
        families.insert(name.to_string(), issued.family);
    }
    (logins, families)
}

/// Run beside a launch: once one of the proxy's capture sessions has its
/// credential shim attached (`with_shim`) — or, without one, once a session
/// was opened — limit the session's account at the provider (an hour away,
/// beyond the wait-out threshold), then create `release`, which lets the
/// agent send its first request. The session id and its first account.
/// `release` is created whatever happens, so a failed wait never holds the
/// agent until its own deadline.
async fn limit_the_sessions_account(
    proxy: &Proxy,
    sim: &RotatingProviderSim,
    families: &HashMap<String, usize>,
    with_shim: bool,
    release: &Path,
) -> Result<(String, String), String> {
    limit_the_sessions_account_for(proxy, sim, families, with_shim, release, None).await
}

/// [`limit_the_sessions_account`], limiting only the model requests whose
/// body contains `only_containing` when given (an agent's turn, not the
/// title request it sends beside it).
async fn limit_the_sessions_account_for(
    proxy: &Proxy,
    sim: &RotatingProviderSim,
    families: &HashMap<String, usize>,
    with_shim: bool,
    release: &Path,
    only_containing: Option<&str>,
) -> Result<(String, String), String> {
    let wanted = if with_shim {
        "shim_attached"
    } else {
        "account_selected"
    };
    let deadline = tokio::time::Instant::now() + LAUNCH_DEADLINE;
    let found = loop {
        if let Some(found) = proxy.session_with_event(wanted) {
            break Ok(found);
        }
        if tokio::time::Instant::now() >= deadline {
            break Err(format!(
                "no capture session recorded {wanted}: {:?}",
                proxy.session_events()
            ));
        }
        sleep(Duration::from_millis(100)).await;
    };
    let result = found.and_then(|(session, events)| {
        let account = events
            .iter()
            .find(|line| line["event"] == "account_selected")
            .and_then(|line| line["account"].as_str())
            .ok_or_else(|| format!("no account_selected event: {events:?}"))?
            .to_string();
        let family = families.get(&account).ok_or_else(|| format!("unknown account {account}"))?;
        match only_containing {
            Some(marker) => sim.limit_family_requests_containing(*family, 3600, marker),
            None => sim.limit_family(*family, 3600),
        }
        Ok((session, account))
    });
    std::fs::write(release, b"go").expect("release file");
    result
}

/// Wait until `session` records `event`.
async fn wait_for_session_event(proxy: &Proxy, session: &str, event: &str) -> bool {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        if proxy
            .session_events()
            .iter()
            .any(|(id, events)| id == session && events.iter().any(|line| line["event"] == event))
        {
            return true;
        }
        sleep(Duration::from_millis(100)).await;
    }
    false
}

/// The events of `session`.
fn events_of(proxy: &Proxy, session: &str) -> Vec<Value> {
    proxy
        .session_events()
        .into_iter()
        .find(|(id, _)| id == session)
        .map(|(_, events)| events)
        .unwrap_or_default()
}

/// A Goose stand-in whose version (1.50.1) the measured strategy switches by
/// M1. It waits for `release`, then runs the probe agent as Goose's
/// `chatgpt_codex` provider sends its model requests: the placeholder bearer
/// and `ChatGPT-Account-Id` of its `tokens.json` under `GOOSE_PATH_ROOT`,
/// re-read before every attempt, a `503` retried (up to three attempts).
/// Returns the stand-in, its report and the release file.
fn goose_switch_stand_in(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let report = dir.join("goose-switch-report.json");
    let release = dir.join("goose-switch-release");
    let script = dir.join("goose-switch-stand-in");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version|-V) echo 'goose 1.50.1'; exit 0 ;; esac\n\
             exec {probe} --report {report} --host chatgpt.com \
             --path /backend-api/codex/responses --api-key-header authorization \
             --login-file \"$GOOSE_PATH_ROOT/config/chatgpt_codex/tokens.json\" \
             --account-id-header chatgpt-account-id --retry-status 503 --max-attempts 3 \
             --wait-for {release} -- \"$@\"\n",
            probe = shell_words::quote(&probe.to_string_lossy()),
            report = shell_words::quote(&report.to_string_lossy()),
            release = shell_words::quote(&release.to_string_lossy()),
        ),
    )
    .expect("goose stand-in");
    (script, report, release)
}

/// The account id a ChatGPT account of [`SWITCH_CHATGPT`] carries.
fn switch_account_id(account: &str) -> &'static str {
    SWITCH_CHATGPT
        .iter()
        .find(|(name, _)| *name == account)
        .map(|(_, id)| *id)
        .expect("a switch account")
}

/// Every `launcher.json` the device relay wrote under `dir`.
fn relay_launchers(dir: &Path) -> Vec<Value> {
    files_under(&[dir])
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "launcher.json"))
        .filter_map(|path| serde_json::from_slice(&std::fs::read(path).ok()?).ok())
        .collect()
}

/// ACS-AREQ1 phase 2 (Credential-Switching-Shim.md § Verification 1 and 4,
/// remote mode, M1): `ah agent start` launches a Goose (a stand-in reporting
/// 1.50.1, whose measured strategy is M1) on an unnamed session over two
/// held ChatGPT logins. The launch runs a credential shim in the device
/// relay, rooted at the session's `GOOSE_PATH_ROOT`, with its key handed
/// over on the credential pipe (never in an argument, the agent's
/// environment or a file). The session's account hits its usage limit; the
/// proxy switches it, the shim rewrites Goose's `tokens.json` with the new
/// account's placeholder, the agent's pending request is answered `503`, and
/// its retry, from the re-read file, carries the new account id and is
/// recorded as adopted. When the agent exits, the shim's link closes and the
/// proxy detaches it. No token the provider issued reaches the device.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_switched_goose_session_adopts_its_new_login_through_the_credential_shim() {
    let mut log = TestLog::new("e2e_credential_shim_goose_m1");
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let (logins, families) = switch_chatgpt_logins(&sim);
    let proxy = Proxy::start_with_held(&server, &sim, &logins, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let (stand_in, report_path, release) = goose_switch_stand_in(device.dir.path());

    let (launched, driven) = tokio::join!(
        launch(
            &device,
            "goose",
            "",
            &stand_in,
            "goose-shim",
            &[("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")],
            &mut log,
        ),
        limit_the_sessions_account(&proxy, &sim, &families, true, &release),
    );
    let (session, first) = match driven {
        Ok(driven) => driven,
        Err(error) => log.fail(format!("{error}\nproxy output:\n{}", proxy.output())),
    };
    let report: Value =
        serde_json::from_slice(&std::fs::read(&report_path).expect("report")).expect("report JSON");
    log.line(format!("agent attempts: {}", report["attempts"]));
    log.line(format!("session events: {:?}", events_of(&proxy, &session)));
    log.check(
        launched.status.success(),
        format!("the launch succeeded ({})", launched.status),
    );
    let second = SWITCH_CHATGPT
        .iter()
        .map(|(name, _)| *name)
        .find(|name| *name != first)
        .expect("the other account");
    let attempts: Vec<(Option<u64>, Option<String>)> = report["attempts"]
        .as_array()
        .expect("attempts")
        .iter()
        .map(|attempt| {
            (
                attempt["status"].as_u64(),
                attempt["account_id"].as_str().map(str::to_string),
            )
        })
        .collect();
    log.check(
        attempts
            == vec![
                (Some(503), Some(switch_account_id(&first).to_string())),
                (Some(200), Some(switch_account_id(second).to_string())),
            ],
        format!("the pending request got 503 and the retry carried the new account: {attempts:?}"),
    );
    let events = events_of(&proxy, &session);
    let has = |name: &str| events.iter().any(|line| line["event"] == name);
    log.check(
        has("shim_attached")
            && has("account_switched")
            && has("switch_ordered")
            && has("switch_adopted")
            && !has("switch_not_adopted"),
        "the switch was ordered through the shim and adopted",
    );
    log.check(
        wait_for_session_event(&proxy, &session, "shim_detached").await,
        "the shim was detached once the agent exited",
    );
    // The relay ran the shim beside this agent and version, at a
    // session-scoped Goose root, and recorded no key.
    let launchers = relay_launchers(&device.relay_out);
    log.line(format!("relay launchers: {launchers:?}"));
    let shim = launchers.iter().find_map(|launcher| {
        let shim = &launcher["credential_shim"];
        (!shim.is_null()).then_some(shim)
    });
    log.check(
        shim.is_some_and(|shim| {
            shim["agent"] == "goose"
                && shim["version"] == "1.50.1"
                && shim["layout"] == "goose-path-root"
                && shim["root"].as_str().is_some_and(|root| root.contains("held-login-"))
        }),
        "the relay ran the shim at the session's Goose root",
    );
    let env = report["env"].as_object().expect("env");
    log.check(
        !env.keys().any(|name| name.to_ascii_uppercase().contains("SHIM"))
            && !report["argv"].to_string().contains("credential_shim_key"),
        "the shim key is not in the agent's environment or argv",
    );
    for file in files_under(&[&device.relay_out, device.dir.path()]) {
        let text = std::fs::read(&file).unwrap_or_default();
        if String::from_utf8_lossy(&text).contains("credential_shim_key") {
            log.fail(format!(
                "the shim key's payload is on disk in {}",
                file.display()
            ));
        }
    }
    // The provider saw the new account's id as the agent sent it.
    let served: Vec<_> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.method == "POST" && record.path == "/backend-api/codex/responses")
        .map(|record| (record.status, record.chatgpt_account_id))
        .collect();
    log.check(
        served.last() == Some(&(200, Some(switch_account_id(second).to_string()))),
        format!("the provider served the retry on the new account: {served:?}"),
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// The real-agent checks of the credential shim run only on request
/// (`AH_TEST_REQUIRE_REAL_AGENTS=1`) and in a network namespace that has
/// only a loopback interface (`unshare -rn sh -c 'ip link set lo up && exec
/// unshare -U --map-user=$(id -u) --map-group=$(id -g) -- <test command>'`).
/// The real `name` (`binary_var`, else `PATH`) and its version, or `None`
/// after recording why the check is skipped; with the variable set, a
/// missing agent or namespace fails instead.
fn shim_real_agent(binary_var: &str, name: &str) -> Option<(PathBuf, String)> {
    if std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() != Ok("1") {
        let test = ci_skip_tracker::current_test_name();
        let reason = "the credential shim's real-agent checks run only on request, in an \
                      isolated network namespace";
        println!("SKIPPED {test}: {reason}. Set {REQUIRE_REAL_AGENTS_ENV}=1 to run it.");
        ci_skip_tracker::record_skipped_test(&test, reason);
        return None;
    }
    let interfaces: Vec<String> = std::fs::read_to_string("/proc/self/net/dev")
        .unwrap_or_default()
        .lines()
        .skip(2)
        .filter_map(|line| line.split(':').next().map(|name| name.trim().to_string()))
        .collect();
    assert_eq!(
        interfaces,
        ["lo"],
        "{REQUIRE_REAL_AGENTS_ENV}=1 but this network namespace is not isolated (run inside \
         `unshare -rn sh -c 'ip link set lo up && exec unshare -U --map-user=$(id -u) \
         --map-group=$(id -g) -- …'`)"
    );
    match real_agent(binary_var, name) {
        Ok(found) => Some(found),
        Err(reason) => {
            missing_agent(&reason);
            None
        }
    }
}

/// The statuses the proxy passed to the agent for its model requests
/// (`requests.jsonl`).
fn model_statuses_to_agent(proxy: &Proxy) -> Vec<u64> {
    proxy
        .capture_log()
        .into_iter()
        .filter(|line| {
            line["method"] == "POST"
                && line["path"].as_str().is_some_and(|path| path.ends_with("/responses"))
        })
        .filter_map(|line| line["status"].as_u64())
        .collect()
}

/// ACS-AREQ1, Q4: the real OpenCode (1.19.0 measured) launched in remote
/// mode by `ah agent start` is handed its login in `OPENCODE_AUTH_CONTENT`,
/// which it prefers to a rewritten `auth.json`, so the launch runs no
/// credential shim (`login_in_environment`) and its switch is substituted
/// (M6): the session's limited account is switched, OpenCode's pending
/// request is replayed on the new account rather than answered with a `503`
/// it would retry on the old login, and the turn completes.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_opencode_remote_launch_is_switched_by_substitution_without_a_wasted_503() {
    let Some((opencode, version)) = shim_real_agent("AH_OPENCODE_BINARY", "opencode") else {
        return;
    };
    let mut log = TestLog::new("e2e_real_opencode_switch_by_substitution");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let (logins, families) = switch_chatgpt_logins(&sim);
    let proxy = Proxy::start_with_held(&server, &sim, &logins, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let release = device.dir.path().join("unused-release");
    let (launched, driven) = tokio::join!(
        launch(
            &device,
            "opencode",
            "",
            &opencode,
            "opencode-switch",
            OPENCODE_HERMETIC_ENV,
            &mut log,
        ),
        limit_the_sessions_account(&proxy, &sim, &families, false, &release),
    );
    let (session, first) = match driven {
        Ok(driven) => driven,
        Err(error) => log.fail(format!("{error}\nproxy output:\n{}", proxy.output())),
    };
    let events = events_of(&proxy, &session);
    log.line(format!("session events: {events:?}"));
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success() && launched.stdout.contains(SIM_ANSWER_TEXT),
        format!("the real opencode completed its turn ({})", launched.status),
    );
    let has = |name: &str| events.iter().any(|line| line["event"] == name);
    log.check(
        has("account_switched") && !has("shim_attached") && !has("switch_ordered"),
        "the session was switched by substitution, with no credential shim",
    );
    log.check(
        relay_launchers(&device.relay_out)
            .iter()
            .all(|launcher| launcher["credential_shim"].is_null()),
        "the relay ran no credential shim",
    );
    let statuses = model_statuses_to_agent(&proxy);
    log.check(
        !statuses.contains(&503) && statuses.contains(&200),
        format!("no 503 was spent on the switch: {statuses:?}"),
    );
    let served: Vec<_> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.method == "POST" && record.path == "/backend-api/codex/responses")
        .map(|record| (record.status, record.chatgpt_account_id))
        .collect();
    log.check(
        served.first() == Some(&(429, Some(switch_account_id(&first).to_string())))
            && served.last().is_some_and(|(status, _)| *status == 200),
        format!("the limited account's 429 was replayed on the other account: {served:?}"),
    );
    let tunnelled = locally_tunnelled_hosts(&launched);
    log.line(format!("refused local tunnels: {tunnelled:?}"));
    log.check(
        !tunnelled.iter().any(|host| opencode_login_host(host)),
        "no host that carries the login was tunnelled around the proxy",
    );
}

// ---------------------------------------------------------------------------
// M1′ (`specs/3rd-Party-Agents/Credential-Switching.md` decision Q1,
// approved 2026-10-28): Claude Code and grok
// ---------------------------------------------------------------------------

/// What differs between the two M1′ agents in these checks.
struct M1PrimeAgent {
    /// `ah`'s name of the agent.
    agent: &'static str,
    /// A version whose measured strategy is M1′.
    version_line: &'static str,
    version: &'static str,
    /// The shim's layout (`--remote-proxy-credential-shim-layout`).
    layout: &'static str,
    /// The prefix of the directory the launch writes the placeholder to.
    dir_prefix: &'static str,
    /// The login file in that directory.
    login_file: &'static str,
    /// Where the login file keeps the bearer (a JSON pointer).
    token_pointer: String,
    /// The variable that names the directory.
    dir_var: &'static str,
    /// The model request.
    host: &'static str,
    path: &'static str,
    /// The measured body of the `401` (the probe's `fault_exchange`).
    error_body: Value,
    /// Text only the agent's turn request carries (one of its tool names),
    /// not the title request it sends beside the turn.
    turn_marker: &'static str,
}

fn m1_prime_agent(agent: &str) -> M1PrimeAgent {
    match agent {
        "claude" => M1PrimeAgent {
            agent: "claude",
            version_line: "2.1.300 (Claude Code)",
            version: "2.1.300",
            layout: "claude-secure-storage",
            dir_prefix: CLAUDE_SECURE_STORAGE_PREFIX,
            login_file: ".credentials.json",
            token_pointer: "/claudeAiOauth/accessToken".to_string(),
            dir_var: "CLAUDE_SECURESTORAGE_CONFIG_DIR",
            host: "api.anthropic.com",
            path: "/v1/messages",
            error_body: json!({"type": "error", "error": {
                "type": "authentication_error", "message": "OAuth token has expired."}}),
            turn_marker: "\"name\":\"Bash\"",
        },
        _ => M1PrimeAgent {
            agent: "grok",
            version_line: "grok 1.0.52 (stand-in)",
            version: "1.0.52",
            layout: "grok-home",
            dir_prefix: "held-login-",
            login_file: "auth.json",
            token_pointer: format!(
                "/https:~1~1auth.x.ai::{}/key",
                rotating_provider::GROK_CLIENT_ID
            ),
            dir_var: "GROK_HOME",
            host: "cli-chat-proxy.grok.com",
            path: "/v1/responses",
            error_body: json!({"error": {
                "message": "Your authentication token has expired.",
                "type": "invalid_request_error", "code": "token_expired"}}),
            turn_marker: "run_terminal_command",
        },
    }
}

/// Two logins of `agent` the proxy host holds, issued by `sim`, and their
/// login families by account name.
fn m1_prime_logins(sim: &RotatingProviderSim, agent: &str) -> (HeldLogins, HashMap<String, usize>) {
    let mut logins = Vec::new();
    let mut families = HashMap::new();
    for suffix in ["a", "b"] {
        let (software, login, family) = match agent {
            "claude" => {
                let issued = sim.new_login(Style::Claude);
                (
                    ah_credentials::AgentSoftware::Claude,
                    issued.claude_credentials_json(),
                    issued.family,
                )
            }
            _ => {
                let issued = sim.new_login(Style::Grok);
                (
                    ah_credentials::AgentSoftware::Grok,
                    issued.grok_auth_json(),
                    issued.family,
                )
            }
        };
        let name = format!("switch-{agent}-{suffix}");
        logins.push((software, name.clone(), login));
        families.insert(name, family);
    }
    (logins, families)
}

/// A stand-in for `agent` reporting a version whose measured strategy is
/// M1′. It waits for the release file, then sends its model request as the
/// agent does from its login file (`CLAUDE_SECURESTORAGE_CONFIG_DIR/
/// .credentials.json`, `GROK_HOME/auth.json`), re-read before every attempt,
/// a `401` retried (up to three attempts). grok's also sends, after a `401`,
/// the refresh grant grok sends to `auth.x.ai` with its login's refresh
/// token. Returns the stand-in, its report and the release file.
fn m1_prime_stand_in(dir: &Path, agent: &M1PrimeAgent) -> (PathBuf, PathBuf, PathBuf) {
    let probe = ah_test_paths::require_executable("remote-proxy-probe-agent");
    let report = dir.join(format!("{}-m1-prime-report.json", agent.agent));
    let release = dir.join(format!("{}-m1-prime-release", agent.agent));
    let script = dir.join(format!("{}-m1-prime-stand-in", agent.agent));
    let refresh = match agent.agent {
        "grok" => format!(
            "--refresh-on-status 401 --refresh-host auth.x.ai --refresh-path /oauth2/token \
             --login-refresh-pointer {}",
            shell_words::quote(&format!(
                "/https:~1~1auth.x.ai::{}/refresh_token",
                rotating_provider::GROK_CLIENT_ID
            ))
        ),
        _ => String::new(),
    };
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version|-V) echo '{version}'; exit 0 ;; esac\n\
             exec {probe} --report {report} --host {host} --path {path} \
             --api-key-header authorization --login-file \"${dir_var}/{file}\" \
             --login-token-pointer {pointer} --login-account-pointer /none \
             --retry-status 401 --max-attempts 3 {refresh} --wait-for {release} -- \"$@\"\n",
            version = agent.version_line,
            probe = shell_words::quote(&probe.to_string_lossy()),
            report = shell_words::quote(&report.to_string_lossy()),
            host = agent.host,
            path = agent.path,
            dir_var = agent.dir_var,
            file = agent.login_file,
            pointer = shell_words::quote(&agent.token_pointer),
            release = shell_words::quote(&release.to_string_lossy()),
        ),
    )
    .expect("stand-in");
    (script, report, release)
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

/// The bearer the login file at `path` holds now (at `pointer`).
fn login_token(path: &Path, pointer: &str) -> Option<String> {
    let login: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    login.pointer(pointer)?.as_str().map(str::to_string)
}

/// Decision Q95: no account's health was touched (the `401` M1′ sends is
/// the proxy's own, never a provider's): the session recorded no suspect or
/// unhealthy account, and the proxy host's health file, if any, counts no
/// `401` for any account.
fn check_no_health_evidence(log: &mut TestLog, proxy: &Proxy, events: &[Value]) {
    log.check(
        !events.iter().any(|line| {
            line["event"] == "account_suspect"
                || line["event"] == "request_detoured"
                || line["reason"] == "account_unhealthy"
        }),
        "the switch's 401 made no account suspect or unhealthy",
    );
    let health = ah_credentials::account_health::read_account_health(&proxy.credentials_dir);
    log.line(format!("account health file: {health:?}"));
    log.check(
        health.is_none_or(|file| file.accounts.iter().all(|record| record.failures == 0)),
        "the proxy host's health file counts no 401 for any account",
    );
}

/// ACS-AREQ1, decision Q1 (M1′, Credential-Switching-Shim.md § Verification
/// 1 and 4): `ah agent start` launches `agent` (a stand-in reporting a
/// version whose measured strategy is M1′) on an unnamed session over two
/// logins the proxy host holds. The launch runs a credential shim rooted at
/// the directory it wrote the placeholder to. The session's account hits
/// its usage limit; the proxy switches it, the shim rewrites the agent's
/// login file with the new account's placeholder, and only then is the
/// pending request answered with the measured `401`. The agent re-reads its
/// login and retries with the new placeholder token, which the proxy records
/// as adopted and serves on the new account. The `401` is no evidence about
/// any account's health (Q95). grok's refresh grant after the `401` is
/// answered by the proxy for the new account, never forwarded. No token the
/// provider issued reaches the device.
async fn m1_prime_switch_through_the_shim(agent: &str) {
    let agent = m1_prime_agent(agent);
    let mut log = TestLog::new(&format!("e2e_credential_shim_{}_m1_prime", agent.agent));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let (logins, families) = m1_prime_logins(&sim, agent.agent);
    let proxy = Proxy::start_with_held(&server, &sim, &logins, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let (stand_in, report_path, release) = m1_prime_stand_in(device.dir.path(), &agent);

    let run = format!("{}-m1-prime", agent.agent);
    let (launched, driven) = tokio::join!(
        launch(
            &device,
            agent.agent,
            "",
            &stand_in,
            &run,
            &[("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1")],
            &mut log,
        ),
        limit_the_sessions_account(&proxy, &sim, &families, true, &release),
    );
    let (session, first) = match driven {
        Ok(driven) => driven,
        Err(error) => log.fail(format!("{error}\nproxy output:\n{}", proxy.output())),
    };
    let second = families.keys().find(|name| **name != first).expect("the other account").clone();
    let report: Value =
        serde_json::from_slice(&std::fs::read(&report_path).expect("report")).expect("report JSON");
    log.line(format!("agent attempts: {}", report["attempts"]));
    log.line(format!("agent refreshes: {}", report["refreshes"]));
    let events = events_of(&proxy, &session);
    log.line(format!("session events: {events:?}"));
    log.check(
        launched.status.success(),
        format!("the launch succeeded ({})", launched.status),
    );

    // The relay ran the shim beside this agent and version, at the
    // directory the launch wrote the placeholder to.
    let launchers = relay_launchers(&device.relay_out);
    let shim = launchers.iter().find_map(|launcher| {
        let shim = &launcher["credential_shim"];
        (!shim.is_null()).then_some(shim.clone())
    });
    log.line(format!("relay shim: {shim:?}"));
    let root = shim
        .as_ref()
        .and_then(|shim| shim["root"].as_str())
        .map(PathBuf::from)
        .unwrap_or_default();
    log.check(
        shim.as_ref().is_some_and(|shim| {
            shim["agent"] == agent.agent
                && shim["version"] == agent.version
                && shim["layout"] == agent.layout
        }) && root
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(agent.dir_prefix)),
        "the relay ran the shim at the agent's placeholder login directory",
    );

    // The pending request got the measured 401; the retry carried the token
    // the shim wrote.
    let written =
        login_token(&root.join(agent.login_file), &agent.token_pointer).unwrap_or_default();
    log.check(
        ah_credentials::held_placeholder::is_placeholder_token(&written),
        "the shim wrote a placeholder login",
    );
    let attempts = report["attempts"].as_array().cloned().unwrap_or_default();
    let statuses: Vec<Option<u64>> =
        attempts.iter().map(|attempt| attempt["status"].as_u64()).collect();
    log.check(
        statuses == [Some(401), Some(200)],
        format!("the pending request got 401 and the retry was served: {statuses:?}"),
    );
    let body: Value = attempts
        .first()
        .and_then(|attempt| attempt["body"].as_str())
        .and_then(|body| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    log.check(
        body == agent.error_body,
        format!("the 401 has the measured body: {body}"),
    );
    let tokens: Vec<&str> =
        attempts.iter().filter_map(|attempt| attempt["token_sha256"].as_str()).collect();
    log.check(
        tokens.len() == 2 && tokens[0] != tokens[1] && tokens[1] == sha256_hex(&written),
        "the 401 met the old placeholder and the retry carried the one the shim wrote",
    );

    let has = |name: &str| events.iter().any(|line| line["event"] == name);
    log.check(
        has("shim_attached")
            && has("account_switched")
            && events.iter().any(|line| {
                line["event"] == "switch_ordered"
                    && line["reason"] == "native_file_credential_error"
            })
            && events
                .iter()
                .any(|line| line["event"] == "switch_adopted" && line["account"] == second)
            && !has("switch_not_adopted")
            && !has("switch_substituted"),
        "the switch was ordered through the shim, answered by M1′ and adopted",
    );
    check_no_health_evidence(&mut log, &proxy, &events);
    log.check(
        wait_for_session_event(&proxy, &session, "shim_detached").await,
        "the shim was detached once the agent exited",
    );

    // The provider served the limited account's request with its 429, then
    // the retry on the other account; it never saw the placeholder.
    let served: Vec<(u16, String)> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.method == "POST" && record.path.starts_with(agent.path))
        .map(|record| (record.status, record.authorization))
        .collect();
    log.line(format!(
        "provider model requests: {:?}",
        served.iter().map(|(s, _)| s).collect::<Vec<_>>()
    ));
    log.check(
        served.iter().map(|(status, _)| *status).collect::<Vec<_>>() == [429, 200]
            && served.iter().all(|(_, authorization)| {
                !authorization.contains(PLACEHOLDER)
                    && !authorization.contains("agent-harbor-llm-proxy-placeholder")
            }),
        "the provider saw the limited account's request and the retry on the new account, \
         never a placeholder",
    );
    if agent.agent == "grok" {
        let refreshes = report["refreshes"].as_array().cloned().unwrap_or_default();
        log.check(
            refreshes.len() == 1
                && refreshes[0]["status"] == 200
                && refreshes[0]["refresh_token_is_placeholder"] == true,
            format!("grok's refresh after the 401 was answered with a placeholder: {refreshes:?}"),
        );
        log.check(
            proxy.output().lines().any(|line| {
                line.contains("answered a device agent's placeholder refresh")
                    && line.contains(&second)
            }),
            "the proxy answered that refresh for the new account",
        );
        log.check(
            sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
            "the placeholder refresh never reached the provider",
        );
    }
    let env = report["env"].as_object().cloned().unwrap_or_default();
    log.check(
        !env.keys().any(|name| name.to_ascii_uppercase().contains("SHIM"))
            && !report["argv"].to_string().contains("credential_shim_key"),
        "the shim key is not in the agent's environment or argv",
    );
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// [`m1_prime_switch_through_the_shim`] for Claude Code (2.1.300).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_switched_claude_code_session_adopts_its_new_login_by_m1_prime() {
    m1_prime_switch_through_the_shim("claude").await;
}

/// [`m1_prime_switch_through_the_shim`] for grok (1.0.52).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_switched_grok_session_adopts_its_new_login_by_m1_prime() {
    m1_prime_switch_through_the_shim("grok").await;
}

/// A wrapper that runs the real `binary` only once `release` exists (its
/// `--version` at once), so a check can limit the session's account before
/// the agent's first request. The agent's arguments and environment are
/// passed through unchanged, but the wrapper refuses to start the agent
/// (exit 97) unless every home and configuration variable it is given
/// (`HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `CLAUDE_CONFIG_DIR`,
/// `CLAUDE_SECURESTORAGE_CONFIG_DIR`, `GROK_HOME`) lies under `root`, the
/// device's temporary directory: the real agent never sees this host's own
/// configuration (`~/.claude`, `~/.claude.json`, `~/.grok`). It records
/// those variables in `<dir>/real-agent-env.txt`.
fn released_real_agent(dir: &Path, binary: &Path, release: &Path, root: &Path) -> PathBuf {
    let script = dir.join("released-real-agent");
    let env_file = dir.join("real-agent-env.txt");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1\" in --version|-V) exec {binary} \"$@\" ;; esac\n\
             : > {env_file}\n\
             for name in HOME XDG_CONFIG_HOME XDG_DATA_HOME CLAUDE_CONFIG_DIR \
             CLAUDE_SECURESTORAGE_CONFIG_DIR GROK_HOME; do\n\
             eval value=\\\"\\${{$name:-}}\\\"\n\
             echo \"$name=$value\" >> {env_file}\n\
             [ -z \"$value\" ] && continue\n\
             case \"$value\" in {root}/*) ;; *) echo \"refusing to run the real agent: $name is \
             outside the test's temporary directory\" >&2; exit 97 ;; esac\n\
             done\n\
             [ -n \"$HOME\" ] || {{ echo 'refusing to run the real agent without HOME' >&2; exit 97; }}\n\
             i=0\nwhile [ ! -e {release} ] && [ $i -lt 1200 ]; do sleep 0.1; i=$((i+1)); done\n\
             exec {binary} \"$@\"\n",
            binary = shell_words::quote(&binary.to_string_lossy()),
            release = shell_words::quote(&release.to_string_lossy()),
            env_file = shell_words::quote(&env_file.to_string_lossy()),
            root = shell_words::quote(&root.to_string_lossy()),
        ),
    )
    .expect("wrapper");
    script
}

/// The real-agent check of M1′ (decision Q1): the real `agent`
/// (`binary_var`; grok 1.0.52, Claude Code 2.1.300), launched in remote mode
/// by `ah agent start` on an unnamed session over two logins the proxy host
/// holds, runs a credential shim; when its session's account hits its usage
/// limit on its turn's request (the simulated provider limits only the
/// requests that carry one of the agent's tool names, so the turn, not the
/// title request grok sends beside it, meets the limit), the shim rewrites its placeholder
/// login, the agent is answered with the measured `401`, re-reads its login,
/// retries the turn with the new placeholder (recorded as adopted) and
/// completes it on the other account. No account's health is touched, nothing is tunnelled around the
/// proxy, and the provider never sees a placeholder. Runs only on request
/// in an isolated network namespace ([`shim_real_agent`]); the device's
/// homes are temporary, checked before the launch.
async fn real_agent_is_switched_by_m1_prime(
    agent_name: &str,
    binary_var: &str,
    env: &[(&str, &str)],
) {
    let Some((binary, version)) = shim_real_agent(binary_var, agent_name) else {
        return;
    };
    let agent = m1_prime_agent(agent_name);
    let mut log = TestLog::new(&format!("e2e_real_{agent_name}_m1_prime"));
    log.line(format!("{agent_name}: {} ({version})", binary.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    // Claude Code's turn is answered by the scenario backend, as in the
    // other real-Claude checks.
    let _backend = match agent_name {
        "claude" => {
            let backend =
                CloudCodeBackend::start_for(work.path(), &mut log, "claude", CLAUDE_ANSWER_TEXT, 8)
                    .await;
            sim.set_anthropic_backend(&backend.url());
            Some(backend)
        }
        _ => None,
    };
    let (logins, families) = m1_prime_logins(&sim, agent_name);
    let proxy = Proxy::start_with_held(&server, &sim, &logins, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    // The agent never sees this host's own configuration: every home it can
    // be given is under the device's temporary directory.
    let temp = std::env::temp_dir();
    for dir in [&device.home, &device.ah_home, &device.state, &device.work] {
        assert!(
            dir.starts_with(&temp) && dir.starts_with(device.dir.path()),
            "{} is not a temporary path",
            dir.display()
        );
    }
    let release = device.dir.path().join("real-agent-release");
    let wrapper = released_real_agent(device.dir.path(), &binary, &release, device.dir.path());
    let run = format!("{agent_name}-m1-prime-real");
    let (launched, driven) = tokio::join!(
        launch(&device, agent_name, "", &wrapper, &run, env, &mut log,),
        limit_the_sessions_account_for(
            &proxy,
            &sim,
            &families,
            true,
            &release,
            Some(agent.turn_marker),
        ),
    );
    let (session, first) = match driven {
        Ok(driven) => driven,
        Err(error) => log.fail(format!("{error}\nproxy output:\n{}", proxy.output())),
    };
    let second = families.keys().find(|name| **name != first).expect("the other account").clone();
    log.line(format!(
        "the real agent's homes: {}",
        std::fs::read_to_string(device.dir.path().join("real-agent-env.txt")).unwrap_or_default()
    ));
    let events = events_of(&proxy, &session);
    log.line(format!("session events: {events:?}"));
    log_records(&mut log, &sim, &proxy);
    for entry in proxy.capture_log() {
        log.line(format!("capture: {entry}"));
    }
    for line in proxy.output().lines().filter(|line| {
        [
            "switch",
            "shim",
            "another login",
            "adopt",
            "placeholder refresh",
        ]
        .iter()
        .any(|word| line.contains(word))
    }) {
        log.line(format!("proxy: {line}"));
    }
    let expected_answer = if agent_name == "claude" {
        CLAUDE_ANSWER_TEXT
    } else {
        SIM_ANSWER_TEXT
    };
    log.check(
        launched.status.success() && launched.stdout.contains(expected_answer),
        format!(
            "the real {agent_name} completed its turn ({})",
            launched.status
        ),
    );
    let launchers = relay_launchers(&device.relay_out);
    log.check(
        launchers
            .iter()
            .any(|launcher| launcher["credential_shim"]["layout"] == agent.layout),
        format!("the relay ran the shim beside the real {agent_name}: {launchers:?}"),
    );
    let ordered = events.iter().any(|line| {
        line["event"] == "switch_ordered" && line["reason"] == "native_file_credential_error"
    });
    log.check(
        events.iter().any(|line| line["event"] == "account_switched")
            && ordered
            && events
                .iter()
                .any(|line| line["event"] == "switch_adopted" && line["account"] == second)
            && !events.iter().any(|line| line["event"] == "switch_not_adopted"),
        format!("the real {agent_name} was switched by M1′ and adopted its new login"),
    );
    let statuses_to_agent: Vec<u64> = proxy
        .capture_log()
        .into_iter()
        .filter(|line| {
            line["method"] == "POST"
                && line["path"].as_str().is_some_and(|path| path.starts_with(agent.path))
        })
        .filter_map(|line| line["status"].as_u64())
        .collect();
    // Every model request pending on the limited account when it was
    // switched is answered with a 401 only after the shim acknowledged the
    // new login: one 401 per acknowledged M1′ order or per answer reusing
    // one, each retried and served.
    let orders = events
        .iter()
        .filter(|line| {
            (line["event"] == "switch_ordered" || line["event"] == "switch_answered")
                && line["reason"] == "native_file_credential_error"
        })
        .count();
    let credential_errors = statuses_to_agent.iter().filter(|status| **status == 401).count();
    log.check(
        credential_errors >= 1
            && credential_errors == orders
            && statuses_to_agent.iter().filter(|status| **status == 200).count()
                >= credential_errors,
        format!(
            "each 401 the agent got followed an acknowledged order ({orders}), and its retry was \
             served: {statuses_to_agent:?}"
        ),
    );
    check_no_health_evidence(&mut log, &proxy, &events);
    log.check(
        sim.inferences().iter().all(|record| {
            !record.authorization.contains(PLACEHOLDER)
                && !record.authorization.contains("agent-harbor-llm-proxy-placeholder")
        }),
        "the provider never saw a placeholder",
    );
    assert_nothing_tunnelled_locally(&mut log, &launched);
    assert_no_issued_token_on_device(
        &mut log,
        &sim,
        &[
            &device.relay_out,
            &device.home,
            &device.ah_home,
            &device.state,
        ],
        &format!("{}\n{}", launched.stdout, launched.stderr),
    );
}

/// ACS-AREQ1, decision Q1: the real grok (1.0.52, `AH_GROK_BINARY`) is
/// switched by M1′ ([`real_agent_is_switched_by_m1_prime`]).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_grok_is_switched_by_m1_prime() {
    real_agent_is_switched_by_m1_prime("grok", "AH_GROK_BINARY", &[]).await;
}

/// ACS-AREQ1, decision Q1: the real Claude Code (2.1.300,
/// `AH_CLAUDE_BINARY`) is switched by M1′
/// ([`real_agent_is_switched_by_m1_prime`]), with Claude Code's
/// non-essential traffic off.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_code_is_switched_by_m1_prime() {
    real_agent_is_switched_by_m1_prime("claude", "AH_CLAUDE_BINARY", CLAUDE_HERMETIC_ENV).await;
}

// ---------------------------------------------------------------------------
// The interactive Codex TUI on a held login: the user's hook trust
// ---------------------------------------------------------------------------

/// The user's own Codex hooks in the Codex configuration directory
/// `codex_dir`, trusted the way Codex records the trust (keyed by each
/// declaring file's path): a `UserPromptSubmit` hook in `config.toml` and
/// another in `hooks.json`, each appending a line to its marker in
/// `device`'s directory. Returns the markers (`config.toml`'s,
/// `hooks.json`'s).
fn write_trusted_user_codex_hooks(device: &Device, codex_dir: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(codex_dir).expect("codex configuration directory");
    let codex_dir = codex_dir.canonicalize().expect("canonical codex directory");
    let hook = |marker: &Path| {
        format!(
            "cat > /dev/null; echo ran >> {}",
            private_tmux::shell_quote(&marker.display().to_string())
        )
    };
    let config_marker = device.dir.path().join("config-hook.log");
    let json_marker = device.dir.path().join("hooks-json-hook.log");
    let trust = |file: &str, marker: &Path| {
        format!(
            "[hooks.state.{}]\ntrusted_hash = {}\n",
            toml::Value::String(format!(
                "{}:user_prompt_submit:0:0",
                codex_dir.join(file).display()
            )),
            toml::Value::String(ah_agents::agent_compaction::launch::codex_hook_trust_hash(
                "user_prompt_submit",
                &hook(marker),
            )),
        )
    };
    // No analytics and no update check: nothing the relay would tunnel.
    std::fs::write(
        codex_dir.join("config.toml"),
        format!(
            "check_for_update_on_startup = false\n\n[analytics]\nenabled = false\n\n\
             [[hooks.UserPromptSubmit]]\n[[hooks.UserPromptSubmit.hooks]]\ntype = \"command\"\n\
             command = {}\n\n{}\n{}",
            toml::Value::String(hook(&config_marker)),
            trust("config.toml", &config_marker),
            trust("hooks.json", &json_marker),
        ),
    )
    .expect("user config.toml");
    std::fs::write(
        codex_dir.join("hooks.json"),
        serde_json::to_vec_pretty(&json!({"hooks": {"UserPromptSubmit": [
            {"hooks": [{"type": "command", "command": hook(&json_marker)}]}
        ]}}))
        .expect("hooks.json"),
    )
    .expect("user hooks.json");
    (config_marker, json_marker)
}

/// The keys of the `hooks.state` table in `codex_dir`'s `config.toml`.
fn user_hook_state_keys(codex_dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(codex_dir.join("config.toml")).unwrap_or_default();
    let config: toml::Table = toml::from_str(&text).unwrap_or_default();
    let mut keys: Vec<String> = config
        .get("hooks")
        .and_then(|hooks| hooks.get("state"))
        .and_then(toml::Value::as_table)
        .map(|state| state.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

/// A shell command running `ah codex` interactively on `device` as `ai
/// --ah-lite codex` does (`--no-sandbox --working-copy in-place
/// --fs-snapshots disable --home-isolation <home_isolation>`), the proxy
/// choosing the account, with only the device's environment; it then prints
/// `AH-EXITED <status>` and keeps the pane open.
fn interactive_codex_script(device: &Device, codex: &Path, home_isolation: &str) -> String {
    let quote = private_tmux::shell_quote;
    let mut vars: Vec<(&str, String)> = vec![
        ("PATH", std::env::var("PATH").unwrap_or_default()),
        ("HOME", device.home.display().to_string()),
        // `_AH_TEST_HOME` makes the device's HOME the caller's own home, so
        // a host-home launch runs there and never in the real one.
        ("_AH_TEST_HOME", device.home.display().to_string()),
        (
            "XDG_CONFIG_HOME",
            device.home.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME",
            device.home.join(".local/share").display().to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            device.home.join(".cache").display().to_string(),
        ),
        ("XDG_STATE_HOME", device.state.display().to_string()),
        ("AH_HOME", device.ah_home.display().to_string()),
        (
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy").display().to_string(),
        ),
        (
            "AH_REQUEST_CAPTURE_OUT_DIR",
            device.relay_out.display().to_string(),
        ),
        ("AH_CODEX_BINARY", codex.display().to_string()),
        ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1".to_string()),
        ("TERM", "xterm-256color".to_string()),
    ];
    for keep in ["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"] {
        if let Ok(value) = std::env::var(keep) {
            vars.push((keep, value));
        }
    }
    if let Some(shim) = ah_test_paths::find_shared_library("ah_command_trace_shim") {
        vars.push(("AH_CMDTRACE_SHIM_PATH", shim.display().to_string()));
    }
    let env: Vec<String> =
        vars.iter().map(|(key, value)| format!("{key}={}", quote(value))).collect();
    format!(
        "cd {work} && env -i {env} {ah} codex --no-sandbox --working-copy in-place \
         --fs-snapshots disable --home-isolation {home_isolation} -- \
         --dangerously-bypass-approvals-and-sandbox; echo AH-EXITED $?; sleep 600",
        work = quote(&device.work.display().to_string()),
        env = env.join(" "),
        ah = quote(env!("CARGO_BIN_EXE_ah")),
    )
}

/// Drive one interactive launch in a private tmux pane: reach the composer
/// (confirming folder trust on the way), submit a prompt, wait for the
/// simulated answer, quit. `Err` names what failed, with the screen. Every
/// screen polled is checked for Codex's hooks review, which fails the run.
fn drive_interactive_codex(
    script: &str,
    tmux_dir: &Path,
    label: &str,
) -> Result<Vec<String>, String> {
    use private_tmux::{CODEX_HOOKS_REVIEW, CodexStart};
    let tmux = private_tmux::PrivateTmux::start(tmux_dir, label, script, 160, 45);
    let mut screens: Vec<String> = Vec::new();
    let review: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
    let watch = |screen: &str| {
        let mut review = review.borrow_mut();
        if review.is_none() && screen.contains(CODEX_HOOKS_REVIEW) {
            *review = Some(screen.to_string());
        }
    };
    let timeout = STEP_TIMEOUT * 2;
    match private_tmux::start_codex(&tmux, timeout)? {
        CodexStart::Composer(screen) => screens.push(screen),
        CodexStart::HooksReview(screen) => {
            return Err(format!("Codex opened its hooks review; screen:\n{screen}"));
        }
    }
    tmux.type_text("Reply with one short sentence.");
    std::thread::sleep(Duration::from_millis(500));
    tmux.keys(&["Enter"]);
    let answered = tmux
        .wait_until(timeout, &watch, |screen| screen.contains(SIM_ANSWER_TEXT))
        .map_err(|screen| format!("no simulated answer on the screen; screen:\n{screen}"))?;
    screens.push(answered);
    if let Some(screen) = review.borrow_mut().take() {
        return Err(format!("Codex opened its hooks review; screen:\n{screen}"));
    }
    // Quit, so the relay and Codex end with the launch.
    tmux.type_text("/quit");
    std::thread::sleep(Duration::from_millis(500));
    tmux.keys(&["Enter"]);
    let exited = tmux.wait_until(STEP_TIMEOUT, |_| {}, |screen| screen.contains("AH-EXITED"));
    screens.push(exited.unwrap_or_else(|screen| format!("(did not exit)\n{screen}")));
    Ok(screens)
}

/// FC4 UXFIX 5 (HL18 of
/// `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`,
/// decision Q101): the real Codex TUI, launched interactively in remote mode
/// on a held login, starts without "Hooks need review" although its
/// `CODEX_HOME` is the session-scoped `held-login-<id>/`, and the user's own
/// trusted hooks run when a prompt is submitted; nothing adds trust state to
/// the user's `config.toml`.
///
/// - **Host home** (`--home-isolation host`, the `ai --ah-lite` launch): the
///   directory links the user's `~/.codex/config.toml` and `hooks.json`.
/// - **Isolated home**: the directory links the managed home's
///   `.codex/config.toml` and `hooks.json` (a held-login launch copies
///   nothing of the caller's `~/.codex` into it), whose hooks the user
///   trusted there.
///
/// In both, the `config.toml` hook and the `hooks.json` hook run.
///
/// That a changed or never-trusted hook is still reviewed is shown by
/// `codex_hook_trust_e2e.rs` (`real_codex_isolated_home_still_reviews_a_changed_hook`)
/// and the unit tests of `ah_agents::codex_hook_trust`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_codex_tui_on_a_held_login_asks_no_hooks_review() {
    if !private_tmux::tmux_available() {
        missing_agent("tmux is not installed");
        return;
    }
    let (codex, version) = match real_agent("AH_CODEX_BINARY", "codex") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real Codex CLI is unavailable: {reason}"));
            return;
        }
    };
    let mut log = TestLog::new("e2e_real_codex_tui_on_a_held_login_asks_no_hooks_review");
    log.line(format!("codex: {} ({version})", codex.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(60)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    // A short directory for the tmux socket.
    let tmux_dir = tempfile::Builder::new().prefix("ahux").tempdir_in("/tmp").expect("tmux dir");

    for home_isolation in ["host", "isolated"] {
        let device = Device::new(&server, &proxy);
        // The directory the session-scoped one links.
        let codex_dir = match home_isolation {
            "host" => device.home.join(".codex"),
            _ => device.ah_home.join("agents/codex/.codex"),
        };
        let (config_marker, json_marker) = write_trusted_user_codex_hooks(&device, &codex_dir);
        let trust_before = user_hook_state_keys(&codex_dir);
        let script = interactive_codex_script(&device, &codex, home_isolation);
        let tmux_path = tmux_dir.path().join(home_isolation);
        let label = format!("held-{home_isolation}");
        let driven = tokio::task::spawn_blocking(move || {
            drive_interactive_codex(&script, &tmux_path, &label)
        })
        .await
        .expect("drive the TUI");
        log_records(&mut log, &sim, &proxy);
        let screens = match driven {
            Ok(screens) => screens,
            Err(failure) => log.fail(format!("{home_isolation} home: {failure}")),
        };
        for screen in &screens {
            log.line(format!("== {home_isolation} home screen\n{screen}"));
        }
        log.check(
            sim.inferences()
                .iter()
                .any(|record| record.path.starts_with("/backend-api/codex/")),
            format!("{home_isolation} home: codex ran on the held login (ChatGPT mode)"),
        );
        log.check(
            std::fs::read_to_string(&config_marker).is_ok_and(|text| text.contains("ran")),
            format!("{home_isolation} home: the user's config.toml hook ran"),
        );
        log.check(
            std::fs::read_to_string(&json_marker).is_ok_and(|text| text.contains("ran")),
            format!("{home_isolation} home: the user's hooks.json hook ran"),
        );
        log.check(
            user_hook_state_keys(&codex_dir) == trust_before,
            format!(
                "{home_isolation} home: no hook trust was written to the user's config.toml: {:?}",
                user_hook_state_keys(&codex_dir)
            ),
        );
        let _ = std::fs::remove_file(&config_marker);
        let _ = std::fs::remove_file(&json_marker);
    }
}

/// Decision Q127 (`specs/Remote-LLM-Proxy-Placeholder-Logins.md`): an ACP
/// client whose agent is the real Codex bridged through the real
/// `codex-acp` (`@agentclientprotocol/codex-acp` 1.0 or later,
/// `AH_CODEX_ACP_BINARY` else `PATH`; Codex from `CODEX_PATH`, the Codex under
/// test), launched in remote mode on a held ChatGPT login with the caller's
/// own home (`ah agent start --agent acp --home-isolation host`), keeps the
/// user's hook trust. The bridged Codex runs in the session-scoped
/// `held-login-<id>/`, which links the user's `~/.codex/config.toml` and
/// `hooks.json` under new paths; the bridge passes no `-c` on, so the
/// re-keyed trust reaches Codex only in the bridge's `CODEX_CONFIG`. A
/// non-interactive Codex skips an untrusted hook without asking, so the
/// evidence is that both of the user's trusted hooks ran when the prompt
/// was submitted. The turn completes on the held login, and the user's Codex
/// files and the operator's real `~/.codex/config.toml` and `hooks.json` are
/// byte-identical afterwards.
///
/// Skips without the current bridge (the deprecated
/// `@zed-industries/codex-acp` is not covered) or without Codex.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_bridged_codex_on_a_held_login_keeps_the_users_hook_trust() {
    let (codex, version) = match real_agent("AH_CODEX_BINARY", "codex") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real Codex CLI is unavailable: {reason}"));
            return;
        }
    };
    let (bridge, bridge_version) = match codex_acp_bridge::current_codex_acp() {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the codex-acp bridge is unavailable: {reason}"));
            return;
        }
    };
    let mut log = TestLog::new("e2e_bridged_codex_on_a_held_login_keeps_the_users_hook_trust");
    log.line(format!(
        "codex: {} ({version})\nbridge: {} ({bridge_version})",
        codex.display(),
        bridge.display()
    ));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let device = Device::new(&server, &proxy);
    let codex_dir = device.home.join(".codex");
    let (config_marker, json_marker) = write_trusted_user_codex_hooks(&device, &codex_dir);
    let user_files_before = files_under(&[codex_dir.as_path()])
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).expect("user codex file");
            (path, bytes)
        })
        .collect::<Vec<_>>();
    let operator_before = codex_acp_bridge::operator_codex_files();

    let codex_path = codex.display().to_string();
    let launched = launch_with(
        &device,
        "acp",
        HELD_CODEX,
        &bridge,
        "codex-acp-hooks",
        &[
            ("CODEX_PATH", codex_path.as_str()),
            ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
        ],
        &[],
        None,
        LaunchOptions {
            host_home: true,
            ..LaunchOptions::default()
        },
        &mut log,
    )
    .await;
    log_records(&mut log, &sim, &proxy);
    log.check(
        launched.status.success(),
        format!(
            "the ACP client bridged to the real Codex succeeded ({})",
            launched.status
        ),
    );
    log.check(
        sim.inferences()
            .iter()
            .any(|record| record.path.starts_with("/backend-api/codex/")),
        "the bridged Codex ran on the held login (ChatGPT mode)",
    );
    log.check(
        std::fs::read_to_string(&config_marker).is_ok_and(|text| text.contains("ran")),
        "the user's trusted config.toml hook ran in the bridged Codex",
    );
    log.check(
        std::fs::read_to_string(&json_marker).is_ok_and(|text| text.contains("ran")),
        "the user's trusted hooks.json hook ran in the bridged Codex",
    );
    let user_files_after = files_under(&[codex_dir.as_path()])
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).expect("user codex file");
            (path, bytes)
        })
        .collect::<Vec<_>>();
    log.check(
        user_files_after == user_files_before,
        format!(
            "the user's Codex files are byte-identical (trust keys now {:?})",
            user_hook_state_keys(&codex_dir)
        ),
    );
    log.check(
        codex_acp_bridge::operator_codex_files() == operator_before,
        "the operator's real ~/.codex config.toml and hooks.json are byte-identical",
    );
}

// ---------------------------------------------------------------------------
// The real agy TUI on a Google login the proxy serves (FC4 UXFIX 7)
// ---------------------------------------------------------------------------

/// agy's interstitial before it is signed in (agy 1.3.5 and 1.4.9), which it
/// draws on the alternate screen.
const AGY_NOT_SIGNED_IN: &str = "You are currently not signed in";
/// agy's sign-in menu, which follows the interstitial when signing in takes
/// longer than agy waits.
const AGY_LOGIN_MENU: &str = "Select login method";
/// The last line of agy's session screen (its composer's hint).
const AGY_COMPOSER: &str = "? for shortcuts";

/// The device user's own agy state in their HOME, as on a host where agy has
/// been used: onboarding done, settings, and a login of the user's own (a fake
/// test value, which a remote-mode launch must neither present nor need).
fn seed_device_agy_state(device: &Device) {
    let cli = device.home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(cli.join("cache")).expect("agy cache dir");
    std::fs::write(
        cli.join("cache/onboarding.json"),
        json!({
            "consumerOnboardingComplete": true,
            "enterpriseOnboardingComplete": false,
            "onboardingComplete": true,
        })
        .to_string(),
    )
    .expect("onboarding");
    std::fs::write(
        cli.join("settings.json"),
        json!({ "toolPermission": "always-proceed", "allowNonWorkspaceAccess": true }).to_string(),
    )
    .expect("settings");
    std::fs::write(
        cli.join("antigravity-oauth-token"),
        json!({
            "auth_method": "consumer",
            "token": {
                "access_token": "ya29.fake-device-users-own-login",
                "token_type": "Bearer",
                "refresh_token": "1//fake-device-users-own-refresh",
                "expiry": (chrono::Utc::now() + chrono::Duration::days(365)).to_rfc3339(),
            },
        })
        .to_string(),
    )
    .expect("own login");
}

/// A shell command running `ah agy` interactively on `device` as `ai
/// --ah-lite agy` does (`--no-sandbox --working-copy in-place --fs-snapshots
/// disable --home-isolation host`, recorded, so in the session viewer, or
/// with `no_viewer` in the headless mirror that writes agy's output to the
/// pane), on the proxy's Google login, with only the device's environment;
/// it then prints `AH-EXITED <status>` and keeps the pane open.
fn interactive_agy_script(device: &Device, agy: &Path, no_viewer: bool) -> String {
    let quote = private_tmux::shell_quote;
    let mut vars: Vec<(&str, String)> = vec![
        ("PATH", std::env::var("PATH").unwrap_or_default()),
        ("HOME", device.home.display().to_string()),
        // `_AH_TEST_HOME` makes the device's HOME the caller's own home, so
        // a host-home launch runs there and never in the real one.
        ("_AH_TEST_HOME", device.home.display().to_string()),
        (
            "XDG_CONFIG_HOME",
            device.home.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME",
            device.home.join(".local/share").display().to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            device.home.join(".cache").display().to_string(),
        ),
        ("XDG_STATE_HOME", device.state.display().to_string()),
        ("AH_HOME", device.ah_home.display().to_string()),
        (
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_executable("llm-api-proxy").display().to_string(),
        ),
        (
            "AH_REQUEST_CAPTURE_OUT_DIR",
            device.relay_out.display().to_string(),
        ),
        // As in `launch_as`: the adapter runs `AH_ANTIGRAVITY_BINARY`.
        ("AH_AGY_BINARY", agy.display().to_string()),
        ("AH_ANTIGRAVITY_BINARY", agy.display().to_string()),
        ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1".to_string()),
        ("TERM", "xterm-256color".to_string()),
    ];
    for keep in ["USER", "LOGNAME", "AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"] {
        if let Ok(value) = std::env::var(keep) {
            vars.push((keep, value));
        }
    }
    let env: Vec<String> =
        vars.iter().map(|(key, value)| format!("{key}={}", quote(value))).collect();
    format!(
        "cd {work} && env -i {env} {ah} agy --no-sandbox --working-copy in-place \
         --fs-snapshots disable --home-isolation host{viewer} --account {account} \
         --model agent-harbor-test 2>{stderr}; echo AH-EXITED $?; sleep 600",
        viewer = if no_viewer { " --no-viewer" } else { "" },
        work = quote(&device.work.display().to_string()),
        env = env.join(" "),
        ah = quote(env!("CARGO_BIN_EXE_ah")),
        account = AGY_GOOGLE,
        stderr = quote(&device.dir.path().join("ah-agy.stderr").display().to_string()),
    )
}

/// What one interactive agy run showed.
struct AgyTuiRun {
    /// The screen once agy's session was up.
    session: String,
    /// The screen once the simulated answer was on it.
    answered: Result<String, String>,
    /// Every screen polled that showed agy's session (its composer) and also
    /// the interstitial or the sign-in menu.
    stale: Vec<String>,
}

/// Drive the real agy TUI in a private tmux pane: wait for its session
/// screen, submit a prompt, wait for the simulated answer. Every screen is
/// checked for the interstitial left on the session screen.
fn drive_interactive_agy(script: &str, tmux_dir: &Path) -> Result<AgyTuiRun, String> {
    let tmux = private_tmux::PrivateTmux::start(tmux_dir, "agy", script, 160, 45);
    let stale: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
    let watch = |screen: &str| {
        if screen.contains(AGY_COMPOSER)
            && (screen.contains(AGY_NOT_SIGNED_IN) || screen.contains(AGY_LOGIN_MENU))
        {
            stale.borrow_mut().push(screen.to_string());
        }
    };
    let session = tmux
        .wait_until(STEP_TIMEOUT * 2, &watch, |screen| {
            screen.contains(AGY_COMPOSER) || screen.contains("AH-EXITED")
        })
        .map_err(|screen| format!("agy's session screen never appeared; screen:\n{screen}"))?;
    if session.contains("AH-EXITED") {
        return Err(format!("the launch ended; screen:\n{session}"));
    }
    // agy finishes signing in and loading its catalogue after the first
    // session screen; watch a while before typing.
    let _ = tmux.wait_until(Duration::from_secs(5), &watch, |_| false);
    tmux.type_text("Reply with one short sentence.");
    std::thread::sleep(Duration::from_millis(500));
    tmux.keys(&["Enter"]);
    let answered = tmux.wait_until(STEP_TIMEOUT, &watch, |screen| {
        screen.contains(AGY_ANSWER_TEXT)
    });
    let stale = stale.into_inner();
    Ok(AgyTuiRun {
        session,
        answered,
        stale,
    })
}

/// FC4 UXFIX 7 (HL19 of
/// `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`,
/// `specs/ah-agent-record.md` § 7.2): an interactive `ai --ah-lite agy` (`ah
/// agy --no-sandbox --working-copy in-place --fs-snapshots disable
/// --home-isolation host`, recorded) in remote mode on the proxy host's
/// Google login, in a private tmux pane, with the device user's own agy
/// state in the caller's HOME (`_AH_TEST_HOME`, never the real one).
///
/// agy draws "You are currently not signed in. Signing in..." (and, when
/// signing in takes a while, its sign-in menu) on the alternate screen, then
/// leaves it and draws its session on the main screen. The recorder strips
/// the switches; until HL19 it ignored the leave too, so the
/// interstitial stayed above agy's signed-in session. The session screen
/// must never show it, a submitted prompt must be answered, and every
/// upstream request must carry the proxy's own access token, never the
/// placeholder or the device user's login.
///
/// Mocks: as for every test of this file (the Google simulator, the Cloud
/// Code test server, the relay's local-tunnel seam); agy, `ah`, the recorder
/// and the proxy are real.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_agy_tui_on_a_proxy_google_login_leaves_no_not_signed_in_banner() {
    real_agy_tui_on_a_proxy_google_login_leaves_no_banner(false).await;
}

/// As [`e2e_real_agy_tui_on_a_proxy_google_login_leaves_no_not_signed_in_banner`],
/// with `--no-viewer`: the recorder's headless mirror writes agy's output to
/// the pane and emulates its leave from the alternate screen there
/// (`specs/ah-agent-record.md` § 7.2), so the pane never keeps the
/// interstitial above agy's session either (HL19).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_agy_tui_with_no_viewer_on_a_proxy_google_login_leaves_no_not_signed_in_banner() {
    real_agy_tui_on_a_proxy_google_login_leaves_no_banner(true).await;
}

/// The body of the two real-agy banner tests: the session viewer, or with
/// `no_viewer` the headless mirror.
#[cfg(target_os = "linux")]
async fn real_agy_tui_on_a_proxy_google_login_leaves_no_banner(no_viewer: bool) {
    if !private_tmux::tmux_available() {
        missing_agent("tmux is not installed");
        return;
    }
    let (agy, version) = match real_agent("AH_AGY_BINARY", "agy") {
        Ok(found) => found,
        Err(reason) => {
            missing_agent(&format!("the real agy CLI is unavailable: {reason}"));
            return;
        }
    };
    let mut log = TestLog::new(if no_viewer {
        "e2e_real_agy_tui_with_no_viewer_on_a_proxy_google_login"
    } else {
        "e2e_real_agy_tui_on_a_proxy_google_login"
    });
    log.line(format!(
        "agy: {} ({version}), no_viewer: {no_viewer}",
        agy.display()
    ));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    // The stored access token stays valid: the proxy presents it as it is.
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    // agy asks for a conversation title besides the turn itself.
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "agy", AGY_ANSWER_TEXT, 8).await;
    sim.set_cloud_code_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    let client = ah_agents::antigravity::agy_google_oauth_client_from_binary(&agy)
        .expect("the agy binary embeds a Google OAuth client secret");
    sim.set_google_client(&client.client_id, &client.client_secret_candidates);
    proxy.record_google_oauth_client(AGY_GOOGLE, &client).await;
    let device = Device::new(&server, &proxy);
    seed_device_agy_state(&device);
    // A short directory for the tmux socket.
    let tmux_dir = tempfile::Builder::new().prefix("ahux7").tempdir_in("/tmp").expect("tmux dir");

    let script = interactive_agy_script(&device, &agy, no_viewer);
    let tmux_path = tmux_dir.path().join("agy");
    let driven = tokio::task::spawn_blocking(move || drive_interactive_agy(&script, &tmux_path))
        .await
        .expect("drive the TUI");
    log_records(&mut log, &sim, &proxy);
    let run = match driven {
        Ok(run) => run,
        Err(failure) => log.fail(format!(
            "{failure}\nah stderr:\n{}",
            std::fs::read_to_string(device.dir.path().join("ah-agy.stderr")).unwrap_or_default()
        )),
    };
    log.line(format!("== the session screen\n{}", run.session));
    // The evidence a reviewer reads in the run's output.
    eprintln!("== the session screen\n{}", run.session);
    for screen in &run.stale {
        log.line(format!(
            "== a session screen with the interstitial\n{screen}"
        ));
    }
    log.check(
        run.stale.is_empty(),
        format!(
            "no screen of agy's session showed \"{AGY_NOT_SIGNED_IN}\" or \"{AGY_LOGIN_MENU}\" \
             ({} did; the first:\n{})",
            run.stale.len(),
            run.stale.first().map(String::as_str).unwrap_or("")
        ),
    );
    match &run.answered {
        Ok(screen) => {
            log.line(format!("== after the prompt\n{screen}"));
            log.check(
                !screen.contains(AGY_NOT_SIGNED_IN),
                "the answered screen does not say agy is not signed in",
            );
        }
        Err(screen) => log.fail(format!("no simulated answer on the screen:\n{screen}")),
    }
    let requests: Vec<_> = sim
        .inferences()
        .into_iter()
        .filter(|record| record.style == Style::Google)
        .collect();
    log.check(
        requests.iter().any(|record| {
            record.path.starts_with("/v1internal:streamGenerateContent") && record.status == 200
        }),
        "agy's turn reached the simulated Cloud Code",
    );
    log.check(
        !requests.is_empty()
            && requests.iter().all(|record| {
                record.authorization.starts_with("Bearer google-at-")
                    && !record.authorization.contains(PLACEHOLDER)
                    && !record.authorization.contains("fake-device-users-own")
            }),
        format!(
            "every request upstream carried the proxy's access token, never the placeholder or \
             the device user's login: {:?}",
            requests.iter().map(|record| &record.authorization).collect::<Vec<_>>()
        ),
    );
}

/// The requests Claude Code 2.1.312 makes on a claude.ai subscription that
/// the proxy refused before decision Q104 (`remote_proxy_path_refused`), as
/// `(method, path)`.
const CLAUDE_Q104_CONNECTOR_REQUESTS: &[(&str, &str)] = &[
    ("POST", "/api/artifacts/mcp"),
    ("GET", "/mcp-registry/v0/servers"),
    ("GET", "/api/frame/contract/latest"),
];

/// Decision Q104, with the real Claude Code TUI in the fleet's environment:
/// `ah claude --no-sandbox --working-copy in-place --fs-snapshots disable
/// --home-isolation host` (the `ai --ah-lite claude` composition) on the
/// proxy host's held claude.ai login and on its setup token, without the
/// hermetic switches that turn Claude Code's non-essential traffic,
/// telemetry and auto-updater off (only the relay's local-tunnel seam keeps
/// the run off the network). For each account:
///
/// - a submitted prompt is answered through the proxy, whose model requests
///   upstream carry the account's credential, never a placeholder or the
///   user's own login;
/// - none of the claude.ai connector requests Claude Code makes on a
///   subscription ([`CLAUDE_Q104_CONNECTOR_REQUESTS`]) is refused
///   `remote_proxy_path_refused`, and those it made were forwarded;
/// - the relay's tunnel log (`relay-tunnels.jsonl`) records every request
///   Claude Code made through it: every provider tunnel opened, and the only
///   refusals the hosts the test seam keeps off the network, each with its
///   host and code;
/// - Claude Code runs with its auto-updater disabled by the launch itself
///   (`DISABLE_AUTOUPDATER=1`), which the environment given to `ah` does not
///   set.
///
/// `AH_CLAUDE_BINARY` picks the Claude Code (the fleet's 2.1.312 reproduces
/// the operator's report); `AH_TEST_REQUIRE_REAL_AGENTS=1` turns a missing
/// binary into a failure. Mocks: the rotating provider and the test server
/// behind it, as for every test of this file; the agent and `ah` are real.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_claude_tui_in_the_fleet_environment_reaches_its_connectors_and_logs_every_refusal()
 {
    let name = "e2e_real_claude_tui_in_the_fleet_environment";
    let Some((real, version)) = real_claude() else {
        return;
    };
    if !Command::new("tmux")
        .arg("-V")
        .reliable_output()
        .is_ok_and(|output| output.status.success())
    {
        missing_agent(&format!("{name}: tmux is not installed"));
        return;
    }
    let mut log = TestLog::new(name);
    log.line(format!("claude: {} ({version})", real.display()));
    let work = tempfile::tempdir().expect("work");
    let server = Server::start().await;
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let backend =
        CloudCodeBackend::start_for(work.path(), &mut log, "claude", CLAUDE_ANSWER_TEXT, 8).await;
    sim.set_anthropic_backend(&backend.url());
    let proxy = Proxy::start(&server, &sim, work.path(), &mut log).await;
    // The fleet's environment: no `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`,
    // `DISABLE_TELEMETRY`, `DISABLE_ERROR_REPORTING` or `DISABLE_AUTOUPDATER`.
    let fleet_env: &[(&str, &str)] = &[
        (
            llm_api_proxy::remote::relay::REFUSE_LOCAL_TUNNELS_TEST_ENV,
            "1",
        ),
        ("AH_DISABLE_KEYCHAIN_FALLBACK", "1"),
    ];
    for account in [HELD_CLAUDE, CLAUDE_SETUP_ACCOUNT] {
        let sent = sim.inferences().len();
        let refused_before = path_refusals(&proxy).len();
        let run = run_real_claude_tui(
            &mut log,
            work.path(),
            &real,
            &server,
            &proxy,
            account,
            Some("Reply with one short sentence."),
            fleet_env,
        )
        .await;
        log_records(&mut log, &sim, &proxy);
        let requests = claude_model_requests(&sim, sent);
        log.check(
            requests.iter().any(|(status, _, _)| *status == 200)
                && requests.iter().all(|(_, _, authorization)| {
                    !authorization.contains(PLACEHOLDER)
                        && !authorization.contains("fake-device-users-own-login")
                }),
            format!("{account}: the model requests reached the provider with the account's credential: {requests:?}"),
        );
        let refused: Vec<String> = path_refusals(&proxy).into_iter().skip(refused_before).collect();
        log.line(format!("{account}: paths the proxy refused: {refused:?}"));
        for (method, path) in CLAUDE_Q104_CONNECTOR_REQUESTS {
            log.check(
                !refused.iter().any(|line| {
                    line.contains(&format!("method={method}"))
                        && line.contains(&format!("path={path}"))
                }),
                format!("{account}: {method} {path} is not refused"),
            );
        }
        let tunnels = &run.tunnels;
        log.check(
            tunnels
                .iter()
                .any(|line| line["host"] == "api.anthropic.com" && line["outcome"] == "tunnelled"),
            format!("{account}: the relay's tunnel log records the provider tunnels"),
        );
        log.check(
            tunnels.iter().all(|line| {
                line["outcome"] == "tunnelled"
                    || (line["route"] == "device"
                        && line["code"] == "remote_relay_tunnel_refused"
                        && line["host"].as_str().is_some_and(|host| !host.is_empty()))
            }),
            format!(
                "{account}: the relay refused nothing but the hosts the test seam keeps off the \
                 network, each logged with its host and code: {tunnels:?}"
            ),
        );
        log.check(
            run.updater_disabled,
            format!("{account}: Claude Code ran with DISABLE_AUTOUPDATER=1, set by the launch"),
        );
    }
    // The forwarded connector requests (vacuity: the TUI did make them).
    let forwarded: Vec<String> = proxy
        .capture_log()
        .iter()
        .map(|entry| {
            format!(
                "{} {}",
                entry["method"].as_str().unwrap_or(""),
                entry["path"].as_str().unwrap_or("")
            )
        })
        .filter(|request| {
            CLAUDE_Q104_CONNECTOR_REQUESTS
                .iter()
                .any(|(method, path)| request == &format!("{method} {path}"))
        })
        .collect();
    log.line(format!("forwarded connector requests: {forwarded:?}"));
    log.check(
        !forwarded.is_empty(),
        "Claude Code made at least one of the connector requests, and the proxy forwarded it",
    );
}

/// The proxy's `remote_proxy_path_refused` log lines, without colour.
fn path_refusals(proxy: &Proxy) -> Vec<String> {
    proxy
        .output()
        .lines()
        .map(strip_ansi)
        .filter(|line| line.contains("remote_proxy_path_refused"))
        .collect()
}

/// Every line of the relay tunnel logs (decision Q104) under `device`'s
/// relay output directory.
fn relay_tunnel_log(device: &Device) -> Vec<Value> {
    files_under(&[device.relay_out.as_path()])
        .into_iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name == llm_api_proxy::remote::relay_log::TUNNEL_LOG_FILE_NAME)
        })
        .flat_map(|path| {
            std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .collect::<Vec<_>>()
        })
        .collect()
}
