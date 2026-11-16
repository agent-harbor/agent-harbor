// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager forks' **prefix-normalization stage**, end to end through the
//! real transparent-capture MITM (`specs/Active-Proxy.md` § "Prefix
//! normalization (Manager forks)", `specs/Manager-Agent.md` `FM-AREQ37`).
//!
//! What these tests drive is the path an agy Manager process takes with
//! request capture: agy speaks TLS to the MITM (`TlsMitmProxy`, the listener
//! `llm-api-proxy raw-tls-mitm-launch` runs), over HTTP/1.1 and over HTTP/2,
//! and the MITM forwards its Cloud Code requests to the provider. Each case
//! runs on both transports.
//!
//! # Mocks
//!
//! - **Fake upstream provider.** A plain-HTTP loopback server stands in for
//!   the Cloud Code endpoint. It records every request it receives, head and
//!   raw body bytes, and answers `200 {}`. Justification: the property under
//!   test is exactly what the proxy sends upstream ("forwarded byte for byte",
//!   "the notice turn is gone"), which only a recording upstream can show,
//!   and no call is made to a real provider. Everything between the client
//!   and that server (TLS termination, both HTTP stacks, body decoding and
//!   re-encoding, the stage and its ledger) is the production code.
//! - **`/dev/full` as the ledger** (Linux only), to make the ledger's write
//!   fail: the property is what the stage does when it cannot record, and a
//!   real disk cannot be made to fail on demand.
//!
//! @tag llm-api-proxy
//! @tag manager
//! @spec specs/Active-Proxy.md

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::prefix_normalization::{PrefixNormalizationSpec, PrefixRule};
use llm_api_proxy::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir};
use llm_api_proxy::monitor_bootstrap::SynthesizedTurnLedger;
use llm_api_proxy::prefix_normalization::{LEDGER_KIND, PrefixNormalizer};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The provider host agy believes it is talking to.
const PROVIDER_HOST: &str = "cloudcode-pa.test";

/// agy's streaming generation endpoint.
const STREAM_PATH: &str = "/v1internal:streamGenerateContent?alt=sse";

/// The baseline conversation and a `ForkConversation` fork of it.
const PARENT: &str = "11111111-2222-3333-4444-555555555555";
const FORK: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// One request the fake provider received.
#[derive(Debug, Clone)]
struct UpstreamRequest {
    head: String,
    raw: Vec<u8>,
}

impl UpstreamRequest {
    /// The body as JSON, decoded from gzip when the head says so.
    fn json(&self) -> Value {
        let gzip = self.head.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("content-encoding") && value.trim() == "gzip"
            })
        });
        let bytes = if gzip {
            let mut plain = Vec::new();
            std::io::Read::read_to_end(
                &mut flate2::read::GzDecoder::new(self.raw.as_slice()),
                &mut plain,
            )
            .expect("a gzip body");
            plain
        } else {
            self.raw.clone()
        };
        serde_json::from_slice(&bytes).expect("a JSON body")
    }
}

/// A plain-HTTP fake provider that records every request.
struct FakeUpstream {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<UpstreamRequest>>>,
}

impl FakeUpstream {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the fake upstream");
        let addr = listener.local_addr().expect("fake upstream address");
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let sink = sink.clone();
                tokio::spawn(async move {
                    let Some((head, raw)) = read_http_request(&mut socket).await else {
                        return;
                    };
                    sink.lock().expect("upstream log").push(UpstreamRequest { head, raw });
                    let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                                    content-length: 2\r\nconnection: close\r\n\r\n{}";
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { addr, received }
    }

    fn take(&self) -> Vec<UpstreamRequest> {
        std::mem::take(&mut *self.received.lock().expect("upstream log"))
    }
}

/// Read one HTTP/1.1 request (headers and a `content-length` body).
async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0usize);
    let mut body = buffer[header_end..].to_vec();
    while body.len() < length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some((head, body))
}

/// Which HTTP stack agy speaks to the MITM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Http1,
    Http2,
}

/// A running MITM in front of a fake upstream, and a client that trusts it.
struct ProxiedSession {
    upstream: FakeUpstream,
    client: reqwest::Client,
    transport: Transport,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl ProxiedSession {
    async fn start(dir: &Path, transport: Transport, stage: Option<Arc<PrefixNormalizer>>) -> Self {
        let upstream = FakeUpstream::start().await;
        let ca = generate_ca("agent-harbor-prefix-normalization-test-ca").expect("generate CA");
        let ca_dir = dir.join(format!("ca-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&ca_dir).expect("CA directory");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, &ca_dir).expect("write CA");
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen address"),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                PROVIDER_HOST.to_string(),
                MitmRoute {
                    upstream_base_url: format!("http://{}", upstream.addr),
                    custom_backend_base_url: None,
                },
            )]),
            upstream_ca_cert_path: None,
            enable_http2: true,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .expect("bind the MITM");
        let mitm = match stage {
            Some(stage) => mitm.with_prefix_normalization(stage),
            None => mitm,
        };
        let addr = mitm.local_addr().expect("MITM address");
        let task = tokio::spawn(mitm.run());
        let root = reqwest::Certificate::from_pem(ca.cert_pem.as_bytes()).expect("CA cert");
        let builder = reqwest::Client::builder()
            // Connect straight to the local listener: an ambient HTTPS_PROXY
            // must not intercept the client.
            .no_proxy()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(root)
            .resolve(PROVIDER_HOST, addr)
            .timeout(Duration::from_secs(60));
        let client = match transport {
            Transport::Http1 => builder.http1_only(),
            Transport::Http2 => builder,
        }
        .build()
        .expect("client");
        Self {
            upstream,
            client,
            transport,
            task,
        }
    }

    /// POST `body` (exactly these bytes) to agy's endpoint; the status.
    async fn post(&self, body: Vec<u8>, gzip: bool) -> u16 {
        let mut request = self
            .client
            .post(format!("https://{PROVIDER_HOST}{STREAM_PATH}"))
            .header("authorization", "Bearer test-token")
            .header("content-type", "application/json");
        if gzip {
            request = request.header("content-encoding", "gzip");
        }
        let response = request.body(body).send().await.expect("send through the MITM");
        let expected = match self.transport {
            Transport::Http1 => reqwest::Version::HTTP_11,
            Transport::Http2 => reqwest::Version::HTTP_2,
        };
        assert_eq!(response.version(), expected, "the transport under test");
        response.status().as_u16()
    }

    /// POST `body` as JSON and return what the provider received for it.
    async fn forward(&self, body: &Value, gzip: bool) -> (Vec<u8>, UpstreamRequest) {
        let mut bytes = serde_json::to_vec(body).expect("encode");
        if gzip {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&bytes).expect("gzip");
            bytes = encoder.finish().expect("gzip");
        }
        assert_eq!(self.post(bytes.clone(), gzip).await, 200);
        let mut received = self.upstream.take();
        assert_eq!(received.len(), 1, "one request reaches the provider");
        (bytes, received.remove(0))
    }
}

impl Drop for ProxiedSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// agy's request shape
// ---------------------------------------------------------------------------

/// An agy Cloud Code request of conversation `id` whose contents are `turns`.
fn agy_request(id: &str, turns: Vec<Value>) -> Value {
    json!({
        "project": "p",
        "model": "claude-sonnet-5-5-medium",
        "request": {
            "systemInstruction": {"role": "user", "parts": [
                {"text": "You are agy.\n"},
                {"text": format!("Conversation ID: {id}\nArtifacts: /h/brain/{id}\n")}
            ]},
            "contents": turns
        }
    })
}

fn user(text: &str) -> Value {
    json!({"role": "user", "parts": [{"text": text}]})
}

fn model(text: &str) -> Value {
    json!({"role": "model", "parts": [{"text": text}]})
}

/// agy's fork notice as agy 1.4.7 sends it (the directories shortened).
fn fork_notice() -> Value {
    user(&format!(
        "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n\
         <fork_notice>\nThis conversation was branched from a previous conversation \
         (ID: {PARENT}).\n- New artifact directory: /h/brain/{FORK}\n</fork_notice>\n\
         </SYSTEM_MESSAGE>"
    ))
}

/// The baseline's last request, and a fork's first: the baseline's turns,
/// then the notice, then the fork's question.
fn baseline_and_fork() -> (Value, Value) {
    let history = vec![
        user("journal entry 1"),
        model("Noted."),
        user("journal entry 2"),
    ];
    let baseline = agy_request(PARENT, history.clone());
    let mut fork_turns = history;
    fork_turns.push(model("Noted."));
    fork_turns.push(fork_notice());
    fork_turns.push(user("Event: which tasks are blocked?"));
    (baseline, agy_request(FORK, fork_turns))
}

/// What the fork must reach the provider as: the baseline's system
/// instruction and turns, its answer, then the question.
fn normalized_fork() -> Value {
    agy_request(
        PARENT,
        vec![
            user("journal entry 1"),
            model("Noted."),
            user("journal entry 2"),
            model("Noted."),
            user("Event: which tasks are blocked?"),
        ],
    )
}

fn stage(ledger: &Path) -> Arc<PrefixNormalizer> {
    let ledger = SynthesizedTurnLedger::open(ledger).expect("ledger");
    Arc::new(
        PrefixNormalizer::new(
            PrefixNormalizationSpec::agy_in_process_fork(),
            Arc::new(ledger),
        )
        .expect("stage"),
    )
}

fn ledger_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON record"))
        .collect()
}

fn ledger_path(dir: &Path) -> PathBuf {
    dir.join("synthesized-turns.jsonl")
}

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

/// Without a stage, the fork reaches the provider exactly as agy sent it:
/// its own conversation id and the notice turn.
async fn without_a_stage_nothing_is_rewritten(transport: Transport) {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = ProxiedSession::start(dir.path(), transport, None).await;
    let (baseline, fork) = baseline_and_fork();
    for body in [baseline, fork] {
        let (sent, received) = session.forward(&body, false).await;
        assert_eq!(received.raw, sent, "forwarded byte for byte");
    }
}

#[tokio::test]
async fn without_a_stage_nothing_is_rewritten_over_http1() {
    without_a_stage_nothing_is_rewritten(Transport::Http1).await;
}

#[tokio::test]
async fn without_a_stage_nothing_is_rewritten_over_http2() {
    without_a_stage_nothing_is_rewritten(Transport::Http2).await;
}

/// With the stage, the baseline is forwarded byte for byte and the fork
/// reaches the provider as the baseline's prefix, then its answer and the
/// question; a gzip-encoded fork is rewritten and re-encoded; the ledger
/// names the baseline id and each rewrite.
async fn a_fork_reaches_the_provider_with_the_baselines_prefix(transport: Transport) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = ledger_path(dir.path());
    let session = ProxiedSession::start(dir.path(), transport, Some(stage(&ledger))).await;
    let (baseline, fork) = baseline_and_fork();

    let (sent, received) = session.forward(&baseline, false).await;
    assert_eq!(
        received.raw, sent,
        "the baseline is forwarded byte for byte"
    );

    let (_, received) = session.forward(&fork, false).await;
    assert_eq!(received.json(), normalized_fork());
    let (_, received) = session.forward(&fork, true).await;
    assert!(received.head.to_ascii_lowercase().contains("content-encoding: gzip"));
    assert_eq!(
        received.json(),
        normalized_fork(),
        "decoded, rewritten, re-encoded"
    );

    let records = ledger_records(&ledger);
    assert_eq!(records.len(), 3, "{records:#?}");
    assert!(records.iter().all(|record| record["kind"] == LEDGER_KIND));
    assert_eq!(records[0]["baseline_conversation_id"], PARENT);
    assert_eq!(records[0]["target"], "/v1internal:streamGenerateContent");
    for record in &records[1..] {
        assert_eq!(
            record["rewrote"],
            json!([
                PrefixRule::AgyConversationId.as_str(),
                PrefixRule::AgyForkNotice.as_str()
            ])
        );
        assert_eq!(
            record["replaced_conversation_id"],
            json!({"from": FORK, "to": PARENT})
        );
        assert_eq!(record["dropped_turns"], 1);
    }
}

#[tokio::test]
async fn a_fork_reaches_the_provider_with_the_baselines_prefix_over_http1() {
    a_fork_reaches_the_provider_with_the_baselines_prefix(Transport::Http1).await;
}

#[tokio::test]
async fn a_fork_reaches_the_provider_with_the_baselines_prefix_over_http2() {
    a_fork_reaches_the_provider_with_the_baselines_prefix(Transport::Http2).await;
}

/// A rewrite the ledger cannot record is not made: the fork is forwarded as
/// agy sent it.
#[cfg(target_os = "linux")]
async fn an_unrecordable_rewrite_is_not_made(transport: Transport) {
    let dir = tempfile::tempdir().expect("tempdir");
    let session =
        ProxiedSession::start(dir.path(), transport, Some(stage(Path::new("/dev/full")))).await;
    let (baseline, fork) = baseline_and_fork();
    session.forward(&baseline, false).await;
    let (sent, received) = session.forward(&fork, false).await;
    assert_eq!(received.raw, sent, "forwarded as sent");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unrecordable_rewrite_is_not_made_over_http1() {
    an_unrecordable_rewrite_is_not_made(Transport::Http1).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unrecordable_rewrite_is_not_made_over_http2() {
    an_unrecordable_rewrite_is_not_made(Transport::Http2).await;
}
