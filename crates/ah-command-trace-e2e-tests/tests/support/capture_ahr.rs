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
