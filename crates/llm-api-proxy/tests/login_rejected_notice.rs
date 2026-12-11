// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-AREQ3 (`specs/Session-Activity-States.md` § An expired login): the
//! proxy tells the session's recorder when it passed the provider's refusal
//! of the agent's login (a provider `401`) on to the agent, as a
//! `LoginRejected` notification, through each local proxy path: the
//! request-rewriting proxy (`llm-api-proxy proxy`) and the TLS MITM
//! (`llm-api-proxy raw-tls-mitm`) over HTTP.
//!
//! Each test sends one agent turn the provider answers as scripted, acting
//! as the recorder with the recorder's own client
//! (`ah_core::expected_events_client::ExpectedEventsClient`) on the proxy's
//! notification socket. The negatives: the organization refusal's `401`
//! form, an answer that is not a `401`, and a recorder that did not declare
//! it reads the notice.
//!
//! ## Mocks, justified
//!
//! The provider is the scenario LLM mock (`llm-api-proxy test-server`): a
//! provider refusing an expired login cannot be produced on demand from a
//! live provider, and the mock scripts exactly the answers the proxy
//! classifies. The agent's turn is sent by the test with the request shape
//! Codex sends: what is under test is the proxy and the recorder's client,
//! the production code, not the agent.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::expected_events_client::{ExpectedEventRequest, ExpectedEventsClient};
use llm_api_proxy::notification_socket::NOTIFICATION_LOGIN_REJECTED_ENV;
use serde_json::{Value, json};
use tokio::process::Command;

const SESSION_KEY: &str = "test-key-main_agent";
const MAPPED_MODEL: &str = "gpt-5.1-codex";
const AGENT_MODEL: &str = "gpt-5.5";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyPath {
    Rewriting,
    MitmHttp,
}

/// The provider answers the turn with `status` and `message`.
fn error_scenario(status: u16, error_type: &str, message: &str) -> String {
    format!(
        r#"name: "login_rejected"
timeline:
  - llmResponse:
      - error:
          errorType: {error_type}
          code: {error_type}
          statusCode: {status}
          message: "{message}"
"#
    )
}

const ANSWER: &str = r#"name: "answered"
timeline:
  - llmResponse:
      - assistant:
          - [0, "pong"]
"#;

fn proxy_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_llm-api-proxy"))
}

async fn wait_for_port(file: &Path, needle: &str) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(file) {
            if let Some(port) = text.split(needle).nth(1).and_then(|rest| {
                rest.trim_start()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|digits| digits.parse().ok())
            }) {
                return port;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{} never reported its port",
            file.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn spawn_proxy_process(
    args: &[String],
    env: &[(&str, &std::ffi::OsStr)],
    log: &Path,
) -> tokio::process::Child {
    let out = std::fs::File::create(log).expect("create process log");
    let err = out.try_clone().expect("clone process log");
    Command::new(proxy_bin())
        .args(args)
        .envs(env.iter().copied())
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn llm-api-proxy")
}

fn agent_request() -> Value {
    json!({
        "model": AGENT_MODEL,
        "instructions": "You are Codex, a coding agent.",
        "input": [{"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "fix the failing test"}]}],
        "store": false,
        "stream": true
    })
}

/// The scenario mock, a proxy of `path` in front of it, and the recorder's
/// client on its notification socket.
struct Rig {
    path: ProxyPath,
    _dir: tempfile::TempDir,
    _socket_dir: tempfile::TempDir,
    _mock: tokio::process::Child,
    _proxy: tokio::process::Child,
    proxy_port: u16,
    ca_pem: Option<String>,
    notices: Arc<Mutex<Vec<ExpectedEventRequest>>>,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Rig {
    /// `declared`: whether the recorder declared it reads the notice.
    async fn start(path: ProxyPath, scenario: &str, declared: bool) -> Self {
        let dir = tempfile::Builder::new().prefix("login-rejected-").tempdir().expect("dir");
        let scenario_file = dir.path().join("scenario.yaml");
        std::fs::write(&scenario_file, scenario).expect("write scenario");
        let mock_log = dir.path().join("scenario-mock.log");
        let mock = spawn_proxy_process(
            &[
                "test-server".into(),
                "--port".into(),
                "0".into(),
                "--scenario-file".into(),
                scenario_file.display().to_string(),
                "--agent-type".into(),
                "codex".into(),
            ],
            &[],
            &mock_log,
        );
        let mock_port = wait_for_port(&mock_log, "listening on port").await;
        let mock_url = format!("http://127.0.0.1:{mock_port}");
        let socket_dir = tempfile::Builder::new().prefix("lr-").tempdir_in("/tmp").expect("dir");
        let socket = socket_dir.path().join("n.sock");
        let proxy_log = dir.path().join("proxy.log");
        let readers: Vec<(&str, &std::ffi::OsStr)> = if declared {
            vec![(NOTIFICATION_LOGIN_REJECTED_ENV, socket.as_os_str())]
        } else {
            Vec::new()
        };
        let (proxy, proxy_port, ca_pem) = match path {
            ProxyPath::Rewriting => {
                let proxy = spawn_proxy_process(
                    &[
                        "proxy".into(),
                        "--port".into(),
                        "0".into(),
                        "--api-key".into(),
                        "placeholder".into(),
                        "--notification-socket".into(),
                        socket.display().to_string(),
                    ],
                    &readers,
                    &proxy_log,
                );
                let port = wait_for_port(&proxy_log, "listening on port").await;
                let prepared = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .expect("http client")
                    .post(format!("http://127.0.0.1:{port}/prepare-session"))
                    .json(&json!({
                        "api_key": SESSION_KEY,
                        "providers": [{
                            "name": "openai",
                            "base_url": format!("{mock_url}/v1"),
                            "headers": {"authorization": "Bearer upstream-placeholder"},
                        }],
                        "model_mappings": [{
                            "source_pattern": "gpt",
                            "provider": "openai",
                            "model": MAPPED_MODEL,
                        }],
                        "default_provider": "openai",
                        "auto_switch_enabled": false,
                    }))
                    .send()
                    .await
                    .expect("prepare-session");
                assert!(
                    prepared.status().is_success(),
                    "prepare-session: {prepared:?}"
                );
                (proxy, port, None)
            }
            ProxyPath::MitmHttp => {
                let ca = llm_api_proxy::mitm::generate_ca("login rejected test CA").expect("CA");
                let (cert, key) = llm_api_proxy::mitm::write_ca_to_dir(&ca, &dir.path().join("ca"))
                    .expect("CA files");
                let proxy = spawn_proxy_process(
                    &[
                        "raw-tls-mitm".into(),
                        "--port".into(),
                        "0".into(),
                        "--ca-cert".into(),
                        cert.display().to_string(),
                        "--ca-key".into(),
                        key.display().to_string(),
                        "--route".into(),
                        format!("api.openai.com={mock_url},backend={mock_url}"),
                        "--disable-http2".into(),
                        "--notification-socket".into(),
                        socket.display().to_string(),
                    ],
                    &readers,
                    &proxy_log,
                );
                let port = wait_for_port(&proxy_log, "Raw TLS MITM listening on 127.0.0.1:").await;
                (proxy, port, Some(ca.cert_pem))
            }
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut client = loop {
            match ExpectedEventsClient::connect(&socket).await {
                Ok(client) => break client,
                Err(error) => {
                    assert!(Instant::now() < deadline, "notification socket: {error}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        let notices: Arc<Mutex<Vec<ExpectedEventRequest>>> = Arc::default();
        let sink = notices.clone();
        let reader = tokio::spawn(async move {
            while let Ok(request) = client.recv_request().await {
                sink.lock().expect("notices").push(request);
            }
        });
        Self {
            path,
            _dir: dir,
            _socket_dir: socket_dir,
            _mock: mock,
            _proxy: proxy,
            proxy_port,
            ca_pem,
            notices,
            reader,
        }
    }

    /// Send one agent turn; the status the agent read.
    async fn send_agent_turn(&self) -> u16 {
        let response = match self.path {
            ProxyPath::Rewriting => reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("client")
                .post(format!("http://127.0.0.1:{}/v1/responses", self.proxy_port))
                .bearer_auth(SESSION_KEY),
            ProxyPath::MitmHttp => {
                let ca = self.ca_pem.as_deref().expect("the MITM's CA");
                reqwest::Client::builder()
                    .no_proxy()
                    .resolve("api.openai.com", ([127, 0, 0, 1], self.proxy_port).into())
                    .add_root_certificate(
                        reqwest::Certificate::from_pem(ca.as_bytes()).expect("CA"),
                    )
                    .build()
                    .expect("client")
                    .post(format!(
                        "https://api.openai.com:{}/v1/responses",
                        self.proxy_port
                    ))
                    .bearer_auth("agent-session-token")
            }
        }
        .json(&agent_request())
        .send()
        .await
        .expect("agent turn");
        let status = response.status().as_u16();
        let _ = response.text().await;
        status
    }

    /// The login refusals the recorder read, after the notices settled.
    async fn login_rejections(&self) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.notices
            .lock()
            .expect("notices")
            .iter()
            .filter_map(|notice| match notice {
                ExpectedEventRequest::LoginRejected(rejected) => {
                    Some(String::from_utf8_lossy(&rejected.provider_host).into_owned())
                }
                _ => None,
            })
            .collect()
    }
}

const EXPIRED: &str = "OAuth token has expired.";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_provider_401_passed_on_is_announced_on_every_local_path() {
    for path in [ProxyPath::Rewriting, ProxyPath::MitmHttp] {
        let rig = Rig::start(
            path,
            &error_scenario(401, "authentication_error", EXPIRED),
            true,
        )
        .await;
        let status = rig.send_agent_turn().await;
        let rejections = rig.login_rejections().await;
        assert_eq!(
            rejections.len(),
            1,
            "{path:?}: the agent read {status}; {rejections:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_organization_refusal_and_other_answers_are_not_login_rejections() {
    let refusal = format!(
        "{} for this account",
        ah_credentials::account_health::ORGANIZATION_REFUSAL_PHRASE
    );
    for path in [ProxyPath::Rewriting, ProxyPath::MitmHttp] {
        for scenario in [
            error_scenario(401, "authentication_error", &refusal),
            error_scenario(403, "permission_error", "forbidden"),
            ANSWER.to_string(),
        ] {
            let rig = Rig::start(path, &scenario, true).await;
            let status = rig.send_agent_turn().await;
            assert!(
                rig.login_rejections().await.is_empty(),
                "{path:?} read {status} for {scenario}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorder_that_did_not_declare_the_notice_is_not_sent_it() {
    for path in [ProxyPath::Rewriting, ProxyPath::MitmHttp] {
        let rig = Rig::start(
            path,
            &error_scenario(401, "authentication_error", EXPIRED),
            false,
        )
        .await;
        rig.send_agent_turn().await;
        assert!(rig.login_rejections().await.is_empty(), "{path:?}");
    }
}
