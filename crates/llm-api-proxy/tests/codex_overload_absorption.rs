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
//! ## Mocks, justified
//!
//! The LLM is the scenario mock: provider overloads cannot be produced on
//! demand from a live provider, and the mock scripts exactly the shapes the
//! spec names (a `503` body, a `response.failed` before or after output).
//! Everything else — Codex, both proxy paths, the TLS interception — is the
//! production code.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use llm_api_proxy::notification_socket::{ExpectedEventRequest, RateLimitAbsorbedData};
use serde_json::{Value, json};
use ssz::Decode;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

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

    fn absorbed_attempts(&self) -> u32 {
        self.absorbed.iter().map(|event| event.attempts).sum()
    }

    fn context(&self) -> String {
        format!(
            "path={} upstream_requests={} absorbed={:?} events={} logs={}",
            self.path.label(),
            self.upstream_requests,
            self.absorbed
                .iter()
                .map(|event| (event.attempts, event.cumulative_wait_ms))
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
    let out = std::fs::File::create(log).expect("create process log");
    let err = out.try_clone().expect("clone process log");
    Command::new(proxy_bin())
        .args(args)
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

/// Read absorbed-overload notifications from a proxy notification socket
/// (length-prefixed SSZ `ExpectedEventRequest`s) until it closes or the
/// returned handle is aborted.
fn collect_absorbed(
    mut stream: tokio::net::UnixStream,
) -> (
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::Mutex<Vec<RateLimitAbsorbedData>>>,
) {
    let absorbed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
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
            if let Ok(ExpectedEventRequest::RateLimitAbsorbed(data)) =
                ExpectedEventRequest::from_ssz_bytes(&frame)
            {
                sink.lock().expect("absorbed lock").push(data);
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

/// A Codex provider at `base_url` that speaks the Responses API over HTTP.
fn http_provider_config(base_url: &str) -> Vec<String> {
    vec![
        "-c".to_string(),
        format!(
            "model_providers.ah={{ name = \"ah\", base_url = \"{base_url}\", \
             env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}"
        ),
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
                ];
                args.extend(policy.iter().cloned());
                proxy = Some(spawn_proxy_process(&args, &proxy_log));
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
            command.args(codex_exec_args(&http_provider_config(&base_url)));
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
            let provider = if path == Transport::MitmHttp {
                http_provider_config("https://api.openai.com/v1")
            } else {
                Vec::new()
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

    let absorbed = match collector {
        Some((handle, absorbed)) => {
            // Notifications are published as each exchange finishes, before
            // the proxy exits; give the socket a moment to deliver them.
            tokio::time::sleep(Duration::from_millis(500)).await;
            handle.abort();
            let absorbed = absorbed.lock().expect("absorbed lock").clone();
            absorbed
        }
        None => Vec::new(),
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
