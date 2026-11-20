// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This test deliberately uses `eprintln!` for ad-hoc diagnostic dumps
// when the verification fails — the workspace's tracing subscriber is
// not initialised in test binaries by default, and the SC8 plan-file
// instructs operators to read the per-failure diagnostic block on
// stderr directly. The disallowed-methods lint is therefore not
// applicable inside this test surface.
#![allow(clippy::disallowed_methods)]

//! SC8 in-process verification of the in-VM recording stack.
//!
//! The full SC8 demo wants a real Tart VM to enroll back to the host
//! and dispatch `ExecuteAgent` over QUIC; that path is gated by SC3
//! enrollment plumbing that isn't always available in CI / dev hosts.
//!
//! This test exercises the SC8 *recorder + upload* contract directly:
//!
//! 1. Bring up an in-process REST server with the recording-append
//!    endpoint enabled (the same one the in-VM daemon talks to).
//! 2. Pre-register a session id in the host DB — the same step the
//!    real `vm-sessions/launch` handler now performs before
//!    dispatching `ExecuteAgent`.
//! 3. Call `InVmLocalServices::execute_agent` directly, pointed at the
//!    in-process REST URL.
//! 4. Verify the AHR file landed in the host's recordings dir and that
//!    `recordings_index` advanced and finalized at the acknowledged sequence.
//!
//! This is the most faithful end-to-end coverage we can give the SC8
//! seam without spinning up a real VM. The shape of the test mirrors
//! the production path: the in-VM service constructs an
//! `AhrUploader` from `server_url`, the recorder writes a local AHR,
//! and on completion every record is forwarded to the host.

#![cfg(unix)]

use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_cli::server::in_vm_local_services::InVmLocalServices;
use ah_cli::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices};
use ah_local_db::{Database, RecordingsIndexStore, test_insert_minimal_session_row};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use tokio::task::JoinHandle;

async fn spawn_recording_server(
    recordings_dir: &std::path::Path,
) -> (String, std::sync::Arc<Database>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let db = state.db.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = server.run().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    (base_url, db, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let dir = PathBuf::from("target/test-logs/ah-cli");
    std::fs::create_dir_all(&dir).expect("create SC8 test log directory");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time should be after Unix epoch")
        .as_nanos();
    let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
    let mut file = std::fs::File::create(&path).expect("create SC8 test log");
    writeln!(file, "test_name={test_name}").expect("write SC8 test log header");
    writeln!(file, "pid={}", std::process::id()).expect("write SC8 test log pid");
    (path, file)
}

fn test_log_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc8_in_vm_local_services_uploads_recording_to_host() {
    let (log_path, mut log) = create_test_log("sc8_in_vm_local_services_uploads_recording_to_host");
    let tmp = tempfile::tempdir().expect("tmp");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).unwrap();
    writeln!(log, "recordings_dir={}", recordings_dir.display()).expect("write SC8 test log");

    let (base_url, db, server_handle) = spawn_recording_server(&recordings_dir).await;
    writeln!(log, "base_url={base_url}").expect("write SC8 test log");

    // ---- Pre-register a session row (vm-sessions/launch's SC8 step). ----
    let session_id = "vm-session-sc8-test";
    test_insert_minimal_session_row(
        db.pool(),
        session_id,
        "00000000-0000-0000-0000-000000000000",
    )
    .await
    .expect("insert session row");

    // ---- Drive the in-VM service against the host URL. ----
    let svc = InVmLocalServices::new()
        .with_server_url(base_url.clone())
        .with_vm_id("sc8-test".to_string());

    // `agent = "echo"` so the recorder just runs /usr/bin/echo or a
    // PATH lookup. echo is PTY-friendly and exits immediately. The
    // SC8 path goes through PassthroughRecorder, writes a local AHR
    // file, and replays its records to `base_url` via AhrUploader.
    let req = ExecuteAgentRequest {
        session_id: Some(session_id),
        agent: "echo",
        prompt: Some("sc8-hello"),
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        non_interactive: true,
        fs_snapshots: None,
        credential_files: &[],
        credential_env: &[],
        output_files: &[],
        prompt_snapshot: None,
        session_deadline_unix: None,
    };

    // The host-assigned session id must be used for the upload so the
    // pre-registered host session receives the AHR frames.
    let result = svc.execute_agent(req).await.expect("execute_agent ok");
    writeln!(log, "execute_agent_result={result:?}").expect("write SC8 test log");
    assert_eq!(
        result.exit_code, 0,
        "agent should exit 0; stdout summary: {:?}",
        result
    );

    // ---- Verify the AHR upload landed. ----
    // The host's RecordingsIndexStore tracks the highest acknowledged
    // uploader frame sequence for the session id. PTY-only recordings
    // emit RecData bytes rather than AgentEvent indices, so this must
    // advance from the upload frame sequence rather than from the record
    // payload.
    let store = RecordingsIndexStore::new(db.pool());
    let mut row = None;
    for _ in 0..50 {
        if let Ok(Some(current)) = store.get(session_id).await {
            row = Some(current);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let row = row.expect("host's recordings_index row should exist after SC8 upload");
    assert!(
        row.acknowledged_seq > 0,
        "SC8 upload must advance acknowledged_seq for PTY/data records; row={row:?}"
    );
    assert!(
        row.finalized,
        "SC8 upload should finalize the recording row; row={row:?}"
    );
    assert_eq!(
        row.final_event_seq,
        Some(row.acknowledged_seq),
        "finalized event sequence should match the server-acknowledged sequence"
    );

    // Verify the events.ahr file landed on the host side as well. The
    // host's AHR writer flushes opportunistically — we poll briefly to
    // ride out any tail-end races between the uploader's last
    // `recording/append` POST and the writer's flush of the in-memory
    // buffer.
    let server_ahr_path = recordings_dir.join(session_id).join("events.ahr");
    writeln!(log, "server_ahr_path={}", server_ahr_path.display()).expect("write SC8 test log");
    let mut last_size = 0u64;
    for _ in 0..50 {
        if server_ahr_path.exists() {
            last_size = std::fs::metadata(&server_ahr_path).map(|m| m.len()).unwrap_or(0);
            if last_size > 0 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !server_ahr_path.exists() || last_size == 0 {
        // Dump diagnostic information before failing so future runs can
        // see what landed on disk even when the assertion blows up.
        writeln!(log, "SC8 diagnostic dump for failed test:").expect("write SC8 test log");
        writeln!(log, "  expected: {}", server_ahr_path.display()).expect("write SC8 test log");
        writeln!(log, "  recordings_dir: {}", recordings_dir.display())
            .expect("write SC8 test log");
        if let Ok(entries) = std::fs::read_dir(&recordings_dir) {
            for entry in entries.flatten() {
                writeln!(log, "    entry: {}", entry.path().display()).expect("write SC8 test log");
                if let Ok(sub) = std::fs::read_dir(entry.path()) {
                    for sub_entry in sub.flatten() {
                        let size =
                            std::fs::metadata(sub_entry.path()).map(|m| m.len()).unwrap_or(0);
                        writeln!(
                            log,
                            "      sub: {} ({} bytes)",
                            sub_entry.path().display(),
                            size
                        )
                        .expect("write SC8 test log");
                    }
                }
            }
        }
    }
    assert!(
        server_ahr_path.exists(),
        "host's events.ahr should exist at {}; diagnostic log: {} ({} bytes)",
        server_ahr_path.display(),
        log_path.display(),
        test_log_size(&log_path)
    );
    assert!(
        last_size > 0,
        "host's events.ahr should contain at least one block of records; diagnostic log: {} ({} bytes)",
        log_path.display(),
        test_log_size(&log_path)
    );

    // SC8 evidence dump — when AH_DEMO_PERSIST_DIR is set, copy the
    // host-side artifacts (events.ahr + a /api/v1/sessions JSON snapshot)
    // into a stable location so the harness can include them in the
    // final report. Cheap no-op when the env var is unset.
    if let Ok(dir) = std::env::var("AH_DEMO_PERSIST_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::copy(&server_ahr_path, format!("{dir}/events.ahr"));
        let listing =
            reqwest::Client::new().get(format!("{base_url}/api/v1/sessions")).send().await;
        if let Ok(resp) = listing {
            if let Ok(text) = resp.text().await {
                let _ = std::fs::write(format!("{dir}/sessions.json"), text);
            }
        }
        // Also dump the local in-VM recorder copy.
        for candidate in &[
            "/var/folders/7x/vkgqhwz90f5fm8rf6blm_n940000gn/T/ah-recordings/vm-session-sc8-test/events.ahr",
            "/tmp/ah-recordings/vm-session-sc8-test/events.ahr",
        ] {
            if std::path::Path::new(candidate).exists() {
                let _ = std::fs::copy(candidate, format!("{dir}/events.local.ahr"));
            }
        }
        writeln!(log, "SC8 evidence persisted to {dir}").expect("write SC8 test log");
        writeln!(log, "  host events.ahr size = {} bytes", last_size).expect("write SC8 test log");
        writeln!(
            log,
            "  host expected path   = {}",
            server_ahr_path.display()
        )
        .expect("write SC8 test log");
        writeln!(
            log,
            "  execute_agent stdout = {:?}",
            result.stdout.lines().next().unwrap_or("")
        )
        .expect("write SC8 test log");
    }

    server_handle.abort();
}
