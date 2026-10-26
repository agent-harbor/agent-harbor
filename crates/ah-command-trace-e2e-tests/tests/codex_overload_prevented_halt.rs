// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An absorbed Codex provider overload is counted as a prevented halt, end to
//! end: the real Codex CLI, recorded by `ah agent record`, runs through each
//! proxy path against the scenario LLM mock, the mock answers six
//! `503 server_is_overloaded` before the answer, and the session's AHR file
//! must then hold exactly one `ProxyRateLimitAbsorbed` event, which the
//! prevented-halts metric counts once.
//!
//! This is the "Count it" requirement of `specs/Halt-Discovery.md` §
//! "Provider overload absorption" (HD-AREQ1) and the "Rate-limit absorbed"
//! row of `specs/Prevented-Halts-Metric.md`, proven through every layer:
//! proxy → notification socket → recorder → AHR file → metric. The proxy-side
//! behaviour itself (retries, hold-back, rewrite, hand-off, non-transient
//! classes) is covered by `crates/llm-api-proxy/tests/codex_overload_absorption.rs`.
//!
//! ## Mocks, justified
//!
//! The LLM is the scenario mock (`llm-api-proxy test-server`): a provider
//! overload cannot be produced on demand from a live provider. Codex, both
//! proxy paths, the recorder and the metric are the production code.

#![cfg(unix)]

#[path = "support/capture_ahr.rs"]
mod capture_ahr;
use capture_ahr::*;

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use ah_analytics::{
    AnalyticsStore, Metric, MetricProcessor, PreventedHaltsDerivation, Scope, SessionContext,
    prevented_halts::kind,
};
use ah_rest_api_contract::types::SessionEvent;
use tokio::process::Command;

/// Upper bound on one recorded Codex run.
const RECORD_TIMEOUT: Duration = Duration::from_secs(120);
/// The key Codex sends; the request-rewriting proxy routes it to the mock.
const SESSION_KEY: &str = "test-key-main_agent";
/// Overloads the mock answers before the turn's answer: one more than Codex
/// survives on its own (`codex_overload_absorption.rs` measures that).
const OVERLOADS: usize = 6;

/// The proxy path Codex's traffic takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyPath {
    /// `llm-api-proxy proxy` (request rewriting).
    Rewriting,
    /// TLS MITM, Codex on an HTTP-only Responses provider.
    MitmHttp,
    /// TLS MITM, Codex's built-in provider over the Responses WebSocket.
    MitmWebSocket,
}

impl ProxyPath {
    fn label(self) -> &'static str {
        match self {
            ProxyPath::Rewriting => "rewriting",
            ProxyPath::MitmHttp => "mitm-http",
            ProxyPath::MitmWebSocket => "mitm-ws",
        }
    }
}

fn codex_bin() -> Option<PathBuf> {
    std::env::var_os("AH_CODEX_BINARY")
        .map(PathBuf::from)
        .or_else(|| which::which("codex").ok())
}

fn overload_scenario() -> String {
    let overload = r#"
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          statusCode: 503
          message: "Selected model is at capacity. Please try a different model."
"#;
    let pong = r#"
  - llmResponse:
      - assistant:
          - [0, "pong"]
"#;
    format!(
        "name: \"prevented-halt\"\ntimeline:{}{pong}",
        overload.repeat(OVERLOADS)
    )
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

fn spawn_logged(program: &Path, args: &[String], log: &Path) -> tokio::process::Child {
    let out = std::fs::File::create(log).expect("create process log");
    let err = out.try_clone().expect("clone process log");
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {}: {error}", program.display()))
}

/// `/responses` requests the scenario mock answered.
fn count_upstream_requests(request_log: &Path) -> usize {
    std::fs::read_to_string(request_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| {
            entry["type"] == "response"
                && entry["path"].as_str().is_some_and(|path| path.ends_with("/responses"))
        })
        .count()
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

fn codex_exec_args(codex: &Path, provider_config: &[String]) -> Vec<String> {
    let mut args = vec![codex.display().to_string(), "exec".to_string()];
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

/// Environment a host shell may carry that would steer Codex or its HTTP
/// stack away from the path under test.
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

/// The `ProxyRateLimitAbsorbed` events of an AHR file.
fn absorbed_events(events: &[SessionEvent]) -> Vec<(String, u32)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ProxyRateLimitAbsorbed(event) => Some((
                String::from_utf8_lossy(&event.upstream_request_id).into_owned(),
                event.attempts,
            )),
            _ => None,
        })
        .collect()
}

/// The prevented-halts metric of `events`, per `kind`.
fn prevented_halts(session: &str, events: &[SessionEvent]) -> (u64, u64) {
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(PreventedHaltsDerivation::new()));
    let mut store = AnalyticsStore::new();
    processor.process(&SessionContext::new(session), events, &mut store);
    let scope = Scope::Session(session.to_string());
    let rate_limit = store.counter(
        &scope,
        &Metric::PreventedHalt,
        &format!("kind={}", kind::PROXY_RATE_LIMIT),
    );
    let total = store
        .counters()
        .filter(|counter| counter.scope == scope && counter.metric == Metric::PreventedHalt)
        .map(|counter| counter.value)
        .sum();
    (rate_limit, total)
}

async fn assert_absorbed_overload_counted_as_prevented_halt(path: ProxyPath) {
    let codex = codex_bin().expect("codex binary (checked by the caller)");
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    // Kept on failure so the logs can be read; removed once the run passed.
    let dir_buf = tempfile::Builder::new()
        .prefix(&format!("hd-prevented-halt-{}-", path.label()))
        .tempdir()
        .expect("tempdir")
        .keep();
    let dir = dir_buf.as_path();
    let log_path = dir.join("record.log");
    let codex_home = dir.join("codex-home");
    let work = dir.join("work");
    std::fs::create_dir_all(&codex_home).expect("create CODEX_HOME");
    std::fs::create_dir_all(&work).expect("create work dir");

    let scenario_file = dir.join("scenario.yaml");
    std::fs::write(&scenario_file, overload_scenario()).expect("write scenario");
    let request_log = dir.join("upstream-requests.jsonl");
    let mock_log = dir.join("scenario-mock.log");
    let mut mock = spawn_logged(
        &proxy,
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
            // The request log records an answered request only with these.
            "--log-body".to_string(),
            "--log-responses".to_string(),
            "--minimize-logs".to_string(),
        ],
        &mock_log,
    );
    let mock_url = format!(
        "http://127.0.0.1:{}",
        wait_for_port(&mock_log, "listening on port").await
    );

    // A Unix socket path is limited to ~104 bytes: keep it short.
    let socket_dir = tempfile::Builder::new().prefix("hd-").tempdir_in("/tmp").expect("socket dir");
    let socket = socket_dir.path().join("n.sock");
    let session_id = format!("hd-prevented-halt-{}", path.label());
    let backoff = [
        "--overload-initial-backoff-ms".to_string(),
        "50".to_string(),
    ];

    let mut forwarding_proxy = None;
    let child: Vec<String> = match path {
        ProxyPath::Rewriting => {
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
            args.extend(backoff.iter().cloned());
            forwarding_proxy = Some(spawn_logged(&proxy, &args, &proxy_log));
            let proxy_port = wait_for_port(&proxy_log, "listening on port").await;
            let prepared = reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("http client")
                .post(format!("http://127.0.0.1:{proxy_port}/prepare-session"))
                .json(&serde_json::json!({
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
            codex_exec_args(
                &codex,
                &http_provider_config(&format!("http://127.0.0.1:{proxy_port}/v1")),
            )
        }
        ProxyPath::MitmHttp | ProxyPath::MitmWebSocket => {
            let route = |host: &str| format!("{host}={mock_url},backend={mock_url}");
            let mut args = vec![
                proxy.display().to_string(),
                "raw-tls-mitm-launch".to_string(),
                // Codex reaches the interceptor through HTTPS_PROXY; the
                // redirect origin is required but unused.
                "--origin".to_string(),
                "127.0.0.1:9".to_string(),
                "--out-dir".to_string(),
                dir.join("mitm").display().to_string(),
                "--inject-codex-ca".to_string(),
                "--route".to_string(),
                route("api.openai.com"),
                "--route".to_string(),
                route("chatgpt.com"),
                "--notification-socket".to_string(),
                socket.display().to_string(),
            ];
            args.extend(backoff.iter().cloned());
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
                args.push("--child-env-template".to_string());
                args.push(assignment.to_string());
            }
            args.push("--".to_string());
            let provider = if path == ProxyPath::MitmHttp {
                http_provider_config("https://api.openai.com/v1")
            } else {
                Vec::new()
            };
            args.extend(codex_exec_args(&codex, &provider));
            args
        }
    };

    let mut cmd = Command::new(&ah);
    cmd.args(["agent", "record", "--headless", "--out-file"])
        .arg(dir.join("session.ahr"))
        .arg("--notification-socket")
        .arg(&socket)
        .args([
            "--session-id",
            &session_id,
            "--cols",
            "120",
            "--rows",
            "40",
            "--",
        ])
        .args(&child)
        .current_dir(&work)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .kill_on_drop(true);
    for name in SCRUBBED_ENV {
        cmd.env_remove(name);
    }
    cmd.env("CODEX_HOME", &codex_home)
        .env("OPENAI_API_KEY", SESSION_KEY)
        .env("CODEX_API_KEY", SESSION_KEY);
    if path != ProxyPath::Rewriting {
        cmd.env("OPENAI_BASE_URL", "https://api.openai.com/v1");
    }
    std::fs::create_dir_all(dir.join(".test-home")).expect("create isolated test home");
    std::fs::create_dir_all(dir.join(".test-ah-state")).expect("create isolated AH_HOME");
    cmd.env("_AH_TEST_HOME", dir.join(".test-home"))
        .env("AH_HOME", dir.join(".test-ah-state"));

    let output = tokio::time::timeout(RECORD_TIMEOUT, cmd.output())
        .await
        .unwrap_or_else(|_| panic!("recorded Codex run timed out; logs in {}", dir.display()))
        .expect("run ah agent record");
    write_command_log(&log_path, &output);
    if let Some(mut forwarding_proxy) = forwarding_proxy {
        let _ = forwarding_proxy.kill().await;
    }
    let _ = mock.kill().await;

    let context = format!(
        "path={}; logs in {} (record log {} bytes)",
        path.label(),
        dir.display(),
        file_size(&log_path)
    );
    assert!(
        output.status.success(),
        "the recorded Codex turn did not complete; {context}"
    );
    // Six overloads absorbed by the proxy, then the answer: Codex sent one
    // request, so the upstream saw seven.
    assert_eq!(
        count_upstream_requests(&request_log),
        OVERLOADS + 1,
        "upstream requests; {context}"
    );

    let events = session_events_from_ahr(&dir.join("session.ahr"));
    let absorbed = absorbed_events(&events);
    assert_eq!(
        absorbed.len(),
        1,
        "one ProxyRateLimitAbsorbed event: {absorbed:?}; {context}"
    );
    assert_eq!(
        absorbed[0].1, OVERLOADS as u32,
        "the episode folds every retry; {context}"
    );
    let (rate_limit, total) = prevented_halts(&session_id, &events);
    assert_eq!(
        (rate_limit, total),
        (1, 1),
        "prevented halts (proxy_rate_limit, all kinds); {context}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

macro_rules! per_path {
    ($($name:ident => $path:expr),+ $(,)?) => {
        $(
            /// A recorded Codex session whose provider overloads the proxy
            /// absorbed records one prevented halt in its AHR file.
            ///
            /// @tag halt-discovery
            /// @spec specs/Halt-Discovery.md#provider-overload-absorption
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() -> anyhow::Result<()> {
                ci_skip_tracker::skip_if_binary_unavailable!(
                    "codex",
                    "the HD-AREQ1 prevented-halt test records the real Codex CLI"
                );
                assert_absorbed_overload_counted_as_prevented_halt($path).await;
                Ok(())
            }
        )+
    };
}

per_path!(
    absorbed_overload_is_a_prevented_halt_in_the_ahr_rewriting => ProxyPath::Rewriting,
    absorbed_overload_is_a_prevented_halt_in_the_ahr_mitm_http => ProxyPath::MitmHttp,
    absorbed_overload_is_a_prevented_halt_in_the_ahr_mitm_websocket => ProxyPath::MitmWebSocket,
);
