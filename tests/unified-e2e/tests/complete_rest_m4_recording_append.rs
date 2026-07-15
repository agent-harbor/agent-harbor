// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_api_contract::{
    RecordingAppendRequest, RecordingFinalizeRequest, SessionEvent, SessionStatus,
    SessionToolStatus,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::AbortHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("complete-rest-m4-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

async fn start_recording_server(
    db_path: &Path,
    recordings_dir: &Path,
) -> Result<(SocketAddr, Vec<AbortHandle>)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .context("server dependencies")?;
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.context("server")?;
    let bound = server.bind().await.context("bind server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(err) = bound.serve().await {
            tracing::warn!("Complete REST M4 server error: {err}");
        }
    });
    abort_handles.push(server_handle.abort_handle());
    wait_for_health(addr).await?;

    Ok((addr, abort_handles))
}

async fn wait_for_health(addr: SocketAddr) -> Result<()> {
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .context("health client")?;
    let healthz = format!("http://{addr}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if client
            .get(&healthz)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("recording server did not become healthy at {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn create_session(http: &Client, api_url: &str) -> Result<String> {
    let response = http
        .post(format!("{api_url}/sessions"))
        .json(&json!({
            "prompt": "Complete REST M4 binary recording append replay",
            "output": {
                "format": "text",
                "flavor": "native",
                "nonInteractive": true
            }
        }))
        .send()
        .await
        .context("POST /sessions")?;
    let status = response.status();
    let body: Value = response.json().await.context("session response JSON")?;
    assert!(
        status.is_success(),
        "create session failed with {status}: {body}"
    );
    Ok(body["session_id"].as_str().context("session_id in response")?.to_string())
}

fn original_events(session_id: &str) -> Vec<SessionEvent> {
    vec![
        SessionEvent::status(SessionStatus::Running, 1_000),
        SessionEvent::thought(
            format!("M4 binary append started for {session_id}"),
            None,
            2_000,
        ),
        SessionEvent::tool_use(
            "recording-append".to_string(),
            "stream binary AHR chunks".to_string(),
            "tool-m4".to_string(),
            SessionToolStatus::Completed,
            3_000,
        ),
    ]
}

fn encode_event_chunk(events: &[SessionEvent], first_seq: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for (offset, event) in events.iter().enumerate() {
        let seq = first_seq + offset as u32;
        let payload = serde_json::to_vec(event).expect("serialize event payload");
        let record = Record::AgentEvent(RecAgentEvent::new(
            10_000 + seq as u64,
            seq,
            EVENT_TAG_AGENT_MESSAGE,
            payload,
        ));
        let mut record_bytes = Vec::new();
        record.write_to(&mut record_bytes).expect("serialize AHR record");
        out.extend_from_slice(&(record_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&record_bytes);
    }
    out
}

async fn read_history(http: &Client, api_url: &str, session_id: &str) -> Result<Vec<Value>> {
    let response = http
        .get(format!(
            "{api_url}/sessions/{session_id}/events/history?limit=10"
        ))
        .send()
        .await
        .context("GET events/history")?;
    assert!(
        response.status().is_success(),
        "history request failed with {}",
        response.status()
    );
    let body: Value = response.json().await.context("history JSON")?;
    let mut events = body["events"].as_array().context("history events array")?.clone();
    events.reverse();
    Ok(events)
}

async fn read_sse_events(
    http: &Client,
    api_url: &str,
    session_id: &str,
    expected_count: usize,
) -> Result<Vec<Value>> {
    let mut response = http
        .get(format!("{api_url}/sessions/{session_id}/events"))
        .send()
        .await
        .context("GET events SSE")?;
    assert!(
        response.status().is_success(),
        "SSE request failed with {}",
        response.status()
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut body = String::new();
    let mut events = Vec::new();
    while tokio::time::Instant::now() < deadline && events.len() < expected_count {
        match tokio::time::timeout(Duration::from_millis(100), response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                body.push_str(&String::from_utf8_lossy(&chunk));
                events = parse_sse_data_events(&body)?;
            }
            Ok(Ok(None)) => break,
            _ => {}
        }
    }
    Ok(events)
}

fn parse_sse_data_events(body: &str) -> Result<Vec<Value>> {
    let mut events = Vec::new();
    for line in body.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        events.push(serde_json::from_str(data).context("parse SSE data JSON")?);
    }
    Ok(events)
}

fn abort_all(handles: Vec<AbortHandle>) {
    for handle in handles {
        handle.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_complete_rest_m4_binary_recording_append() {
    let mut log = TestLog::new("binary-recording-append");
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("complete-rest-m4.sqlite");
    let recordings_dir = tmp.path().join("recordings");
    let http = Client::builder()
        .no_proxy()
        // SSE is a long-lived response. Keep the total request budget above the
        // explicit ten-second replay deadline so reqwest cannot cancel a
        // healthy stream first when the workspace suite is saturated.
        .timeout(Duration::from_secs(15))
        .build()
        .expect("HTTP client");

    let (addr, handles) = start_recording_server(&db_path, &recordings_dir)
        .await
        .expect("start recording server");
    let api_url = format!("http://{addr}/api/v1");
    log.record(format!("initial server: {api_url}"));

    let session_id = create_session(&http, &api_url).await.expect("create session");
    let events = original_events(&session_id);
    let expected: Vec<Value> = events
        .iter()
        .map(|event| serde_json::to_value(event).expect("event to JSON"))
        .collect();

    let client = RestClient::from_url(&api_url, AuthConfig::default()).expect("REST client");
    client
        .recording_append(
            &session_id,
            &RecordingAppendRequest {
                frames: encode_event_chunk(&events[..2], 1),
                last_event_seq: 2,
            },
        )
        .await
        .expect("append first binary chunk");
    client
        .recording_append(
            &session_id,
            &RecordingAppendRequest {
                frames: encode_event_chunk(&events[2..], 3),
                last_event_seq: 3,
            },
        )
        .await
        .expect("append second binary chunk");
    client
        .recording_finalize(
            &session_id,
            &RecordingFinalizeRequest { final_event_seq: 3 },
        )
        .await
        .expect("finalize recording");

    let live_history = read_history(&http, &api_url, &session_id).await.expect("live history");
    assert_eq!(live_history, expected);

    abort_all(handles);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let (replay_addr, replay_handles) = start_recording_server(&db_path, &recordings_dir)
        .await
        .expect("restart replay server");
    let replay_api_url = format!("http://{replay_addr}/api/v1");
    log.record(format!("replay server: {replay_api_url}"));

    let replay_history =
        read_history(&http, &replay_api_url, &session_id).await.expect("replay history");
    assert_eq!(replay_history, expected);

    let replay_sse = read_sse_events(&http, &replay_api_url, &session_id, expected.len())
        .await
        .expect("replay SSE");
    assert_eq!(replay_sse, expected);

    abort_all(replay_handles);
}
