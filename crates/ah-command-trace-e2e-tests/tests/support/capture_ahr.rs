// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures shared by the request-capture e2e tests
//! (`transparent_capture_ahr.rs`, `host_home_credential_capture.rs`): a local
//! provider-shaped HTTP backend, AHR readers, per-test logs and the workspace
//! binaries the tests launch. Each test binary uses a subset.
#![allow(dead_code)]

use std::{
    fs::OpenOptions,
    io::Write as _,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command as StdCommand, Output},
};

use ah_recorder::{AhrEvent, replay_ahr_file};
use ah_rest_api_contract::types::SessionEvent;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};

#[derive(Debug)]
pub(crate) struct ObservedRequest {
    pub(crate) head: String,
    pub(crate) body: Vec<u8>,
}

pub(crate) async fn start_backend_http(
    response_body: &[u8],
) -> (SocketAddr, mpsc::Receiver<ObservedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
    let addr = listener.local_addr().expect("backend addr");
    let body = response_body.to_vec();
    let (tx, rx) = mpsc::channel(1);

    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept backend");
        let (head, request_body) = read_http_request(&mut stream).await;
        tx.send(ObservedRequest {
            head,
            body: request_body,
        })
        .await
        .expect("send backend request");
        write_http_response(&mut stream, 200, b"OK", &body).await;
    });

    (addr, rx)
}

pub(crate) async fn read_http_request<S>(stream: &mut S) -> (String, Vec<u8>)
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.expect("read request");
        assert_ne!(read, 0, "request closed before headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
    };
    let request_head = String::from_utf8(buffer[..header_end].to_vec()).expect("request head utf8");
    let content_length = request_head
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().expect("content length"))
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    let mut body = buffer[body_start..].to_vec();
    if body.len() < content_length {
        let already_read = body.len();
        body.resize(content_length, 0);
        stream.read_exact(&mut body[already_read..]).await.expect("read request body");
    }
    body.truncate(content_length);
    (request_head, body)
}

pub(crate) async fn write_http_response<S>(stream: &mut S, status: u16, reason: &[u8], body: &[u8])
where
    S: AsyncWrite + Unpin,
{
    stream
        .write_all(
            format!(
                "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                status,
                String::from_utf8_lossy(reason),
                body.len()
            )
            .as_bytes(),
        )
        .await
        .expect("write response head");
    stream.write_all(body).await.expect("write response body");
    stream.shutdown().await.expect("shutdown response");
}

pub(crate) fn session_events_from_ahr(path: &Path) -> Vec<SessionEvent> {
    let replay = replay_ahr_file(path)
        .unwrap_or_else(|error| panic!("replay AHR {}: {error}", path.display()));
    replay
        .events
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => serde_json::from_slice(&payload).ok(),
            _ => None,
        })
        .collect()
}

/// The session's effective monitoring capability: the LAST capability event.
///
/// The recorder writes one when the session starts and supersedes it at the
/// end when the evidence differs (capture that never attached, a shielding
/// degrade), so the last one is authoritative
/// (`specs/LLM-Request-Capture.md` §"Monitoring Capability Model").
pub(crate) fn monitoring_capabilities(events: &[SessionEvent]) -> serde_json::Value {
    all_monitoring_capabilities(events)
        .pop()
        .expect("AHR did not contain monitoring capability event")
}

/// Every monitoring capability event in the AHR, in order.
pub(crate) fn all_monitoring_capabilities(events: &[SessionEvent]) -> Vec<serde_json::Value> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice() == b"monitoring_capabilities" =>
            {
                let payload = orchestration
                    .payload
                    .as_ref()
                    .expect("monitoring capability event should carry payload");
                let value: serde_json::Value =
                    serde_json::from_slice(payload).expect("monitoring capability payload json");
                Some(value["monitoring"].clone())
            }
            _ => None,
        })
        .collect()
}

/// The session's sources declaration: the LAST `llm_traffic_sources` event
/// (`specs/LLM-Traffic-Sources.md` § "The sources declaration"), which is the
/// one a reader applies.
pub(crate) fn sources_declaration(
    events: &[SessionEvent],
) -> ah_rest_api_contract::llm_traffic_sources::SourcesDeclaration {
    use ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent;
    events
        .iter()
        .rev()
        .filter_map(|event| match TrafficSourceEvent::from_event(event) {
            Some(TrafficSourceEvent::Sources(declaration)) => Some(declaration),
            _ => None,
        })
        .next()
        .expect("AHR did not contain a sources declaration")
}

pub(crate) fn llm_request_events(
    events: &[SessionEvent],
) -> Vec<&ah_rest_api_contract::types::SessionLlmRequestEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::LlmRequest(event) => Some(event),
            _ => None,
        })
        .collect()
}

pub(crate) fn write_command_log(path: &Path, output: &Output) {
    let mut log = Vec::new();
    log.extend_from_slice(b"--- stdout ---\n");
    log.extend_from_slice(&output.stdout);
    log.extend_from_slice(b"\n--- stderr ---\n");
    log.extend_from_slice(&output.stderr);
    log.extend_from_slice(format!("\n--- status ---\n{}\n", output.status).as_bytes());
    std::fs::write(path, log).expect("write command log");
}

pub(crate) fn append_fixture_log(path: &Path, message: &str) {
    let mut file = OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap_or_else(|error| panic!("open fixture log {}: {error}", path.display()));
    file.write_all(message.as_bytes())
        .unwrap_or_else(|error| panic!("append fixture log {}: {error}", path.display()));
}

pub(crate) fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

pub(crate) fn ah_path() -> PathBuf {
    workspace_binary_path("ah", "ah-cli")
}

/// The variables an `ah` session exports to the processes it launches, which
/// a test run from inside a session (every fleet agent's) inherits and which
/// must not reach the `ah` under test:
///
/// - `AH_BIN`: `ah <agent>` re-launches itself through the program it names,
///   so an inherited one swaps the build under test for the installed one
///   (issue 2026-11-06-transparent-capture-tests-inherit-an-enclosing-sessions-ah-bin-so-the-ah-under-test-hands-its-launch-to-the-installed-one);
/// - the enclosing session's identity and channels: its id, recorder, command
///   trace, notification, fork and daemon-spawn sockets, runtime root and
///   activation store, which would attach the launch under test to it;
/// - its monitoring and capture state, which describe the enclosing session's
///   agent, not this one;
/// - its log file, Nix store and GC-root paths, snapshot and interception
///   settings, and the agent binary override it was launched with.
///
/// Named rather than matched by prefix: the test runner sets `AH_*` variables
/// of its own (`AH_REST_PORT`, `AH_SBX_HELPER_BIN`, `AH_CMDTRACE_SHIM`, …)
/// that the launches need. The list is the environment an `ah` session's agent
/// was observed with on 2026-11-06; a variable a session starts exporting
/// later has to be added here.
///
/// Two inherited variables are deliberately left alone: `AH_SANDBOX_TOOLS_DIR`,
/// which the development shell sets too, and the enclosing session's
/// command-trace shim in `LD_PRELOAD`, which this list cannot take away from
/// the test process itself; the tests that a stacked shim breaks detect it
/// and say so (`stacked_shims.rs`, `shim_injection_smoke.rs`).
pub(crate) const ENCLOSING_SESSION_LAUNCH_ENV: &[&str] = &[
    "AH_BIN",
    "AH_SESSION_ID",
    "AH_AGENT_LAUNCHED_BY",
    "AH_RECORDER_IPC_SOCKET",
    "AH_CMDTRACE_SOCKET",
    "AH_CMDTRACE_LOG",
    "AH_NOTIFICATION_SOCKET",
    "AH_NOTIFICATION_SINK_SOCKET",
    "AH_SESSION_FORK_SOCKET",
    "AH_DAEMON_SPAWN_SOCKET",
    "AH_DAEMON_SPAWN_PID_FILE",
    "AH_DAEMON_SPAWN_OWNER_PID",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_ACTIVATION_STORE",
    "AH_MONITORING",
    "AH_MONITORING_CAPABILITIES",
    "AH_REQUEST_CAPTURE_ACTIVE",
    "AH_LOG_FILE",
    "AH_NIX_STORE_BIN",
    "AH_NIX_GC_ROOTS_DIR",
    "AH_CONTINUOUS_SNAPSHOTS",
    "AH_STATIC_SYSCALL_INTERCEPTION_METHOD",
    "AH_CLAUDE_BINARY",
];

/// Remove [`ENCLOSING_SESSION_LAUNCH_ENV`] from a launch of the `ah` under
/// test. Call it before setting the launch's own variables, so a test that
/// sets one of them on purpose (an agent binary override) keeps its value.
pub(crate) fn clear_enclosing_session_env(cmd: &mut tokio::process::Command) {
    clear_enclosing_session_env_with(|key| {
        cmd.env_remove(key);
    });
}

/// [`clear_enclosing_session_env`] for a launch built some other way (a
/// pseudo-terminal's `portable_pty::CommandBuilder`, which copies this
/// process's environment when it is created): `remove` removes one variable.
pub(crate) fn clear_enclosing_session_env_with(mut remove: impl FnMut(&str)) {
    for key in ENCLOSING_SESSION_LAUNCH_ENV {
        remove(key);
    }
}

pub(crate) fn llm_api_proxy_path() -> PathBuf {
    workspace_binary_path("llm-api-proxy", "llm-api-proxy")
}

pub(crate) fn https_origin_client_path() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_https_origin_client") {
        return PathBuf::from(path);
    }

    let exe = std::env::current_exe().expect("current test executable");
    let deps_dir = exe.parent().expect("test executable parent");
    let profile_dir = deps_dir.parent().expect("profile directory");
    profile_dir.join(if cfg!(windows) {
        "https_origin_client.exe"
    } else {
        "https_origin_client"
    })
}

pub(crate) fn workspace_binary_path(bin: &str, package: &str) -> PathBuf {
    let env_key = format!("CARGO_BIN_EXE_{bin}");
    if let Some(path) = std::env::var_os(&env_key) {
        return PathBuf::from(path);
    }

    let exe = std::env::current_exe().expect("current test executable");
    let deps_dir = exe.parent().expect("test executable parent");
    let profile_dir = deps_dir.parent().expect("profile directory");
    let path = profile_dir.join(if cfg!(windows) {
        format!("{bin}.exe")
    } else {
        bin.to_string()
    });
    if path.is_file() {
        return path;
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = StdCommand::new(cargo)
        .args(["build", "-p", package, "--bin", bin])
        .status()
        .unwrap_or_else(|error| panic!("invoke cargo build for {bin}: {error}"));
    assert!(status.success(), "failed to build {bin}");
    path
}
