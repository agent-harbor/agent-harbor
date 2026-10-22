// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(target_os = "linux")]

//! A device launches Codex and grok in remote mode with a login the proxy
//! host holds (`specs/Remote-LLM-Proxy.md` § What the device's agent sees;
//! Verification 5 and 7, decisions Q20, Q21, Q26 and Q27).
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
//! The real-binary test runs the real Codex CLI and the real grok CLI
//! (`AH_CODEX_BINARY` / `AH_GROK_BINARY`, else `PATH`; grok must be 1.0 or
//! newer) in place of the stand-in. A missing binary skips the test with a
//! message naming it; `AH_TEST_REQUIRE_REAL_AGENTS=1` makes that a failure.
//! Their homes and configuration directories are temporary: nothing reads or
//! writes this host's real `~/.codex` or `~/.grok`.
//!
//! Every token here is a fake test value.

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

struct Proxy {
    child: Option<Child>,
    port: u16,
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
        let credentials_dir = work.join("proxy-host-credentials");
        let vault = credentials_dir.join("vault");
        std::fs::create_dir_all(&vault).expect("vault dir");
        std::fs::write(
            vault.join("this-device.json"),
            json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
        )
        .expect("this-device.json");
        // The vault identity the registration's `vault_fingerprint` is the
        // hash of (an enrolled vault device always has one; a fake key).
        std::fs::write(
            vault.join("umk.json"),
            json!({ "ed25519_public": "11".repeat(32) }).to_string(),
        )
        .expect("umk.json");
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
        let mut stored = ah_credentials::storage::load_registry(&config).await.expect("registry");
        for entry in &mut stored.accounts {
            entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
            entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
        }
        ah_credentials::storage::save_registry(&config, &stored)
            .await
            .expect("save registry");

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
            .args(["--listen", "127.0.0.1:0"])
            .args(["--public-name", PUBLIC_NAME])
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
            .arg(&sim.ca_path);
        for route in sim.route_args() {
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
        format!("https://{PUBLIC_NAME}:{}", self.port)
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
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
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
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY";
        if ambient && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name) {
            command.env_remove(name);
        }
    }
    let binary_var = if agent == "codex" {
        "AH_CODEX_BINARY"
    } else {
        "AH_GROK_BINARY"
    };
    command
        .args([
            "agent",
            "start",
            "--agent",
            agent,
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--cwd",
        ])
        .arg(&device.work)
        .args(["--account", account])
        .args([
            "--session-id",
            &format!("ses-held-login-{run}"),
            "--prompt",
            "Reply with one short sentence.",
        ])
        .current_dir(&device.work)
        .env("HOME", &device.home)
        .env("XDG_CONFIG_HOME", device.home.join(".config"))
        .env("XDG_DATA_HOME", device.home.join(".local/share"))
        .env("XDG_CACHE_HOME", device.home.join(".cache"))
        .env("XDG_STATE_HOME", &device.state)
        .env("AH_HOME", &device.ah_home)
        .env(binary_var, binary)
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
    for (name, value) in OPERATOR_KEYS {
        command.env(name, value);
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

/// The session-scoped configuration directories (`held-login-*`) anywhere
/// on `device` (symbolic links are not followed).
fn placeholder_homes(device: &Device) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![device.dir.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            if entry.file_name().to_string_lossy().starts_with("held-login-") {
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
    std::fs::write(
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
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    (script, report)
}

/// Spec § What the device's agent sees: a remote-mode launch whose capture
/// session selects a held login writes the placeholder login in the agent's
/// own format into a session-scoped configuration directory (never the
/// persistent AH-managed home), points the agent at it, removes every
/// credential variable the operator exported, and leaves no real refresh or
/// access token anywhere on the device. The agent's request is presented
/// upstream with the proxy-held access token.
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
    let output = Command::new(&path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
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

/// The model requests (`POST .../responses`) the simulator received from
/// index `from` on, as `(status, generation)`.
fn model_requests(sim: &RotatingProviderSim, from: usize) -> Vec<(u16, Option<(usize, usize)>)> {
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
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider() {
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
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider() {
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
