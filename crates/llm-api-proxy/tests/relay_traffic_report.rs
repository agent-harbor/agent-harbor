// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! The device relay reporting the session's LLM traffic sources to its
//! recorder (`specs/LLM-Traffic-Sources.md` § "Proxy capture records",
//! § "Relay tunnel records"; milestone M2 of
//! `milestones/2026-11-06-LLM-Traffic-Sources.milestones.org`).
//!
//! The remote proxy is the real `llm-api-proxy serve-remote` binary, the
//! relay the real `raw-tls-mitm-launch --remote-proxy` binary, and the
//! recorder's end of the notification socket the real
//! `ah_core::expected_events_client::ExpectedEventsClient`. The relay's agent
//! makes one provider request through it, which the proxy logs in the
//! capture session; the relay reads that log back and reports it, with its
//! own tunnel records, on the notification socket.
//!
//! # Mocks
//!
//! - **Simulated provider** (`support/remote_proxy.rs`): a loopback HTTPS
//!   server `serve-remote` routes `api.anthropic.com` to. Justification: no
//!   metered or credentialed calls to a real provider.
//! - **Probe agent** (`remote-proxy-probe-agent`) instead of a real agent
//!   CLI. Justification: what is under test is the relay's reporting, not an
//!   agent's HTTP client; the probe sends one request as Claude Code does.
//! - **Counting forwarder** (`the_remote_traffic_report_reuses_one_connection`):
//!   a loopback TCP listener between the relay and the real `serve-remote`
//!   that copies bytes both ways and counts the connections it accepts.
//!   Justification: each accepted connection is one TLS handshake with the
//!   proxy, and neither binary exposes a handshake count; the forwarder sees
//!   only TLS ciphertext and changes nothing in it.
//!
//! Every key and token here is a fake test value.

use ah_process_output::ReliableOutput;
#[path = "support/remote_proxy.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ah_core::expected_events_client::{ExpectedEventRequest, ExpectedEventsClient};
use ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent;
use llm_api_proxy::remote::relay;
use support::*;
use tokio::time::timeout;

const PLACEHOLDER: &str = "ah-proxy-managed";
const RELAY_DEADLINE: Duration = Duration::from_secs(120);

/// Run the relay with the probe as its child and the notification socket at
/// `socket`, presenting `capture_session_id:token`, while the test connects
/// to the socket as the recorder. Returns every traffic-source record
/// received, decoded, in order.
async fn run_recorded_relay(
    work: &Path,
    proxy: &ProxyProcess,
    ca_path: &Path,
    capture_session_id: &str,
    token: &str,
    log: &mut TestLog,
) -> Vec<TrafficSourceEvent> {
    let home = work.join("agent-home");
    let child = vec![
        env!("CARGO_BIN_EXE_remote-proxy-probe-agent").into(),
        "--report".into(),
        home.join("probe-report.json").into_os_string(),
    ];
    run_recorded_relay_with(
        work,
        proxy.addr().port(),
        &proxy.ca_sha256,
        ca_path,
        capture_session_id,
        token,
        child,
        log,
    )
    .await
}

/// [`run_recorded_relay`] with the relay dialing the remote proxy at
/// `remote_port` on [`PUBLIC_NAME`] and running `child` as its agent.
#[allow(clippy::too_many_arguments)]
async fn run_recorded_relay_with(
    work: &Path,
    remote_port: u16,
    ca_sha256: &str,
    ca_path: &Path,
    capture_session_id: &str,
    token: &str,
    child: Vec<std::ffi::OsString>,
    log: &mut TestLog,
) -> Vec<TrafficSourceEvent> {
    let home = work.join("agent-home");
    let cwd = work.join("agent-cwd");
    let out_dir = work.join("relay-out");
    for dir in [&home, &cwd] {
        std::fs::create_dir_all(dir).expect("create agent dir");
    }
    let socket: PathBuf = work.join("notify").join("events.sock");
    let fifo = relay::create_credential_fifo(&out_dir, capture_session_id, token)
        .expect("credential FIFO");
    let mut command = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    command
        .arg("raw-tls-mitm-launch")
        .arg("--out-dir")
        .arg(&out_dir)
        .arg("--notification-socket")
        .arg(&socket)
        .arg("--remote-proxy")
        .arg(format!("https://{PUBLIC_NAME}:{remote_port}"))
        .arg("--remote-proxy-ca")
        .arg(ca_path)
        .args(["--remote-proxy-ca-sha256", ca_sha256])
        .arg("--remote-proxy-credential-fifo")
        .arg(&fifo)
        .args(["--inject-node-extra-ca", "--inject-curl-ca"])
        .arg("--")
        .args(&child)
        .current_dir(&cwd)
        .env("HOME", &home)
        .env("ANTHROPIC_API_KEY", PLACEHOLDER)
        .env("RUST_LOG", "debug");
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NODE_EXTRA_CA_CERTS",
        "SSL_CERT_FILE",
        "CURL_CA_BUNDLE",
        "AH_NOTIFICATION_SOCKET",
    ] {
        command.env_remove(name);
    }
    command.stdin(Stdio::null());
    let relay_run = tokio::task::spawn_blocking(move || command.reliable_output());

    // The recorder: connect once the relay has bound the socket, and read
    // until the relay closes it after its final report. It runs apart from
    // the relay, so a relay that exits without binding the socket ends the
    // test with what was received rather than hanging it.
    let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = tokio::spawn({
        let received = std::sync::Arc::clone(&received);
        let socket = socket.clone();
        async move {
            let mut client = loop {
                match ExpectedEventsClient::connect(&socket).await {
                    Ok(client) => break client,
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            };
            while let Ok(request) = client.recv_request().await {
                if let ExpectedEventRequest::TrafficSourceRecords(data) = request {
                    received.lock().expect("records").push(data);
                }
            }
        }
    });
    let output = timeout(RELAY_DEADLINE, relay_run)
        .await
        .unwrap_or_else(|_| log.fail("the relay launch did not finish"))
        .expect("join")
        .expect("run the relay");
    log.line(format!(
        "relay exited {}; stderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    // The relay has drained its socket before exiting; the recorder ends on
    // the closed connection. A recorder that never connected is stopped.
    let mut recorder = recorder;
    if timeout(Duration::from_secs(5), &mut recorder).await.is_err() {
        recorder.abort();
        log.line("the recorder never connected or never saw the socket close");
    }
    let received = std::mem::take(&mut *received.lock().expect("records"));
    received
        .iter()
        .map(|data| {
            let event = TrafficSourceEvent::event_from_wire(&data.kind, &data.payload, None, 0)
                .unwrap_or_else(|| {
                    log.fail(format!(
                        "an undecodable record of kind {}",
                        String::from_utf8_lossy(&data.kind)
                    ))
                });
            TrafficSourceEvent::from_event(&event).expect("decodes")
        })
        .collect()
}

async fn proxy_with_session(
    work: &Path,
    provider: &ProviderSim,
    log: &mut TestLog,
) -> (ProxySetup, ProxyProcess, PathBuf, String) {
    let setup = ProxySetup::new(work).await.with_provider(provider);
    let proxy = setup.start(log, "traffic-report").await;
    let response = open_capture_session(
        proxy.addr(),
        &setup.ca_pem(),
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "traffic-report-session", "agent": "claude" }),
    )
    .await;
    log.check(
        response.status == 201,
        format!("capture session opened: {}", response.body_text()),
    );
    let id = capture_session_id(&response);
    let ca_path = setup.state_dir.join("ca.pem");
    (setup, proxy, ca_path, id)
}

/// The relay declares the session's sources, then reports the proxy's record
/// of the agent's request and its own tunnel to the provider, and ends with a
/// final batch of each kind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_sends_proxy_and_tunnel_records_to_the_recorder() {
    let mut log = TestLog::new("relay_sends_proxy_and_tunnel_records_to_the_recorder");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;

    let records = run_recorded_relay(
        work.path(),
        &proxy,
        &ca_path,
        &session,
        VALID_TOKEN,
        &mut log,
    )
    .await;
    log.line(format!("records: {records:#?}"));
    log.check(
        provider.accepted() >= 1,
        "the agent's request reached the provider",
    );

    match records.first() {
        Some(TrafficSourceEvent::Sources(declaration)) => {
            log.check(
                declaration.session_events.capture == "remote-relay",
                "the launch declares a remote-relay capture",
            );
            log.check(
                declaration
                    .proxy_capture
                    .as_ref()
                    .is_some_and(|proxy| proxy.capture_session_id == session),
                "the declaration names the capture session",
            );
            log.check(
                declaration.relay_tunnels.is_some(),
                "and the relay's tunnel log",
            );
        }
        other => log.fail(format!(
            "the first record is the declaration, not {other:?}"
        )),
    }

    let proxy_batches: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            TrafficSourceEvent::ProxyRequests(batch) => Some(batch),
            _ => None,
        })
        .collect();
    let proxy_records: Vec<_> = proxy_batches.iter().flat_map(|batch| &batch.records).collect();
    log.check(
        proxy_records.len() == 1,
        format!("the proxy's one logged request is reported: {proxy_records:?}"),
    );
    log.check(
        proxy_records[0].host == PROVIDER_HOST && proxy_records[0].status == 200,
        "it is the agent's request to the provider",
    );
    log.check(
        proxy_records[0].seq == 1 && !proxy_records[0].path.contains('?'),
        "numbered from 1, served without a query",
    );
    log.check(
        proxy_batches.iter().all(|batch| batch.capture_session_id == session),
        "every proxy batch names the capture session",
    );
    log.check(
        proxy_batches.last().is_some_and(|batch| batch.is_final),
        "the last proxy batch is final",
    );

    let tunnel_batches: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            TrafficSourceEvent::RelayTunnels(batch) => Some(batch),
            _ => None,
        })
        .collect();
    let tunnels: Vec<_> = tunnel_batches.iter().flat_map(|batch| &batch.records).collect();
    log.check(
        tunnels.iter().any(|tunnel| {
            tunnel.outcome == "tunnelled" && tunnel.target.starts_with(PROVIDER_HOST)
        }),
        format!("the tunnel to the provider is reported: {tunnels:?}"),
    );
    log.check(
        tunnel_batches.last().is_some_and(|batch| batch.is_final),
        "the last tunnel batch is final",
    );
    log.check(
        !records.iter().any(|record| matches!(record, TrafficSourceEvent::Status(_))),
        "a readable proxy log reports no failure",
    );
    let json = format!("{records:?}");
    log.check(
        !json.contains(VALID_TOKEN),
        "no record carries the device token",
    );
}

/// A proxy that refuses the relay's credential: the read of its log fails,
/// and the relay reports that as the proxy source's status, still closing
/// with a final tunnel batch that holds the refused tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_reports_an_unreachable_proxy_log() {
    let mut log = TestLog::new("relay_reports_an_unreachable_proxy_log");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;

    // The session's id with a token the proxy does not know.
    let records = run_recorded_relay(
        work.path(),
        &proxy,
        &ca_path,
        &session,
        UNKNOWN_TOKEN,
        &mut log,
    )
    .await;
    log.line(format!("records: {records:#?}"));

    let statuses: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            TrafficSourceEvent::Status(status) => Some(status),
            _ => None,
        })
        .collect();
    log.check(!statuses.is_empty(), "the failed read is reported");
    log.check(
        statuses.iter().all(|status| {
            status.source == "proxy-capture"
                && status.state == "unreachable"
                && status.capture_session_id == session
                && status.reason == "proxy_log_refused"
        }),
        format!("as the proxy source's unreachable status, refused: {statuses:?}"),
    );
    log.check(
        !records.iter().any(|record| {
            matches!(record, TrafficSourceEvent::ProxyRequests(batch) if !batch.records.is_empty())
        }),
        "no proxy records are reported",
    );
    let final_tunnels = records.iter().rev().find_map(|record| match record {
        TrafficSourceEvent::RelayTunnels(batch) => Some(batch),
        _ => None,
    });
    log.check(
        final_tunnels.is_some_and(|batch| batch.is_final),
        "the relay still closes with a final tunnel batch",
    );
    log.check(
        records.iter().any(|record| {
            matches!(
                record,
                TrafficSourceEvent::RelayTunnels(batch)
                    if batch.records.iter().any(|tunnel| tunnel.outcome == "refused")
            )
        }),
        "and it holds the refused tunnel",
    );
    let json = format!("{records:?}");
    log.check(!json.contains(UNKNOWN_TOKEN), "no record carries the token");
}

/// A loopback listener that forwards every connection to `upstream` and
/// counts them: one per TLS handshake with the proxy behind it.
struct CountingForwarder {
    port: u16,
    accepted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl CountingForwarder {
    async fn start(upstream: std::net::SocketAddr) -> Self {
        let listener =
            tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind forwarder");
        let port = listener.local_addr().expect("forwarder address").port();
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&accepted);
        let task = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    if let Ok(mut outbound) = tokio::net::TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
            }
        });
        Self {
            port,
            accepted,
            task,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for CountingForwarder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// AD-AREQ9, R7 (RA-M10 of `milestones/2026-11-25-Single-Instance-Work.milestones.org`):
/// a remote-mode relay whose agent stays idle for 60 s reads the proxy's
/// capture log every 15 s on one kept-alive connection, not a new TCP and
/// TLS handshake per read. Its reports still arrive: the declaration first,
/// a final batch of each kind, no failure status.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_remote_traffic_report_reuses_one_connection() {
    let mut log = TestLog::new("the_remote_traffic_report_reuses_one_connection");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;
    let forwarder = CountingForwarder::start(proxy.addr()).await;

    // Idle for 60 s: the reports at 15, 30, 45 and 60 s, then the final one.
    let child = vec!["/bin/sh".into(), "-c".into(), "sleep 61".into()];
    let records = run_recorded_relay_with(
        work.path(),
        forwarder.port,
        &proxy.ca_sha256,
        &ca_path,
        &session,
        VALID_TOKEN,
        child,
        &mut log,
    )
    .await;
    let connections = forwarder.accepted();
    log.line(format!(
        "connections to the proxy: {connections}; records: {records:#?}"
    ));

    log.check(
        matches!(records.first(), Some(TrafficSourceEvent::Sources(_))),
        "the relay declares its sources first",
    );
    log.check(
        !records.iter().any(|record| matches!(record, TrafficSourceEvent::Status(_))),
        "every read on the kept connection succeeded",
    );
    log.check(
        records.iter().any(
            |record| matches!(record, TrafficSourceEvent::ProxyRequests(batch) if batch.is_final),
        ),
        "the final read of the proxy's log is reported",
    );
    // The relay opens no tunnel for an idle agent: every connection to the
    // proxy is the reporter's. Five reads, one connection; one more is
    // allowed for a launch-time exchange the relay may make on its own.
    log.check(
        (1..=2).contains(&connections),
        format!(
            "five reads over 60 s use one kept-alive connection, not one each: {connections} \
             connections"
        ),
    );
}
