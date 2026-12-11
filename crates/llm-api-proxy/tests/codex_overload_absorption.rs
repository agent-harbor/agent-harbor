// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider overload absorption with the real Codex CLI
//! (`specs/Halt-Discovery.md` § "Provider overload absorption", HD-AREQ1;
//! the "Overload absorption" entries of its Testing section).
//!
//! Every test runs the installed `codex` binary (`codex exec --json`) against
//! the scenario LLM mock (`llm-api-proxy test-server`), through one of the
//! proxy paths:
//!
//! - **request-rewriting**: `llm-api-proxy proxy`, Codex's provider
//!   `base_url` pointed at it, a `/prepare-session` route to the mock;
//! - **MITM over HTTP**: `llm-api-proxy raw-tls-mitm-launch` launching Codex
//!   with `HTTPS_PROXY` at the interceptor, Codex configured with an
//!   HTTP-only provider at `https://api.openai.com/v1`;
//! - **MITM over WebSocket**: the same launch with Codex's built-in `openai`
//!   provider, which speaks the Responses API over a WebSocket — the
//!   transport production Codex sessions use through the MITM.
//!
//! What Codex does with each signal is measured, not assumed:
//! [`codex_halts_on_each_overload_signal_without_the_proxy`] runs the same
//! scenarios with no proxy and pins the halts the proxy has to prevent.
//!
//! The second half measures Codex's own limits (HD-AREQ6, § "The proxy gives
//! up before the agent does"): how long Codex waits for response headers, for
//! a WebSocket upgrade and for the next stream event, how often it re-sends,
//! what a proxy hold looks like to it on each path, and whether each re-send
//! opens a fresh proxy budget. The spec records the values measured with
//! Codex's defaults; these tests scale the timeouts through Codex's provider
//! settings and keep its retry counts at their defaults.
//!
//! ## Mocks, justified
//!
//! The LLM is the scenario mock: provider overloads cannot be produced on
//! demand from a live provider, and the mock scripts exactly the shapes the
//! spec names (a `503` body, a `response.failed` before or after output).
//! Everything else — Codex, both proxy paths, the TLS interception — is the
//! production code.
//!
//! The timeout measurements talk to [`StallServer`], a loopback server that
//! stalls a request on purpose (no headers, headers and no event, a partial
//! answer) or answers it with the proxy's hand-off: a hang is exactly what is
//! measured, no live provider produces one on demand, and the scenario mock
//! always answers. Codex itself is the real binary.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use llm_api_proxy::notification_socket::{
    ExpectedEventRequest, NOTIFICATION_OVERLOAD_HOLD_ENV as OVERLOAD_HOLD_READERS_ENV,
    OverloadHoldData, RateLimitAbsorbedData, overload_hold_outcomes, overload_hold_phases,
    overload_hold_transports,
};
use serde_json::{Value, json};
use ssz::Decode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::{self, protocol::Role};

/// The proxy's log file in a run's log directory, at `info`: a test reads
/// the overload retries it logs. Named explicitly, so the `RUST_LOG` a test
/// runner inherits (an Agent Harbor session sets `error`) cannot hide them.
const PROXY_TRACE_LOG: &str = "proxy-trace.log";
/// Upper bound on one Codex run (its own retries included).
const CODEX_RUN_TIMEOUT: Duration = Duration::from_secs(90);
/// First overload backoff the proxies use in these tests: small, so six
/// absorbed overloads take about three seconds.
const TEST_INITIAL_BACKOFF_MS: &str = "50";
/// The Codex session key: the scenario mock answers any key, and the
/// request-rewriting proxy routes this one to the mock.
const SESSION_KEY: &str = "test-key-main_agent";
/// Codex's own words when it ends a turn on a provider overload.
const AT_CAPACITY: &str = "Selected model is at capacity";

/// The transport between Codex and the scenario mock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    /// No proxy: Codex talks to the mock directly (the baseline).
    Direct,
    /// `llm-api-proxy proxy` (request rewriting).
    Rewriting,
    /// TLS MITM, Codex on an HTTP-only provider.
    MitmHttp,
    /// TLS MITM, Codex's built-in provider over the Responses WebSocket.
    MitmWebSocket,
}

impl Transport {
    fn label(self) -> &'static str {
        match self {
            Transport::Direct => "direct",
            Transport::Rewriting => "rewriting",
            Transport::MitmHttp => "mitm-http",
            Transport::MitmWebSocket => "mitm-ws",
        }
    }
}

/// The proxied paths every behaviour must hold on.
const PROXY_PATHS: [Transport; 3] = [
    Transport::Rewriting,
    Transport::MitmHttp,
    Transport::MitmWebSocket,
];

/// What one Codex run produced.
#[derive(Debug)]
struct Run {
    path: Transport,
    /// Codex's `--json` events.
    events: Vec<Value>,
    /// `/responses` requests the scenario mock answered.
    upstream_requests: usize,
    /// The absorbed-overload (prevented-halt) notifications the proxy published.
    absorbed: Vec<RateLimitAbsorbedData>,
    /// The held-overload-sequence notices the proxy published (HD-AREQ6):
    /// its delivered hand-offs and the end of the sequence.
    holds: Vec<OverloadHoldData>,
    /// Where this run's logs are.
    log_dir: PathBuf,
}

impl Run {
    fn turn_completed(&self) -> bool {
        self.events.iter().any(|event| event["type"] == "turn.completed")
    }

    fn turn_failure(&self) -> Option<String> {
        self.events
            .iter()
            .find(|event| event["type"] == "turn.failed")
            .and_then(|event| event["error"]["message"].as_str())
            .map(str::to_string)
    }

    fn agent_messages(&self) -> Vec<String> {
        self.events
            .iter()
            .filter(|event| {
                event["type"] == "item.completed" && event["item"]["type"] == "agent_message"
            })
            .filter_map(|event| event["item"]["text"].as_str().map(str::to_string))
            .collect()
    }

    /// Top-level `error` events: what Codex reports about failed attempts
    /// (for example "Reconnecting... 1/5 (Selected model is at capacity…)").
    fn error_events(&self) -> Vec<String> {
        self.events
            .iter()
            .filter(|event| event["type"] == "error")
            .filter_map(|event| event["message"].as_str().map(str::to_string))
            .collect()
    }

    /// The held-overload-sequence notices of `phase`.
    fn holds_in(&self, phase: u8) -> Vec<&OverloadHoldData> {
        self.holds.iter().filter(|hold| hold.phase == phase).collect()
    }

    fn absorbed_attempts(&self) -> u32 {
        self.absorbed.iter().map(|event| event.attempts).sum()
    }

    /// The proxy's own log ([`PROXY_TRACE_LOG`]), empty on the direct path.
    fn proxy_log(&self) -> String {
        std::fs::read_to_string(self.log_dir.join(PROXY_TRACE_LOG)).unwrap_or_default()
    }

    fn context(&self) -> String {
        format!(
            "path={} upstream_requests={} absorbed={:?} holds={:?} events={} logs={}",
            self.path.label(),
            self.upstream_requests,
            self.absorbed
                .iter()
                .map(|event| (event.attempts, event.cumulative_wait_ms))
                .collect::<Vec<_>>(),
            self.holds
                .iter()
                .map(|hold| (hold.phase, hold.outcome, hold.handoffs, hold.attempts))
                .collect::<Vec<_>>(),
            serde_json::to_string(&self.events).unwrap_or_default(),
            self.log_dir.display()
        )
    }
}

fn proxy_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_llm-api-proxy"))
}

/// The Codex binary: `AH_CODEX_BINARY` (the launcher's own override), else
/// `codex` on `PATH`.
fn codex_bin() -> Option<PathBuf> {
    std::env::var_os("AH_CODEX_BINARY")
        .map(PathBuf::from)
        .or_else(|| which::which("codex").ok())
}

/// A per-run log directory, kept after the test so a failure can be read.
fn log_dir(test: &str, path: Transport) -> PathBuf {
    let dir = tempfile::Builder::new()
        .prefix(&format!("hd-overload-{test}-{}-", path.label()))
        .tempdir()
        .expect("create log dir")
        .keep();
    std::fs::create_dir_all(dir.join("home/.codex")).expect("create CODEX_HOME");
    std::fs::create_dir_all(dir.join("work")).expect("create work dir");
    dir
}

/// Poll `file` until it contains `needle` followed by a port number.
async fn wait_for_port(file: &Path, needle: &str) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(30);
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
            "{} never reported its port ({needle})",
            file.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Spawn `llm-api-proxy <args>` with stdout and stderr in `log`.
fn spawn_proxy_process(args: &[String], log: &Path) -> tokio::process::Child {
    spawn_proxy_process_with_env(args, &[], log)
}

/// [`spawn_proxy_process`] with `env` set on the process.
fn spawn_proxy_process_with_env(
    args: &[String],
    env: &[(&str, &std::ffi::OsStr)],
    log: &Path,
) -> tokio::process::Child {
    let out = std::fs::File::create(log).expect("create process log");
    let err = out.try_clone().expect("clone process log");
    Command::new(proxy_bin())
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn llm-api-proxy")
}

/// Count the `/responses` requests the scenario mock answered (one
/// `"type": "response"` entry per answered request in its request log).
fn count_upstream_requests(request_log: &Path) -> usize {
    std::fs::read_to_string(request_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| {
            entry["type"] == "response"
                && entry["path"].as_str().is_some_and(|path| path.ends_with("/responses"))
        })
        .count()
}

/// What [`collect_absorbed`] read: the absorbed-overload notifications and
/// the held-overload-sequence notices.
type Collected =
    std::sync::Arc<std::sync::Mutex<(Vec<RateLimitAbsorbedData>, Vec<OverloadHoldData>)>>;

/// Read absorbed-overload notifications and held-overload-sequence notices
/// from a proxy notification socket (length-prefixed SSZ
/// `ExpectedEventRequest`s) until it closes or the returned handle is
/// aborted.
fn collect_absorbed(
    mut stream: tokio::net::UnixStream,
) -> (tokio::task::JoinHandle<()>, Collected) {
    let absorbed: Collected = Default::default();
    let sink = absorbed.clone();
    let handle = tokio::spawn(async move {
        loop {
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).await.is_err() {
                return;
            }
            let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
            if stream.read_exact(&mut frame).await.is_err() {
                return;
            }
            match ExpectedEventRequest::from_ssz_bytes(&frame) {
                Ok(ExpectedEventRequest::RateLimitAbsorbed(data)) => {
                    sink.lock().expect("absorbed lock").0.push(data);
                }
                Ok(ExpectedEventRequest::OverloadHold(data)) => {
                    sink.lock().expect("absorbed lock").1.push(data);
                }
                _ => {}
            }
        }
    });
    (handle, absorbed)
}

async fn connect_socket(path: &Path) -> tokio::net::UnixStream {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(stream) = tokio::net::UnixStream::connect(path).await {
            return stream;
        }
        assert!(
            Instant::now() < deadline,
            "notification socket {} never opened",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The Codex `exec` arguments shared by every path: one non-interactive turn,
/// JSON events on stdout.
fn codex_exec_args(provider_config: &[String]) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    args.extend(provider_config.iter().cloned());
    args.extend(
        [
            "--skip-git-repo-check",
            "--json",
            "-c",
            "model=gpt-5.1-codex",
            "say pong",
        ]
        .map(str::to_string),
    );
    args
}

/// Codex provider settings a test changes from Codex's defaults. Agent
/// Harbor sets none of them in production, so every run that measures a
/// default leaves them all unset.
#[derive(Debug, Clone, Copy, Default)]
struct CodexKnobs {
    /// `supports_websockets = true`: the provider speaks the Responses API
    /// over a WebSocket (falling back to HTTP), like the built-in `openai`
    /// provider, whose settings Codex refuses to override.
    websockets: bool,
    /// `stream_idle_timeout_ms`.
    stream_idle_timeout_ms: Option<u64>,
    /// `websocket_connect_timeout_ms`.
    websocket_connect_timeout_ms: Option<u64>,
}

/// A custom Codex provider (`model_providers.ah`) at `base_url`, with
/// `knobs` set on it (see <https://developers.openai.com/codex/config-reference/#model-providers>).
fn provider_config(base_url: &str, knobs: &CodexKnobs) -> Vec<String> {
    let mut fields = format!(
        "name = \"ah\", base_url = \"{base_url}\", env_key = \"OPENAI_API_KEY\", \
         wire_api = \"responses\""
    );
    if knobs.websockets {
        fields.push_str(", supports_websockets = true");
    }
    if let Some(ms) = knobs.stream_idle_timeout_ms {
        fields.push_str(&format!(", stream_idle_timeout_ms = {ms}"));
    }
    if let Some(ms) = knobs.websocket_connect_timeout_ms {
        fields.push_str(&format!(", websocket_connect_timeout_ms = {ms}"));
    }
    vec![
        "-c".to_string(),
        format!("model_providers.ah={{ {fields} }}"),
        "-c".to_string(),
        "model_provider=\"ah\"".to_string(),
    ]
}

/// Environment variables a host shell may carry that would steer Codex or
/// its HTTP stack away from the path under test.
const SCRUBBED_ENV: &[&str] = &[
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "CODEX_API_BASE",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "CODEX_HOME",
    "AH_NOTIFICATION_SOCKET",
];

fn codex_env(command: &mut Command, dir: &Path) {
    for name in SCRUBBED_ENV {
        command.env_remove(name);
    }
    command
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("CODEX_HOME", dir.join("home/.codex"))
        .env("OPENAI_API_KEY", SESSION_KEY)
        .env("CODEX_API_KEY", SESSION_KEY)
        .current_dir(dir.join("work"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
}

fn parse_events(text: &str) -> Vec<Value> {
    text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
}

/// Run one Codex turn against `scenario` over `path`. `policy` is passed to
/// the proxy (`--overload-*` flags).
async fn run_codex(test: &str, path: Transport, scenario: &str, policy: &[&str]) -> Run {
    run_codex_with(test, path, scenario, policy, &CodexKnobs::default()).await
}

/// [`run_codex`] with Codex provider settings changed by `knobs`. On the
/// MITM WebSocket path, non-default knobs replace the built-in `openai`
/// provider (which cannot be configured) with a custom one at the same URL
/// that speaks the Responses WebSocket.
async fn run_codex_with(
    test: &str,
    path: Transport,
    scenario: &str,
    policy: &[&str],
    knobs: &CodexKnobs,
) -> Run {
    let codex = codex_bin().expect("codex binary (checked by the caller)");
    let dir = log_dir(test, path);
    let scenario_file = dir.join("scenario.yaml");
    std::fs::write(&scenario_file, scenario).expect("write scenario");
    let request_log = dir.join("upstream-requests.jsonl");

    let mock_log = dir.join("scenario-mock.log");
    let mut mock = spawn_proxy_process(
        &[
            "test-server".to_string(),
            "--port".to_string(),
            "0".to_string(),
            "--scenario-file".to_string(),
            scenario_file.display().to_string(),
            "--agent-type".to_string(),
            "codex".to_string(),
            "--request-log".to_string(),
            request_log.display().to_string(),
            "--log-body".to_string(),
            "--log-responses".to_string(),
            "--minimize-logs".to_string(),
        ],
        &mock_log,
    );
    let mock_port = wait_for_port(&mock_log, "listening on port").await;
    let mock_url = format!("http://127.0.0.1:{mock_port}");

    // The notification socket lives in a short directory: a Unix socket
    // path is limited to ~104 bytes.
    let socket_dir = tempfile::Builder::new().prefix("hd-").tempdir_in("/tmp").expect("socket dir");
    let socket = socket_dir.path().join("n.sock");
    let policy: Vec<String> = policy.iter().map(|arg| arg.to_string()).collect();

    let mut proxy = None;
    let mut collector = None;
    let events_text = match path {
        Transport::Direct | Transport::Rewriting => {
            let base_url = if path == Transport::Direct {
                format!("{mock_url}/v1")
            } else {
                let proxy_log = dir.join("proxy.log");
                let mut args = vec![
                    "proxy".to_string(),
                    "--port".to_string(),
                    "0".to_string(),
                    "--api-key".to_string(),
                    "placeholder".to_string(),
                    "--notification-socket".to_string(),
                    socket.display().to_string(),
                    "--log-level".to_string(),
                    "info".to_string(),
                    "--log-file".to_string(),
                    dir.join(PROXY_TRACE_LOG).display().to_string(),
                ];
                args.extend(policy.iter().cloned());
                // This test reads the overload notices (HD-AREQ6), so it
                // declares it does, as a recorder would.
                proxy = Some(spawn_proxy_process_with_env(
                    &args,
                    &[(OVERLOAD_HOLD_READERS_ENV, socket.as_os_str())],
                    &proxy_log,
                ));
                let proxy_port = wait_for_port(&proxy_log, "listening on port").await;
                // Route the Codex session to the scenario mock.
                let prepared = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .expect("http client")
                    .post(format!("http://127.0.0.1:{proxy_port}/prepare-session"))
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
                            "model": "gpt-5.1-codex",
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
                collector = Some(collect_absorbed(connect_socket(&socket).await));
                format!("http://127.0.0.1:{proxy_port}/v1")
            };
            let mut command = Command::new(&codex);
            command.args(codex_exec_args(&provider_config(&base_url, knobs)));
            codex_env(&mut command, &dir);
            let output = tokio::time::timeout(CODEX_RUN_TIMEOUT, command.output())
                .await
                .unwrap_or_else(|_| panic!("codex timed out; logs in {}", dir.display()))
                .expect("run codex");
            std::fs::write(dir.join("codex.stdout.jsonl"), &output.stdout).ok();
            std::fs::write(dir.join("codex.stderr.log"), &output.stderr).ok();
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        Transport::MitmHttp | Transport::MitmWebSocket => {
            let out_dir = dir.join("mitm");
            let route = |host: &str| format!("{host}={mock_url},backend={mock_url}");
            let mut command = Command::new(proxy_bin());
            command
                .arg("raw-tls-mitm-launch")
                // Codex reaches the interceptor through HTTPS_PROXY, so the
                // redirect origin is required by the flag but matches nothing
                // Codex connects to. The reason differs per platform; the
                // outcome does not. On Linux the Codex binary is statically
                // linked, so `Redirector::Native`'s LD_PRELOAD never takes and
                // there is no interposed `connect(2)` at all. On macOS the shim
                // does load, and every connect Codex makes runs through its
                // hook — measured on `m4` over both MITM paths (H5): 32 Codex
                // launches, 77 interposed connects, every one `no-match`
                // against this dummy origin and none redirected. Redirection
                // is HTTPS_PROXY's on both platforms. See
                // specs/Halt-Discovery.md § Provider overload absorption.
                .args(["--origin", "127.0.0.1:9"])
                .arg("--out-dir")
                .arg(&out_dir)
                .arg("--inject-codex-ca")
                .args(["--route", &route("api.openai.com")])
                .args(["--route", &route("chatgpt.com")])
                .arg("--notification-socket")
                .arg(&socket)
                // This test reads the overload notices (HD-AREQ6), so it
                // declares it does, as a recorder would.
                .env(OVERLOAD_HOLD_READERS_ENV, &socket)
                .args(["--log-level", "info", "--log-file"])
                .arg(dir.join(PROXY_TRACE_LOG))
                .args(&policy);
            for assignment in [
                "HTTPS_PROXY=http://{mitm_addr}",
                "HTTP_PROXY=http://{mitm_addr}",
                "ALL_PROXY=http://{mitm_addr}",
                "https_proxy=http://{mitm_addr}",
                "http_proxy=http://{mitm_addr}",
                "all_proxy=http://{mitm_addr}",
                "NO_PROXY=localhost,127.0.0.1,::1",
                "no_proxy=localhost,127.0.0.1,::1",
            ] {
                command.args(["--child-env-template", assignment]);
            }
            command.arg("--").arg(&codex);
            let configured = knobs.stream_idle_timeout_ms.is_some()
                || knobs.websocket_connect_timeout_ms.is_some();
            let provider = match path {
                Transport::MitmHttp => provider_config("https://api.openai.com/v1", knobs),
                // The built-in provider's settings cannot be changed: a
                // configured run uses a custom WebSocket provider instead.
                _ if configured => provider_config(
                    "https://api.openai.com/v1",
                    &CodexKnobs {
                        websockets: true,
                        ..*knobs
                    },
                ),
                _ => Vec::new(),
            };
            command.args(codex_exec_args(&provider));
            codex_env(&mut command, &dir);
            command.env("OPENAI_BASE_URL", "https://api.openai.com/v1");
            let launcher_log = std::fs::File::create(dir.join("mitm-launcher.log")).expect("log");
            command
                .stdout(launcher_log.try_clone().expect("clone log"))
                .stderr(launcher_log);
            let mut launcher = command.spawn().expect("spawn raw-tls-mitm-launch");
            // The launcher starts Codex once a recorder has subscribed.
            collector = Some(collect_absorbed(connect_socket(&socket).await));
            // The launcher exits with Codex's own status, which is non-zero
            // for a failed turn; the run's events are what the tests judge.
            let _status = tokio::time::timeout(CODEX_RUN_TIMEOUT, launcher.wait())
                .await
                .unwrap_or_else(|_| panic!("codex timed out; logs in {}", dir.display()))
                .expect("wait for the launcher");
            std::fs::read_to_string(out_dir.join("child.stdout.log")).unwrap_or_default()
        }
    };

    let (absorbed, holds) = match collector {
        Some((handle, absorbed)) => {
            // Notifications are published as each exchange finishes, before
            // the proxy exits; give the socket a moment to deliver them.
            tokio::time::sleep(Duration::from_millis(500)).await;
            handle.abort();
            let absorbed = absorbed.lock().expect("absorbed lock").clone();
            absorbed
        }
        None => Default::default(),
    };
    if let Some(mut proxy) = proxy {
        let _ = proxy.kill().await;
    }
    let _ = mock.kill().await;

    Run {
        path,
        events: parse_events(&events_text),
        upstream_requests: count_upstream_requests(&request_log),
        absorbed,
        holds,
        log_dir: dir,
    }
}

/// Remove a passing run's logs.
fn discard(run: &Run) {
    let _ = std::fs::remove_dir_all(&run.log_dir);
}

/// One scripted `503` overload, without `Retry-After`.
const OVERLOAD_503: &str = r#"
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          statusCode: 503
          message: "Selected model is at capacity. Please try a different model."
"#;

/// One scripted overload `response.failed` before any output.
const OVERLOAD_BEFORE_OUTPUT: &str = r#"
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          message: "Selected model is at capacity. Please try a different model."
          inStream: true
"#;

/// One scripted overload `response.failed` after output was streamed.
const OVERLOAD_AFTER_OUTPUT: &str = r#"
  - llmResponse:
      - assistant:
          - [0, "Working on the answer"]
      - error:
          errorType: server_error
          code: server_is_overloaded
          message: "Selected model is at capacity. Please try a different model."
          inStream: true
"#;

/// The turn's answer once the provider recovers.
const PONG: &str = r#"
  - llmResponse:
      - assistant:
          - [0, "pong"]
"#;

fn scenario(name: &str, steps: &[&str]) -> String {
    format!("name: \"{name}\"\ntimeline:{}", steps.concat())
}

/// Six `503` overloads, one more than Codex's own five attempts survive.
fn six_overloads_then_pong(name: &str) -> String {
    let mut steps = vec![OVERLOAD_503; 6];
    steps.push(PONG);
    scenario(name, &steps)
}

macro_rules! require_codex {
    () => {
        ci_skip_tracker::skip_if_binary_unavailable!(
            "codex",
            "the HD-AREQ1 overload tests drive the real Codex CLI"
        );
    };
}

/// The halts the proxy exists to prevent, measured on Codex with no proxy:
///
/// - six `503 server_is_overloaded` answers end the turn with "Selected model
///   is at capacity" after five requests (Codex's four quick retries, then no
///   turn-level retry without a server-supplied delay);
/// - an overload `response.failed` ends the turn after one request, whether
///   it arrives before or after output.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#provider-overload-absorption
#[tokio::test(flavor = "multi_thread")]
async fn codex_halts_on_each_overload_signal_without_the_proxy() -> anyhow::Result<()> {
    require_codex!();
    let test = "baseline";
    let run = run_codex(test, Transport::Direct, &six_overloads_then_pong(test), &[]).await;
    assert!(!run.turn_completed(), "{}", run.context());
    assert!(
        run.turn_failure().is_some_and(|message| message.contains(AT_CAPACITY)),
        "{}",
        run.context()
    );
    assert_eq!(
        run.upstream_requests,
        5,
        "Codex's own attempts; {}",
        run.context()
    );
    discard(&run);

    for (label, step) in [
        ("before", OVERLOAD_BEFORE_OUTPUT),
        ("after", OVERLOAD_AFTER_OUTPUT),
    ] {
        let run = run_codex(
            test,
            Transport::Direct,
            &scenario(label, &[step, PONG]),
            &[],
        )
        .await;
        assert!(!run.turn_completed(), "{label}: {}", run.context());
        assert!(
            run.turn_failure().is_some_and(|message| message.contains(AT_CAPACITY)),
            "{label}: {}",
            run.context()
        );
        assert_eq!(
            run.upstream_requests,
            1,
            "{label}: Codex never retried; {}",
            run.context()
        );
        discard(&run);
    }
    Ok(())
}

/// Six `503 server_is_overloaded` without `Retry-After`, then success: the
/// proxy retries them with backoff, the turn completes with no failure
/// reaching Codex, and one prevented halt (six absorbed overloads) is
/// published.
async fn assert_503_overloads_absorbed(path: Transport) {
    let test = "503";
    let run = run_codex(
        test,
        path,
        &six_overloads_then_pong(test),
        &["--overload-initial-backoff-ms", TEST_INITIAL_BACKOFF_MS],
    )
    .await;
    assert!(run.turn_completed(), "{}", run.context());
    assert_eq!(
        run.agent_messages(),
        vec!["pong".to_string()],
        "{}",
        run.context()
    );
    assert!(
        run.error_events().is_empty(),
        "Codex saw a failure; {}",
        run.context()
    );
    assert_eq!(
        run.upstream_requests,
        7,
        "six overloads and the success; {}",
        run.context()
    );
    assert_eq!(
        run.absorbed.len(),
        1,
        "one prevented-halt episode; {}",
        run.context()
    );
    assert_eq!(run.absorbed_attempts(), 6, "{}", run.context());
    // HD-AREQ6: nothing was handed back, so no held sequence is published.
    assert!(
        run.holds.is_empty(),
        "no hand-off, no held sequence; {}",
        run.context()
    );
    discard(&run);
}

/// An overload `response.failed` before any output is retried transparently:
/// Codex sees one clean stream.
async fn assert_failure_before_output_retried_transparently(path: Transport) {
    let test = "before-output";
    let run = run_codex(
        test,
        path,
        &scenario(test, &[OVERLOAD_BEFORE_OUTPUT, PONG]),
        &["--overload-initial-backoff-ms", TEST_INITIAL_BACKOFF_MS],
    )
    .await;
    assert!(run.turn_completed(), "{}", run.context());
    assert_eq!(
        run.agent_messages(),
        vec!["pong".to_string()],
        "{}",
        run.context()
    );
    assert!(
        run.error_events().is_empty(),
        "Codex saw a failure; {}",
        run.context()
    );
    assert_eq!(run.upstream_requests, 2, "{}", run.context());
    assert_eq!(run.absorbed_attempts(), 1, "{}", run.context());
    discard(&run);
}

/// An overload `response.failed` after output cannot be retried
/// transparently: the proxy gives it a retry delay, Codex re-sends the
/// request itself, and the turn completes.
async fn assert_failure_after_output_resent_by_codex(path: Transport) {
    let test = "after-output";
    let run = run_codex(
        test,
        path,
        &scenario(test, &[OVERLOAD_AFTER_OUTPUT, PONG]),
        &["--overload-initial-backoff-ms", TEST_INITIAL_BACKOFF_MS],
    )
    .await;
    assert!(run.turn_completed(), "{}", run.context());
    assert_eq!(run.turn_failure(), None, "{}", run.context());
    assert!(
        run.agent_messages().last().is_some_and(|message| message == "pong"),
        "{}",
        run.context()
    );
    // Codex sent the request twice: the second request is its own re-send,
    // which it makes only for a failure that carries a retry delay.
    assert_eq!(run.upstream_requests, 2, "{}", run.context());
    assert_eq!(run.absorbed_attempts(), 1, "{}", run.context());
    discard(&run);
}

/// With no retry budget left, the overload goes to Codex with a
/// `Retry-After`: Codex's own bounded retries then apply (they wait out the
/// delay, and a turn-level retry follows its HTTP retries), so the six
/// overloads that halt Codex without the proxy no longer end the turn. The
/// budget admits one retry (a 50 ms backoff; the next, 100 ms, would pass the
/// 120 ms budget), so every hand-off follows a retry the proxy already made:
/// a hand-off is not an absorbed overload, and no prevented halt is published
/// for its request even so.
///
/// HD-AREQ6 (`specs/Halt-Discovery.md` § "Resuming after an overload the
/// proxy could not absorb"): each of the three requests Codex sent before the
/// answer was handed back, and the proxy publishes each delivered hand-off as
/// one notice of a single held sequence (its retry, its wait, the delay it
/// handed over), then one notice that the answer ended the sequence, naming
/// how long it held the turn.
async fn assert_budget_exhaustion_hands_off_retry_after(path: Transport) {
    let test = "handoff";
    let run = run_codex(
        test,
        path,
        &six_overloads_then_pong(test),
        &[
            "--overload-retry-budget-ms",
            "120",
            "--overload-initial-backoff-ms",
            TEST_INITIAL_BACKOFF_MS,
        ],
    )
    .await;
    assert!(run.turn_completed(), "{}", run.context());
    assert_eq!(
        run.agent_messages(),
        vec!["pong".to_string()],
        "{}",
        run.context()
    );
    assert_eq!(run.upstream_requests, 7, "{}", run.context());
    assert!(run.absorbed.is_empty(), "{}", run.context());

    let transport = match path {
        Transport::Rewriting => overload_hold_transports::REWRITING_HTTP,
        Transport::MitmHttp => overload_hold_transports::MITM_HTTP,
        Transport::MitmWebSocket => overload_hold_transports::MITM_WEBSOCKET,
        Transport::Direct => unreachable!("the direct path has no proxy"),
    };
    let handed = run.holds_in(overload_hold_phases::HANDED_OFF);
    assert_eq!(
        handed.iter().map(|hold| hold.handoffs).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "one notice per delivered hand-off, counted in the sequence; {}",
        run.context()
    );
    let sequence = &handed[0].sequence_id;
    for hold in &handed {
        assert_eq!(
            &hold.sequence_id,
            sequence,
            "one sequence; {}",
            run.context()
        );
        assert_eq!(hold.transport, transport, "{}", run.context());
        assert_eq!(
            (hold.attempts, hold.waited_ms, hold.retry_after_secs),
            (1, 50, 1),
            "one 50 ms retry, then the hand-off with the next backoff (100 ms) \
             rounded up to a second; {}",
            run.context()
        );
        assert!(
            hold.held_ms() >= 50 * u64::from(hold.handoffs),
            "held at least every retry so far; {}",
            run.context()
        );
    }
    let ended = run.holds_in(overload_hold_phases::ENDED);
    assert_eq!(
        ended.len(),
        1,
        "the answer ends the sequence once; {}",
        run.context()
    );
    assert_eq!(&ended[0].sequence_id, sequence, "{}", run.context());
    assert_eq!(
        (ended[0].outcome, ended[0].handoffs, ended[0].transport),
        (overload_hold_outcomes::ANSWERED, 3, transport),
        "{}",
        run.context()
    );
    assert!(
        ended[0].held_ms() >= handed[2].held_ms(),
        "the end names the whole held time; {}",
        run.context()
    );
    discard(&run);
}

macro_rules! per_path {
    ($check:ident: $($name:ident => $path:expr),+ $(,)?) => {
        $(
            /// See the assertion helper this cell runs on its proxy path.
            ///
            /// @tag halt-discovery
            /// @spec specs/Halt-Discovery.md#provider-overload-absorption
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() -> anyhow::Result<()> {
                require_codex!();
                $check($path).await;
                Ok(())
            }
        )+
    };
}

per_path!(assert_503_overloads_absorbed:
    overload_503_absorbed_rewriting => Transport::Rewriting,
    overload_503_absorbed_mitm_http => Transport::MitmHttp,
    overload_503_absorbed_mitm_websocket => Transport::MitmWebSocket,
);
per_path!(assert_failure_before_output_retried_transparently:
    overload_before_output_retried_rewriting => Transport::Rewriting,
    overload_before_output_retried_mitm_http => Transport::MitmHttp,
    overload_before_output_retried_mitm_websocket => Transport::MitmWebSocket,
);
per_path!(assert_failure_after_output_resent_by_codex:
    overload_after_output_resent_rewriting => Transport::Rewriting,
    overload_after_output_resent_mitm_http => Transport::MitmHttp,
    overload_after_output_resent_mitm_websocket => Transport::MitmWebSocket,
);
per_path!(assert_budget_exhaustion_hands_off_retry_after:
    overload_handoff_retry_after_rewriting => Transport::Rewriting,
    overload_handoff_retry_after_mitm_http => Transport::MitmHttp,
    overload_handoff_retry_after_mitm_websocket => Transport::MitmWebSocket,
);

/// One non-transient failure class, scripted the way the provider sends it.
struct NonTransient {
    /// HTTP status, or `None` for a `response.failed` inside a `200` stream.
    status: Option<u16>,
    error_type: &'static str,
    code: &'static str,
}

impl NonTransient {
    /// The failure, then the answer a retry would get: if anything retried
    /// the failure, the turn would complete.
    fn scenario(&self) -> String {
        let delivery = match self.status {
            Some(status) => format!("statusCode: {status}"),
            None => "inStream: true".to_string(),
        };
        format!(
            "name: non-transient-{code}\ntimeline:\n  - llmResponse:\n      - error:\n          \
             errorType: {error_type}\n          code: {code}\n          {delivery}\n          \
             message: \"scripted {code}\"\n{PONG}",
            code = self.code,
            error_type = self.error_type,
        )
    }
}

/// What a Codex failure message says about the provider's error. Codex
/// reports an unclassified HTTP error by quoting the response body; over the
/// Responses WebSocket that body is the wrapped `{"type": "error", "status":
/// …, "error": {…}}` frame. Both carry the provider's `error` object, which is
/// what must arrive unchanged; any other message is compared whole.
fn provider_error_of(message: &str) -> Value {
    match serde_json::from_str::<Value>(message) {
        Ok(body) if body.get("error").is_some() => body["error"].clone(),
        _ => Value::String(message.to_string()),
    }
}

/// The class reaches Codex unchanged and is never retried: through every
/// proxy path Codex ends the turn exactly as it does with no proxy (same
/// failure, same number of provider requests), and the proxy absorbs
/// nothing.
async fn assert_reaches_codex_unchanged(class: NonTransient) {
    let test = class.code;
    let scenario = class.scenario();
    let baseline = run_codex(test, Transport::Direct, &scenario, &[]).await;
    assert!(
        !baseline.turn_completed(),
        "baseline: {}",
        baseline.context()
    );
    let failure = baseline.turn_failure();
    assert!(failure.is_some(), "baseline: {}", baseline.context());
    for path in PROXY_PATHS {
        let run = run_codex(
            test,
            path,
            &scenario,
            &["--overload-initial-backoff-ms", TEST_INITIAL_BACKOFF_MS],
        )
        .await;
        assert!(
            !run.turn_completed(),
            "a retry got past {test}: {}",
            run.context()
        );
        assert_eq!(
            run.turn_failure().map(|message| provider_error_of(&message)),
            failure.as_deref().map(provider_error_of),
            "Codex must see the provider's failure unchanged; baseline {}; {}",
            baseline.context(),
            run.context()
        );
        assert_eq!(
            run.upstream_requests,
            baseline.upstream_requests,
            "the proxy must never retry {test}; baseline {}; {}",
            baseline.context(),
            run.context()
        );
        assert!(run.absorbed.is_empty(), "{}", run.context());
        discard(&run);
    }
    discard(&baseline);
}

macro_rules! non_transient {
    ($($name:ident => $status:expr, $error_type:expr, $code:expr;)+) => {
        $(
            /// A non-transient failure class of `specs/Halt-Discovery.md` §
            /// "Provider overload absorption" reaches Codex unchanged, on
            /// every proxy path, and is never retried.
            ///
            /// @tag halt-discovery
            /// @spec specs/Halt-Discovery.md#provider-overload-absorption
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() -> anyhow::Result<()> {
                require_codex!();
                assert_reaches_codex_unchanged(NonTransient {
                    status: $status,
                    error_type: $error_type,
                    code: $code,
                })
                .await;
                Ok(())
            }
        )+
    };
}

non_transient! {
    non_transient_context_length_exceeded_unchanged =>
        None, "invalid_request_error", "context_length_exceeded";
    non_transient_insufficient_quota_unchanged =>
        Some(429), "insufficient_quota", "insufficient_quota";
    non_transient_credit_balance_exhausted_unchanged =>
        Some(429), "billing_error", "credit_balance_exhausted";
    non_transient_organization_spend_limit_exceeded_unchanged =>
        Some(429), "billing_error", "organization_spend_limit_exceeded";
    non_transient_project_spend_limit_exceeded_unchanged =>
        Some(429), "billing_error", "project_spend_limit_exceeded";
    non_transient_usage_not_included_unchanged =>
        Some(429), "usage_not_included", "usage_not_included";
    non_transient_usage_limit_reached_unchanged =>
        Some(429), "usage_limit_reached", "usage_limit_reached";
    non_transient_cyber_policy_unchanged =>
        Some(400), "invalid_request_error", "cyber_policy";
    non_transient_bio_policy_unchanged =>
        Some(400), "invalid_request_error", "bio_policy";
    non_transient_misalignment_policy_violation_unchanged =>
        Some(400), "invalid_request_error", "misalignment_policy_violation";
    non_transient_invalid_prompt_unchanged =>
        Some(400), "invalid_request_error", "invalid_prompt";
    non_transient_invalid_request_unchanged =>
        Some(400), "invalid_request_error", "invalid_request";
}

// ---------------------------------------------------------------------------
// Codex's own timeouts and retry counts (HD-AREQ6; `specs/Halt-Discovery.md`
// § "The proxy gives up before the agent does").
//
// These tests measure the Codex binary under test against a server that
// stalls in each of the ways a proxy hold or a hung provider can look to
// Codex, and pin what Codex does: how long it waits, how often it re-sends,
// and what ends the turn. By default they scale the timeouts through Codex's
// own provider settings (proving each setting is the one that governs the
// wait) and keep the retry counts at their defaults. With
// `AH_CODEX_TIMEOUTS_AT_DEFAULTS=1` the same tests set nothing and measure
// Codex's defaults, which the spec's table records; that takes up to an hour
// per test, so it is a one-off measurement, not part of the regular suite.
// ---------------------------------------------------------------------------

/// The stream-idle timeout the scaled runs configure.
const SCALED_IDLE_MS: u64 = 1_500;
/// Codex's default `stream_idle_timeout_ms`, as measured (the spec's table).
const DEFAULT_STREAM_IDLE: Duration = Duration::from_secs(300);
/// Codex's default `websocket_connect_timeout_ms`, as measured.
const DEFAULT_WEBSOCKET_CONNECT: Duration = Duration::from_secs(15);
/// Set to `1` to measure Codex's default timeouts instead of scaled ones.
const AT_DEFAULTS_ENV: &str = "AH_CODEX_TIMEOUTS_AT_DEFAULTS";

/// The timeouts a measurement expects of Codex, and the provider settings
/// that give them: scaled ones, or Codex's defaults (see [`AT_DEFAULTS_ENV`]).
#[derive(Debug, Clone, Copy)]
struct CodexTimeouts {
    knobs: CodexKnobs,
    idle: Duration,
    connect: Duration,
}

impl CodexTimeouts {
    fn for_run(websockets: bool) -> Self {
        if std::env::var(AT_DEFAULTS_ENV).is_ok_and(|value| value == "1") {
            return Self {
                knobs: CodexKnobs {
                    websockets,
                    ..CodexKnobs::default()
                },
                idle: DEFAULT_STREAM_IDLE,
                connect: DEFAULT_WEBSOCKET_CONNECT,
            };
        }
        Self {
            knobs: CodexKnobs {
                websockets,
                stream_idle_timeout_ms: Some(SCALED_IDLE_MS),
                websocket_connect_timeout_ms: Some(SCALED_IDLE_MS),
            },
            idle: Duration::from_millis(SCALED_IDLE_MS),
            connect: Duration::from_millis(SCALED_IDLE_MS),
        }
    }

    /// How long `waits` consecutive timeouts of `timeout`, with Codex's
    /// backoff between them (under 7 s in all), may take.
    fn allow(waits: u32, timeout: Duration) -> Duration {
        timeout * waits * 2 + Duration::from_secs(60)
    }
}
/// Codex's default `stream_max_retries`: a stalled stream is sent once and
/// re-sent this many times.
const DEFAULT_STREAM_MAX_RETRIES: usize = 5;
/// Codex's default `request_max_retries`: a retryable HTTP error is re-sent
/// this many times within one stream attempt.
const DEFAULT_REQUEST_MAX_RETRIES: usize = 4;

/// How the stalling server answers a Responses request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stall {
    /// Never answer: no response headers on HTTP, no `101` to a WebSocket
    /// upgrade. What a request held by the proxy before it answers looks like.
    NoHeaders,
    /// `200 text/event-stream` (or an accepted WebSocket upgrade), then
    /// nothing: a stream whose first event never comes.
    HeadersOnly,
    /// As [`Stall::HeadersOnly`], then the start of an answer with output
    /// (`response.created`, a message item, one text delta) and nothing after.
    AfterOutput,
    /// The proxy's hand-off at the end of its budget: `503` with a retryable
    /// `server_error` and `Retry-After: 1` (HTTP only).
    RetryableHandoff,
}

/// One Responses request the stalling server received.
#[derive(Debug, Clone)]
struct Attempt {
    /// Over the Responses WebSocket (a `response.create`, or an upgrade that
    /// was never answered), not an HTTP `POST`.
    websocket: bool,
    /// A `response.create` with `generate: false`: Codex's start-up prewarm,
    /// not an attempt of the turn.
    prewarm: bool,
    /// When the request arrived (its body, its `response.create` frame, or
    /// the upgrade request that was never answered).
    at: Instant,
    /// How long after `at` Codex closed the connection, while it is open
    /// `None`.
    closed_after: Option<Duration>,
}

/// A loopback server that answers every Responses request with one [`Stall`]
/// and records each request ([`Attempt`]).
struct StallServer {
    base_url: String,
    attempts: Arc<Mutex<Vec<Attempt>>>,
    task: tokio::task::JoinHandle<()>,
}

impl StallServer {
    async fn start(stall: Stall) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base_url = format!("http://{}/v1", listener.local_addr().expect("addr"));
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let log = attempts.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve_stalled(stream, stall, log.clone()));
            }
        });
        Self {
            base_url,
            attempts,
            task,
        }
    }

    fn attempts(&self) -> Vec<Attempt> {
        self.attempts.lock().expect("attempts lock").clone()
    }

    /// The attempts of the turn on one transport (prewarms excluded).
    fn turn_attempts(&self, websocket: bool) -> Vec<Attempt> {
        self.attempts()
            .into_iter()
            .filter(|attempt| attempt.websocket == websocket && !attempt.prewarm)
            .collect()
    }
}

impl Drop for StallServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Record a new attempt; returns its index.
fn record_attempt(log: &Mutex<Vec<Attempt>>, websocket: bool, prewarm: bool) -> usize {
    let mut attempts = log.lock().expect("attempts lock");
    attempts.push(Attempt {
        websocket,
        prewarm,
        at: Instant::now(),
        closed_after: None,
    });
    attempts.len() - 1
}

/// Mark the attempts `indices` closed now.
fn close_attempts(log: &Mutex<Vec<Attempt>>, indices: &[usize]) {
    let mut attempts = log.lock().expect("attempts lock");
    for &index in indices {
        let attempt = &mut attempts[index];
        attempt.closed_after.get_or_insert_with(|| attempt.at.elapsed());
    }
}

/// The events [`Stall::AfterOutput`] sends before it stalls: output has
/// started, so a client cannot treat a retry as transparent.
fn partial_answer_events() -> Vec<Value> {
    vec![
        json!({"type": "response.created", "response": {"id": "resp_stall", "status": "in_progress"}}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": {
            "type": "message", "id": "msg_stall", "role": "assistant",
            "status": "in_progress", "content": []}}),
        json!({"type": "response.output_text.delta", "item_id": "msg_stall",
            "output_index": 0, "content_index": 0, "delta": "Working"}),
    ]
}

/// Wait until the peer closes `stream` (or it fails), discarding input.
async fn wait_for_close(stream: &mut tokio::net::TcpStream) {
    let mut sink = [0u8; 4096];
    while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
}

/// Serve one connection of the stalling server.
async fn serve_stalled(
    mut stream: tokio::net::TcpStream,
    stall: Stall,
    log: Arc<Mutex<Vec<Attempt>>>,
) {
    // The request head, then as much of the body as `Content-Length` says.
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => buffer.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let header = |name: &str| {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_string())
        })
    };
    let target = head.split_whitespace().nth(1).unwrap_or_default().to_string();
    if !target.ends_with("/responses") {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await;
        return;
    }
    let websocket = header("upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket"));

    if websocket {
        if stall == Stall::NoHeaders {
            let index = record_attempt(&log, true, false);
            wait_for_close(&mut stream).await;
            close_attempts(&log, &[index]);
            return;
        }
        let key = header("sec-websocket-key").unwrap_or_default();
        let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
        let upgrade = format!(
            "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\n\
             sec-websocket-accept: {accept}\r\n\r\n"
        );
        if stream.write_all(upgrade.as_bytes()).await.is_err() {
            return;
        }
        let mut socket =
            tokio_tungstenite::WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
        let mut open = Vec::new();
        while let Some(Ok(message)) = socket.next().await {
            let tungstenite::Message::Text(text) = message else {
                if matches!(message, tungstenite::Message::Close(_)) {
                    break;
                }
                continue;
            };
            let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if frame["type"] != "response.create" {
                continue;
            }
            open.push(record_attempt(&log, true, frame["generate"] == false));
            if stall == Stall::AfterOutput {
                for event in partial_answer_events() {
                    if socket.send(tungstenite::Message::Text(event.to_string())).await.is_err() {
                        break;
                    }
                }
            }
        }
        close_attempts(&log, &open);
        return;
    }

    let length = header("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len() < head_end + length {
        let mut chunk = [0u8; 65536];
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => buffer.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    }
    let index = record_attempt(&log, false, false);
    let sse_head =
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n";
    match stall {
        Stall::NoHeaders => {}
        Stall::HeadersOnly => {
            let _ = stream.write_all(sse_head.as_bytes()).await;
        }
        Stall::AfterOutput => {
            let mut answer = sse_head.to_string();
            for event in partial_answer_events() {
                answer.push_str(&format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or_default()
                ));
            }
            let _ = stream.write_all(answer.as_bytes()).await;
        }
        Stall::RetryableHandoff => {
            let body = json!({"error": {"type": "server_error", "code": "server_error",
                "message": "Selected model is at capacity. Please try a different model."}})
            .to_string();
            let answer = format!(
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\n\
                 retry-after: 1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    }
    wait_for_close(&mut stream).await;
    close_attempts(&log, &[index]);
}

/// What one Codex run against a [`StallServer`] produced.
struct StalledRun {
    events: Vec<Value>,
    /// Codex was still running when the observation window ended (it was
    /// then stopped): it had not given up.
    still_waiting: bool,
    /// The server's attempts as they stood when the window ended, before
    /// Codex was stopped (stopping it closes whatever it still had open).
    attempts_at_end: Vec<Attempt>,
    log_dir: PathBuf,
}

impl StalledRun {
    fn messages(&self, kind: &str) -> Vec<String> {
        self.events
            .iter()
            .filter(|event| event["type"] == kind)
            .filter_map(|event| {
                event["message"].as_str().or_else(|| event["error"]["message"].as_str())
            })
            .map(str::to_string)
            .collect()
    }

    fn context(&self, server: &StallServer) -> String {
        format!(
            "attempts={:?} still_waiting={} events={} logs={}",
            server
                .attempts()
                .iter()
                .map(|attempt| (attempt.websocket, attempt.prewarm, attempt.closed_after))
                .collect::<Vec<_>>(),
            self.still_waiting,
            serde_json::to_string(&self.events).unwrap_or_default(),
            self.log_dir.display()
        )
    }
}

/// How long [`run_codex_stalled`] lets Codex run.
#[derive(Debug, Clone, Copy)]
enum Watch {
    /// Codex must end its turn within this long.
    UntilTurnEnds(Duration),
    /// Codex is observed for this long and stopped if it is still running.
    For(Duration),
}

/// Run one Codex turn against `server` with `knobs`, for as long as `watch`
/// says.
async fn run_codex_stalled(
    test: &str,
    server: &StallServer,
    knobs: &CodexKnobs,
    watch: Watch,
) -> StalledRun {
    let codex = codex_bin().expect("codex binary (checked by the caller)");
    let dir = log_dir(test, Transport::Direct);
    let stdout_path = dir.join("codex.stdout.jsonl");
    let mut command = Command::new(&codex);
    command.args(codex_exec_args(&provider_config(&server.base_url, knobs)));
    codex_env(&mut command, &dir);
    command
        .stdout(std::fs::File::create(&stdout_path).expect("codex stdout"))
        .stderr(std::fs::File::create(dir.join("codex.stderr.log")).expect("codex stderr"));
    let mut child = command.spawn().expect("spawn codex");
    let mut attempts_at_end = Vec::new();
    let still_waiting = match watch {
        Watch::For(window) => match tokio::time::timeout(window, child.wait()).await {
            Ok(_) => false,
            Err(_) => {
                attempts_at_end = server.attempts();
                let _ = child.kill().await;
                true
            }
        },
        Watch::UntilTurnEnds(limit) => {
            tokio::time::timeout(limit, child.wait())
                .await
                .unwrap_or_else(|_| panic!("codex did not end its turn; logs in {}", dir.display()))
                .expect("wait for codex");
            false
        }
    };
    StalledRun {
        events: parse_events(&std::fs::read_to_string(&stdout_path).unwrap_or_default()),
        still_waiting,
        attempts_at_end,
        log_dir: dir,
    }
}

/// How much earlier than its timeout Codex may be seen to abandon an
/// attempt.
#[derive(Debug, Clone, Copy)]
enum TimerStart {
    /// The timer starts after the server's last byte (a stream-idle wait):
    /// the attempt cannot end early, beyond clock granularity.
    AfterServerSent,
    /// The timer starts inside Codex before the server sees the request (a
    /// WebSocket connect covers the TCP connect and the request it writes):
    /// the server sees part of the wait, up to a quarter of it on a loaded
    /// host (1.29 s of 1.5 s measured).
    BeforeServerSaw,
}

/// Every attempt in `attempts` was abandoned by Codex after `expected`, the
/// timeout under test: not earlier than `start` allows (the setting governs
/// the wait) and not much later (scheduling slack only).
fn assert_abandoned_after(
    attempts: &[Attempt],
    expected: Duration,
    start: TimerStart,
    context: &str,
) {
    let earliest = match start {
        TimerStart::AfterServerSent => expected.saturating_sub(Duration::from_millis(50)),
        TimerStart::BeforeServerSaw => expected - expected / 4,
    };
    for attempt in attempts {
        let waited = attempt
            .closed_after
            .unwrap_or_else(|| panic!("Codex never abandoned an attempt; {context}"));
        assert!(
            waited >= earliest && waited <= expected * 2,
            "Codex abandoned an attempt after {waited:?}, configured {expected:?}; {context}"
        );
    }
}

/// A stream that stalls is abandoned after `stream_idle_timeout_ms` and
/// re-sent `stream_max_retries` (5) times, then the turn fails with Codex's
/// idle-timeout error — whether the stall comes before the first event or
/// after output.
async fn assert_http_stream_idle_timeout(stall: Stall) {
    let test = "idle-timeout-http";
    let server = StallServer::start(stall).await;
    let timeouts = CodexTimeouts::for_run(false);
    let limit = CodexTimeouts::allow(6, timeouts.idle);
    let run = run_codex_stalled(test, &server, &timeouts.knobs, Watch::UntilTurnEnds(limit)).await;
    let context = run.context(&server);
    let attempts = server.turn_attempts(false);
    assert_eq!(attempts.len(), 1 + DEFAULT_STREAM_MAX_RETRIES, "{context}");
    assert_abandoned_after(
        &attempts,
        timeouts.idle,
        TimerStart::AfterServerSent,
        &context,
    );
    assert!(
        run.messages("turn.failed")
            .iter()
            .any(|message| message.contains("idle timeout waiting for SSE")),
        "{context}"
    );
    let _ = std::fs::remove_dir_all(&run.log_dir);
}

/// See [`assert_http_stream_idle_timeout`]: no event after the headers.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#the-proxy-gives-up-before-the-agent-does
#[tokio::test(flavor = "multi_thread")]
async fn codex_stream_idle_timeout_http_before_first_event() -> anyhow::Result<()> {
    require_codex!();
    assert_http_stream_idle_timeout(Stall::HeadersOnly).await;
    Ok(())
}

/// See [`assert_http_stream_idle_timeout`]: the stream stalls after output.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#the-proxy-gives-up-before-the-agent-does
#[tokio::test(flavor = "multi_thread")]
async fn codex_stream_idle_timeout_http_after_output() -> anyhow::Result<()> {
    require_codex!();
    assert_http_stream_idle_timeout(Stall::AfterOutput).await;
    Ok(())
}

/// Over the Responses WebSocket the same timer governs the wait for the
/// next event: each `response.create` is abandoned after
/// `stream_idle_timeout_ms` and re-sent on a new socket five times; Codex
/// then falls back to HTTP for the rest of the turn, where the stream stalls
/// the same way and is sent six more times before the turn fails.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#the-proxy-gives-up-before-the-agent-does
#[tokio::test(flavor = "multi_thread")]
async fn codex_stream_idle_timeout_websocket_then_http_fallback() -> anyhow::Result<()> {
    require_codex!();
    let test = "idle-timeout-ws";
    let server = StallServer::start(Stall::HeadersOnly).await;
    let timeouts = CodexTimeouts::for_run(true);
    // The prewarm, six WebSocket attempts and six HTTP ones.
    let limit = CodexTimeouts::allow(13, timeouts.idle);
    let run = run_codex_stalled(test, &server, &timeouts.knobs, Watch::UntilTurnEnds(limit)).await;
    let context = run.context(&server);
    let idle = timeouts.idle;
    let websocket = server.turn_attempts(true);
    assert_eq!(websocket.len(), 1 + DEFAULT_STREAM_MAX_RETRIES, "{context}");
    assert_abandoned_after(&websocket, idle, TimerStart::AfterServerSent, &context);
    let http = server.turn_attempts(false);
    assert_eq!(http.len(), 1 + DEFAULT_STREAM_MAX_RETRIES, "{context}");
    assert_abandoned_after(&http, idle, TimerStart::AfterServerSent, &context);
    assert!(
        http.iter().all(|late| websocket.iter().all(|early| early.at < late.at)),
        "the HTTP attempts follow the WebSocket ones; {context}"
    );
    assert!(
        run.messages("error")
            .iter()
            .any(|message| message.contains("idle timeout waiting for websocket")),
        "{context}"
    );
    assert!(
        run.events.iter().any(|event| event["item"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("Falling back from WebSockets to HTTPS"))),
        "{context}"
    );
    assert!(!run.messages("turn.failed").is_empty(), "{context}");
    let _ = std::fs::remove_dir_all(&run.log_dir);
    Ok(())
}

/// Codex has no timeout on the wait for HTTP response headers: a request
/// whose headers never come is still waited on, unretried, after ten times
/// the stream-idle timeout (scaled to 1.5 s), or twice it at Codex's
/// defaults (10 minutes). The spec records a default-value run of over 16
/// minutes.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#the-proxy-gives-up-before-the-agent-does
#[tokio::test(flavor = "multi_thread")]
async fn codex_waits_for_http_response_headers_without_a_timeout() -> anyhow::Result<()> {
    require_codex!();
    let test = "no-headers-http";
    let server = StallServer::start(Stall::NoHeaders).await;
    let timeouts = CodexTimeouts::for_run(false);
    let window = (timeouts.idle * 10).min(DEFAULT_STREAM_IDLE * 2);
    let run = run_codex_stalled(test, &server, &timeouts.knobs, Watch::For(window)).await;
    let context = run.context(&server);
    assert!(run.still_waiting, "Codex gave up; {context}");
    let attempts = &run.attempts_at_end;
    assert_eq!(attempts.len(), 1, "{context}");
    assert!(attempts[0].closed_after.is_none(), "{context}");
    assert!(
        attempts[0].at.elapsed() >= window - Duration::from_secs(5),
        "the one request was sent at the start; {context}"
    );
    assert!(run.messages("error").is_empty(), "{context}");
    let _ = std::fs::remove_dir_all(&run.log_dir);
    Ok(())
}

/// A WebSocket upgrade that is never answered is abandoned after
/// `websocket_connect_timeout_ms` and retried like a stalled stream: seven
/// upgrades (Codex's start-up prewarm, then the turn's first attempt and its
/// five re-sends), then the HTTP fallback, which waits for its headers
/// without a timeout.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#the-proxy-gives-up-before-the-agent-does
#[tokio::test(flavor = "multi_thread")]
async fn codex_websocket_upgrade_timeout_then_http_fallback() -> anyhow::Result<()> {
    require_codex!();
    let test = "no-upgrade-ws";
    let server = StallServer::start(Stall::NoHeaders).await;
    let timeouts = CodexTimeouts::for_run(true);
    let connect = timeouts.connect;
    // Seven upgrades with Codex's backoff between them (about 20 s at 1.5 s
    // each, 2 minutes at the default 15 s); the fallback request is then
    // watched for the rest of the window.
    let window = connect * 7 + Duration::from_secs(30);
    let run = run_codex_stalled(test, &server, &timeouts.knobs, Watch::For(window)).await;
    let context = run.context(&server);
    let upgrades = server.turn_attempts(true);
    assert_eq!(upgrades.len(), 2 + DEFAULT_STREAM_MAX_RETRIES, "{context}");
    assert_abandoned_after(&upgrades, connect, TimerStart::BeforeServerSaw, &context);
    // The fallback request was still waited on when the window ended.
    assert!(run.still_waiting, "{context}");
    let http: Vec<&Attempt> =
        run.attempts_at_end.iter().filter(|attempt| !attempt.websocket).collect();
    assert_eq!(http.len(), 1, "{context}");
    assert!(http[0].closed_after.is_none(), "{context}");
    let _ = std::fs::remove_dir_all(&run.log_dir);
    Ok(())
}

/// The proxy's hand-off (a retryable `server_error` with `Retry-After`) is
/// re-sent by Codex 4 times at the HTTP level within each of its 6 stream
/// attempts: 30 requests before the turn fails.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#the-proxy-gives-up-before-the-agent-does
#[tokio::test(flavor = "multi_thread")]
async fn codex_resends_a_retryable_handoff_thirty_times() -> anyhow::Result<()> {
    require_codex!();
    let test = "handoff-retries";
    let server = StallServer::start(Stall::RetryableHandoff).await;
    let run = run_codex_stalled(
        test,
        &server,
        &CodexKnobs::default(),
        Watch::UntilTurnEnds(CODEX_RUN_TIMEOUT),
    )
    .await;
    let context = run.context(&server);
    assert_eq!(
        server.turn_attempts(false).len(),
        (1 + DEFAULT_REQUEST_MAX_RETRIES) * (1 + DEFAULT_STREAM_MAX_RETRIES),
        "{context}"
    );
    assert!(!run.messages("turn.failed").is_empty(), "{context}");
    let _ = std::fs::remove_dir_all(&run.log_dir);
    Ok(())
}

/// `n` scripted `503` overloads, then enough answers that a request the proxy
/// re-sends after Codex abandoned it (and whose answer goes nowhere) cannot
/// leave Codex without one.
fn overloads_then_pongs(name: &str, n: usize) -> String {
    let mut steps = vec![OVERLOAD_503; n];
    steps.extend([PONG; 3]);
    scenario(name, &steps)
}

/// `text` without its ANSI escape sequences (the proxy's log file is
/// coloured like its terminal output): each `ESC [ … <final byte>` is dropped.
fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Skip the `[` and parameters up to the final byte (`@`..=`~`).
            for c in chars.by_ref() {
                if c != '[' && ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

/// The overload retries the proxy logged that started a budget: its first
/// retry of a request (or of a WebSocket turn's `response.create`), logged
/// with `attempt=1`.
fn budgets_started(log: &str) -> usize {
    strip_ansi(log)
        .lines()
        .filter(|line| line.contains("Provider overloaded"))
        .filter(|line| line.split_whitespace().any(|field| field == "attempt=1"))
        .count()
}

/// What a proxy hold longer than Codex's stream-idle timeout looks like to
/// Codex, per proxy path. The proxy holds two overloads (3 s, then 6 s of
/// backoff; Codex's stream-idle timeout is 1.5 s):
///
/// - on HTTP (request rewriting, MITM over HTTP) the hold comes before any
///   response header, which Codex waits for without a timeout: Codex sends
///   one request, sees no failure, and the turn completes after the hold;
/// - on the Responses WebSocket the upgrade is already answered, so the hold
///   is a wait for the next event, which the stream-idle timeout governs:
///   Codex abandons the `response.create`, re-sends it on a new socket, and
///   every re-send starts a fresh proxy budget.
async fn assert_proxy_hold_against_codex_idle_timeout(path: Transport) {
    let test = "hold-vs-idle";
    let run = run_codex_with(
        test,
        path,
        &overloads_then_pongs(test, 2),
        &[
            "--overload-initial-backoff-ms",
            "3000",
            "--overload-retry-budget-ms",
            "60000",
        ],
        &CodexKnobs {
            stream_idle_timeout_ms: Some(SCALED_IDLE_MS),
            ..CodexKnobs::default()
        },
    )
    .await;
    let log = run.proxy_log();
    assert!(run.turn_completed(), "{}", run.context());
    if path == Transport::MitmWebSocket {
        assert!(
            run.error_events()
                .iter()
                .any(|message| message.contains("idle timeout waiting for websocket")),
            "Codex's own timer fires during the hold; {}",
            run.context()
        );
        assert!(
            budgets_started(&log) >= 2,
            "each re-sent response.create starts a fresh budget; {}",
            run.context()
        );
    } else {
        assert!(
            run.error_events().is_empty(),
            "the hold is invisible to Codex's timers; {}",
            run.context()
        );
        assert_eq!(
            run.upstream_requests,
            3,
            "one Codex request, held through two overloads; {}",
            run.context()
        );
        assert_eq!(budgets_started(&log), 1, "{}", run.context());
    }
    discard(&run);
}

per_path!(assert_proxy_hold_against_codex_idle_timeout:
    proxy_hold_against_codex_idle_timeout_rewriting => Transport::Rewriting,
    proxy_hold_against_codex_idle_timeout_mitm_http => Transport::MitmHttp,
    proxy_hold_against_codex_idle_timeout_mitm_websocket => Transport::MitmWebSocket,
);

/// The proxy's deadline (HD-AREQ6, § "The proxy gives up before the agent
/// does"): on the Responses WebSocket, where Codex's stream-idle timer runs
/// while the proxy holds a turn, the hold ends the deadline margin before
/// that timer, whatever the budget and attempt cap allow, and Codex receives
/// the retryable hand-off instead of timing out.
///
/// Scaled: Codex's stream-idle timeout is 1.5 s and the proxy is told so
/// (`--overload-agent-stream-idle-ms`), with a 0.5 s margin, so the hold must
/// end within 1 s of `response.create`. The policy alone would hold far
/// longer: backoff 0.4 s, 0.8 s, 1.6 s… within a 60 s budget, so without the
/// deadline Codex's timer fires during the third wait. With it, the proxy
/// retries once (0.4 s), refuses the 0.8 s wait that would cross the
/// deadline and hands the second overload back as a retryable
/// `server_error`; Codex re-sends, and the turn completes once the provider
/// recovers.
///
/// Eight overloads, so that Codex fails more than once either way: a release
/// Codex hides its first WebSocket retry (`report_error` in
/// `codex-rs/core/src/responses_retry.rs`) and reports the later ones as
/// `error` events. With the deadline, four hand-offs (two overloads each)
/// precede the answer; without it, Codex's timer fires on two sockets in a
/// row.
async fn assert_deadline_hands_off_before_codex_idle_timeout(path: Transport) {
    let test = "deadline";
    let run = run_codex_with(
        test,
        path,
        &overloads_then_pongs(test, 8),
        &[
            "--overload-initial-backoff-ms",
            "400",
            "--overload-retry-budget-ms",
            "60000",
            "--overload-agent-stream-idle-ms",
            &SCALED_IDLE_MS.to_string(),
            "--overload-agent-deadline-margin-ms",
            "500",
        ],
        &CodexKnobs {
            stream_idle_timeout_ms: Some(SCALED_IDLE_MS),
            ..CodexKnobs::default()
        },
    )
    .await;
    let log = strip_ansi(&run.proxy_log());
    assert!(
        !run.error_events().iter().any(|message| message.contains("idle timeout")),
        "the hold ends before Codex's stream-idle timer fires; {}",
        run.context()
    );
    // The retry decision refuses the wait that would cross the deadline (the
    // log line of that hand-off, not of the one that abandons a re-send in
    // flight).
    assert!(
        log.contains("Overload hold ended ("),
        "the proxy refuses a backoff crossing its deadline and hands the overload back; {}",
        run.context()
    );
    assert!(
        run.error_events().iter().any(|message| message.contains(AT_CAPACITY)),
        "Codex receives the hand-off (a retryable error keeping the provider's message) \
         and re-sends; {}",
        run.context()
    );
    assert!(
        budgets_started(&log) >= 1,
        "the proxy still retries within the deadline; {}",
        run.context()
    );
    assert!(run.turn_completed(), "{}", run.context());
    discard(&run);
}

per_path!(assert_deadline_hands_off_before_codex_idle_timeout:
    proxy_deadline_hands_off_before_codex_idle_timeout_mitm_websocket => Transport::MitmWebSocket,
);

/// `scenario` with every answer of its Codex session's role delayed by
/// `delay_ms` (the scenario mock's `responseDelayMs`): a provider that is
/// slow to answer, overloads included.
fn slow_provider(scenario: &str, delay_ms: u64) -> String {
    let (name, timeline) = scenario.split_once("\ntimeline:").expect("a scenario with a timeline");
    let timeline = timeline.replace("  - llmResponse:", "  - role: main_agent\n    llmResponse:");
    format!(
        "{name}\nserver:\n  roles:\n    main_agent:\n      matchApiKey: true\n      \
         responseDelayMs: {delay_ms}\ntimeline:{timeline}"
    )
}

/// The deadline also bounds a re-sent `response.create` the provider has not
/// answered yet (§ "The proxy gives up before the agent does", "Enforced at
/// each retry decision and on the request in flight"): a backoff that ends
/// within the deadline does not let a slow answer to the re-send carry the
/// hold past Codex's timer.
///
/// Scaled: Codex's stream-idle timeout and the proxy's
/// `agent_stream_idle_ms` are 4 s, the margin 1 s, so the hold must end 3 s
/// after `response.create`. The provider takes 2 s to answer anything. The
/// first overload arrives at 2 s; the 0.4 s backoff ends at 2.4 s, within the
/// deadline, so the proxy re-sends, and the re-send's answer would arrive at
/// 4.4 s, after Codex's timer fires at 4 s. With the deadline bounding the
/// request in flight the proxy hands the first overload back at 3 s instead,
/// as a retryable `server_error`, and Codex re-sends on a new socket.
///
/// Four overloads: each Codex attempt consumes two (its own and the
/// abandoned re-send's), so Codex fails twice, and a release Codex reports
/// only its second WebSocket failure as an `error` event (see
/// [`assert_deadline_hands_off_before_codex_idle_timeout`]). The third
/// attempt is answered.
async fn assert_deadline_bounds_the_resend_in_flight(path: Transport) {
    let test = "deadline-in-flight";
    const IDLE_MS: u64 = 4_000;
    let run = run_codex_with(
        test,
        path,
        &slow_provider(&overloads_then_pongs(test, 4), 2_000),
        &[
            "--overload-initial-backoff-ms",
            "400",
            "--overload-retry-budget-ms",
            "60000",
            "--overload-agent-stream-idle-ms",
            &IDLE_MS.to_string(),
            "--overload-agent-deadline-margin-ms",
            "1000",
        ],
        &CodexKnobs {
            stream_idle_timeout_ms: Some(IDLE_MS),
            ..CodexKnobs::default()
        },
    )
    .await;
    let log = strip_ansi(&run.proxy_log());
    assert!(
        !run.error_events().iter().any(|message| message.contains("idle timeout")),
        "the hold ends before Codex's stream-idle timer fires, the re-send's answer \
         notwithstanding; {}",
        run.context()
    );
    assert!(
        log.contains("deadline before the provider answered the re-sent response.create"),
        "the proxy hands the overload back while its re-send is in flight; {}",
        run.context()
    );
    assert!(
        run.error_events().iter().any(|message| message.contains(AT_CAPACITY)),
        "Codex receives the hand-off and re-sends; {}",
        run.context()
    );
    assert!(run.turn_completed(), "{}", run.context());
    discard(&run);
}

per_path!(assert_deadline_bounds_the_resend_in_flight:
    proxy_deadline_bounds_the_resend_in_flight_mitm_websocket => Transport::MitmWebSocket,
);

/// Every request Codex re-sends after a hand-off opens a fresh proxy budget:
/// with a budget that admits one retry, a provider that never recovers is
/// asked twice per Codex request, and Codex's 30 requests (see
/// [`codex_resends_a_retryable_handoff_thirty_times`]) reach it 60 times
/// before the turn fails.
async fn assert_handoff_resends_open_fresh_budgets(path: Transport) {
    let test = "fresh-budget";
    let run = run_codex(
        test,
        path,
        &scenario(test, &vec![OVERLOAD_503; 80]),
        &[
            "--overload-retry-budget-ms",
            "120",
            "--overload-initial-backoff-ms",
            TEST_INITIAL_BACKOFF_MS,
        ],
    )
    .await;
    assert!(!run.turn_completed(), "{}", run.context());
    let codex_requests = (1 + DEFAULT_REQUEST_MAX_RETRIES) * (1 + DEFAULT_STREAM_MAX_RETRIES);
    assert_eq!(
        budgets_started(&run.proxy_log()),
        codex_requests,
        "{}",
        run.context()
    );
    assert_eq!(
        run.upstream_requests,
        2 * codex_requests,
        "{}",
        run.context()
    );
    discard(&run);
}

per_path!(assert_handoff_resends_open_fresh_budgets:
    handoff_resends_open_fresh_budgets_rewriting => Transport::Rewriting,
    handoff_resends_open_fresh_budgets_mitm_http => Transport::MitmHttp,
);
