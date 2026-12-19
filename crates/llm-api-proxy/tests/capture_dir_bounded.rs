// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's local capture directory holds a request body only while a
//! reader may need it, and is bounded (`specs/LLM-Request-Capture.md`
//! LRC-AREQ8; milestone M2h of the status-row plan;
//! `just test-rust-package-focused llm-api-proxy capture_dir_bounded`).
//!
//! The real raw TLS MITM listener (`TlsMitmProxy`, as the capture wrapper runs
//! it), with the real plaintext writer and the real request-log tee, and a
//! real HTTPS client. Mocks: the provider only, a loopback HTTPS server that
//! answers each request with one small Anthropic Messages response. A
//! "connected recorder" is a subscriber of the notification channel, which is
//! what each recorder connection is in the wrapper.
//!
//! Each test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::monitoring::PlaintextArtifactDir;
use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use llm_api_proxy::capture_dir::launch_plaintext_artifacts;
use llm_api_proxy::mitm::{
    GeneratedCa, GeneratedServerCertificate, MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca,
    issue_server_certificate, write_ca_to_dir,
};
use llm_api_proxy::notification_socket::ExpectedEventRequest;
use llm_api_proxy::request_recorder::{RequestRecordTee, RequestRecorder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-capture-dir-bounded-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    // Test code may print its log's path when the test panics (Logging Guidelines).
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The stand-in provider: every request is read to its end and answered with
/// one small Messages response.
async fn start_provider(ca: GeneratedCa, leaf: GeneratedServerCertificate) -> SocketAddr {
    let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 8192];
                let (head_end, content_length) = loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break (end + 4, length);
                    }
                };
                while buffer.len() < head_end + content_length {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                }
                let body = serde_json::json!({
                    "id": "msg_bounded", "type": "message", "role": "assistant",
                    "model": "claude-sonnet-4-5",
                    "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                    "usage": {"input_tokens": 3, "output_tokens": 1}
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

/// How the capture under test is set up.
#[derive(Clone, Copy)]
struct Setup {
    /// The plaintext writer runs (`--plaintext-artifacts`, which the
    /// launcher passes only with fixtures asked for).
    plaintext: bool,
    /// A recorder is connected: the notification channel has a subscriber.
    recorder: bool,
    /// `--request-fixtures`: the request log keeps whole bodies.
    fixtures: bool,
    /// The cap on the plaintext bodies.
    max_bytes: u64,
}

/// A capture session: the MITM, its out-dir, and a client through it.
struct Session {
    _temp: tempfile::TempDir,
    out_dir: PathBuf,
    client: reqwest::Client,
    _recorder: Option<broadcast::Receiver<ExpectedEventRequest>>,
    _event_tx: broadcast::Sender<ExpectedEventRequest>,
}

impl Session {
    fn plaintext(&self) -> PathBuf {
        self.out_dir.join("plaintext")
    }

    fn request_log(&self) -> PathBuf {
        self.out_dir.join("requests.jsonl")
    }
}

async fn start_session(setup: &Setup) -> Session {
    let temp = tempfile::tempdir().expect("tempdir");
    let out_dir = temp.path().join("claude").join("session-1");
    std::fs::create_dir_all(&out_dir).expect("out dir");
    let mitm_ca = generate_ca("agent-harbor-bounded-test-ca").expect("mitm ca");
    let (cert_path, key_path) = write_ca_to_dir(&mitm_ca, temp.path()).expect("write ca");
    let upstream_ca = generate_ca("agent-harbor-bounded-upstream-ca").expect("upstream ca");
    let leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write");
    let provider = start_provider(upstream_ca, leaf).await;

    // The writer as the capture wrapper configures it (`run_raw_tls_mitm_launch`
    // calls the same `launch_plaintext_artifacts`).
    let trust_class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    let plaintext = setup.plaintext.then(|| {
        launch_plaintext_artifacts(
            PlaintextArtifactDir::for_trusted_local(
                trust_class.trusted_local().expect("a trusted-local class yields the witness"),
                out_dir.join("plaintext"),
            ),
            setup.max_bytes,
            setup.fixtures,
        )
    });
    let log = out_dir.join("requests.jsonl").to_string_lossy().into_owned();
    let recorder = if setup.fixtures {
        RequestRecorder::new(Some(log))
    } else {
        RequestRecorder::new(Some(log)).without_bodies()
    };

    let (event_tx, event_rx) = broadcast::channel(4096);
    let event_rx = setup.recorder.then_some(event_rx);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        ca_cert_path: cert_path,
        ca_key_path: key_path,
        routes: HashMap::from([(
            "api.anthropic.com".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", provider.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: false,
        capture_tx: None,
        event_tx: Some(event_tx.clone()),
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        spend_gate: None,
        allowlist: None,
        plaintext_artifacts: plaintext,
        credential_broker: None,
        request_record_tee: Some(RequestRecordTee {
            recorder,
            agent: "claude-code".to_string(),
            version: "2.1.312".to_string(),
        }),
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind the MITM");
    let mitm_addr = mitm.local_addr().expect("addr");
    tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // The developer's own capture session exports HTTPS_PROXY; this client
        // must reach the listener directly.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("root"),
        )
        .resolve("api.anthropic.com", mitm_addr)
        .build()
        .expect("client");
    Session {
        _temp: temp,
        out_dir,
        client,
        _recorder: event_rx,
        _event_tx: event_tx,
    }
}

/// The `n`th request of a conversation: it repeats the turns before it, as an
/// agent's does, padded so each body is about `pad` bytes larger.
fn request(n: usize, pad: usize) -> serde_json::Value {
    let messages: Vec<serde_json::Value> = (1..=n)
        .map(|turn| serde_json::json!({"role": "user", "content": format!("turn {turn} {}", "x".repeat(pad))}))
        .collect();
    serde_json::json!({"model": "claude-sonnet-4-5", "max_tokens": 16, "messages": messages})
}

async fn send(session: &Session, body: &serde_json::Value) {
    let response = session
        .client
        .post("https://api.anthropic.com/v1/messages")
        .json(body)
        .send()
        .await
        .expect("the request through the capture");
    assert_eq!(response.status(), 200);
    let _ = response.bytes().await.expect("the answer");
}

/// The `plaintext/` body files, by name.
fn bodies(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|name| name.ends_with(".body"))
                .collect()
        })
        .unwrap_or_default()
}

fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

/// Poll `check` for up to five seconds: the writer releases an exchange and
/// the tee appends its line at the tail of the handler, after the response
/// reached the client.
async fn eventually(mut check: impl FnMut() -> bool) -> bool {
    for _ in 0..250 {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    check()
}

/// The JSON records of a log. A request log with bodies is written pretty,
/// a record over several lines, so the records are read as a stream.
fn log_lines(path: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::Deserializer::from_str(&text)
        .into_iter::<serde_json::Value>()
        .map_while(Result::ok)
        .collect()
}

const REQUESTS: usize = 20;

/// LRC-AREQ8: with the plaintext writer on and no fixtures asked for (the
/// writer as `--plaintext-artifacts` alone starts it) and a recorder
/// connected, the session leaves no `plaintext/` body, and a log without
/// fixtures carries the metadata and no body. The negative controls: without
/// a recorder the bodies are kept for the fallback, and with fixtures asked
/// for the log keeps every request byte for byte (what such a session keeps
/// in `plaintext/` is
/// [`a_recorded_session_with_fixtures_keeps_its_redacted_plaintext`]'s).
/// Falsified by the writer not removing a recorded exchange's files.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recorded_exchanges_leave_no_body_behind() {
    let mut log = TestLog::new("recorded_exchanges_leave_no_body_behind");
    let large = 1 << 30;

    // An ordinary session with its recorder connected.
    let session = start_session(&Setup {
        plaintext: true,
        recorder: true,
        fixtures: false,
        max_bytes: large,
    })
    .await;
    for n in 1..=REQUESTS {
        send(&session, &request(n, 64)).await;
    }
    let lines_written = eventually(|| log_lines(&session.request_log()).len() == REQUESTS).await;
    let released = eventually(|| bodies(&session.plaintext()).is_empty()).await;
    log.line(format!(
        "left in plaintext/: {:?}",
        bodies(&session.plaintext())
    ));
    assert!(
        lines_written,
        "every request has its line in requests.jsonl"
    );
    assert!(
        released,
        "no plaintext body is left once the recorder has the exchanges"
    );
    for line in log_lines(&session.request_log()) {
        log.line(line.to_string());
        assert!(
            line.get("body").is_none(),
            "no body in an ordinary session: {line}"
        );
        assert_eq!(line["type"], "request_metadata");
        assert!(line["body_len"].as_u64().is_some_and(|len| len > 0));
    }

    // Negative control: no recorder connected, so the fallback may need them.
    let unrecorded = start_session(&Setup {
        plaintext: true,
        recorder: false,
        fixtures: false,
        max_bytes: large,
    })
    .await;
    for n in 1..=REQUESTS {
        send(&unrecorded, &request(n, 64)).await;
    }
    let kept = eventually(|| {
        bodies(&unrecorded.plaintext())
            .iter()
            .filter(|b| b.ends_with(".request.body"))
            .count()
            == REQUESTS
    })
    .await;
    assert!(kept, "without a recorder every request body is kept");

    // Fixtures asked for: every request body, byte for byte.
    let fixtures = start_session(&Setup {
        plaintext: true,
        recorder: true,
        fixtures: true,
        max_bytes: large,
    })
    .await;
    let sent: Vec<serde_json::Value> = (1..=REQUESTS).map(|n| request(n, 64)).collect();
    for body in &sent {
        send(&fixtures, body).await;
    }
    assert!(eventually(|| log_lines(&fixtures.request_log()).len() == REQUESTS).await);
    let recorded: Vec<serde_json::Value> = log_lines(&fixtures.request_log())
        .into_iter()
        .map(|line| line["body"].clone())
        .collect();
    assert_eq!(
        recorded, sent,
        "with fixtures the log keeps every request body"
    );
}

/// The dummy bearer [`a_recorded_session_with_fixtures_keeps_its_redacted_plaintext`]
/// sends; no file of the capture may hold it.
const DUMMY_BEARER: &str = "dummy-capture-dir-bounded-bearer-7Q4K";

/// LRC-AREQ8's fixtures exception: a recorded session that asked for request
/// fixtures keeps its `plaintext/` files (within the cap) after the recorder
/// has the events, because the fixtures' readers need the bodies the request
/// log does not record (the SAC-M8 matrix reads Amp's thread socket and
/// Cursor CLI's Connect RPC turns from them; operator decision of
/// 2026-12-13). What is kept is redacted as § "Captured Data Model" says: the
/// `Authorization` value is a marker. The negative control: the same session
/// without fixtures removes them, so the files are not merely still there
/// because the release had not run yet. Falsified by the capture wrapper's
/// writer removing a recorded exchange's files whether or not fixtures were
/// asked for (`launch_plaintext_artifacts`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_session_with_fixtures_keeps_its_redacted_plaintext() {
    let mut log = TestLog::new("a_recorded_session_with_fixtures_keeps_its_redacted_plaintext");
    let requests = 5;
    let mut kept = Vec::new();
    for fixtures in [true, false] {
        let session = start_session(&Setup {
            plaintext: true,
            recorder: true,
            fixtures,
            max_bytes: 1 << 30,
        })
        .await;
        for n in 1..=requests {
            let response = session
                .client
                .post("https://api.anthropic.com/v1/messages")
                .header("authorization", format!("Bearer {DUMMY_BEARER}"))
                .json(&request(n, 64))
                .send()
                .await
                .expect("the request through the capture");
            assert_eq!(response.status(), 200);
            let _ = response.bytes().await.expect("the answer");
        }
        // The release follows each exchange's request-log line, so once every
        // line is there an exchange to be removed is gone within the poll.
        assert!(
            eventually(|| log_lines(&session.request_log()).len() == requests).await,
            "every request has its line in requests.jsonl"
        );
        let emptied = eventually(|| bodies(&session.plaintext()).is_empty()).await;
        let left = bodies(&session.plaintext());
        log.line(format!(
            "fixtures={fixtures}: emptied={emptied}, left in plaintext/: {left:?}"
        ));
        if !fixtures {
            assert!(
                emptied,
                "control: without fixtures a recorded exchange's files are removed: {left:?}"
            );
            continue;
        }
        let request_bodies = left.iter().filter(|name| name.ends_with(".request.body")).count();
        assert_eq!(
            request_bodies, requests,
            "with fixtures every request body is kept: {left:?}"
        );
        for file in files_under(&session.out_dir) {
            let text =
                String::from_utf8_lossy(&std::fs::read(&file).unwrap_or_default()).into_owned();
            assert!(
                !text.contains(DUMMY_BEARER),
                "{} holds the bearer",
                file.display()
            );
            if file.to_string_lossy().ends_with(".request.txt") {
                log.line(format!("{}:\n{text}", file.display()));
                assert!(
                    text.to_ascii_lowercase()
                        .contains("authorization: [redacted:credential-header]"),
                    "{} keeps the header's name with a marker",
                    file.display()
                );
                kept.push(file);
            }
        }
    }
    assert_eq!(kept.len(), requests, "one kept request head per request");
}

/// LRC-AREQ8: with a small cap and no recorder, `plaintext/` stays within
/// the cap plus one measuring step, keeps the newest bodies, and logs each
/// eviction in `body-evictions.ndjson`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_past_its_cap_keeps_its_newest_bodies() {
    let mut log = TestLog::new("a_session_past_its_cap_keeps_its_newest_bodies");
    let max_bytes: u64 = 256 * 1024;
    let session = start_session(&Setup {
        plaintext: true,
        recorder: false,
        fixtures: false,
        max_bytes,
    })
    .await;
    // Each request repeats the conversation: request n is about n * 2 KiB.
    let count = 40;
    for n in 1..=count {
        send(&session, &request(n, 2048)).await;
        let size = dir_bytes(&session.plaintext());
        log.line(format!("after request {n}: plaintext/ {size} bytes"));
        // One measuring step (a thirty-second of the cap) plus the request
        // and response written since the last measure.
        let slack = max_bytes / 32 + (n as u64 + 1) * 2200 + 4096;
        assert!(
            size <= max_bytes + slack,
            "plaintext/ holds {size} bytes after request {n}, over the cap {max_bytes} + {slack}"
        );
    }

    let evictions = log_lines(&session.out_dir.join("body-evictions.ndjson"));
    log.line(format!("evictions: {evictions:?}"));
    let evicted: BTreeSet<u64> = evictions
        .iter()
        .inspect(|line| assert_eq!(line["outcome"], "body_evicted"))
        .map(|line| line["seq"].as_u64().expect("seq"))
        .collect();
    assert!(!evicted.is_empty(), "the session went past its cap");
    assert!(evicted.contains(&1), "the oldest is evicted first");
    let kept: BTreeSet<u64> = bodies(&session.plaintext())
        .iter()
        .filter_map(|name| name.split('.').next()?.parse().ok())
        .collect();
    assert!(kept.contains(&(count as u64)), "the newest is kept");
    assert!(
        kept.iter().min() > evicted.iter().max(),
        "every kept body is newer than every evicted one: kept {kept:?}, evicted {evicted:?}"
    );
    assert_eq!(
        kept.len() + evicted.len(),
        count,
        "each request is either kept or logged as evicted"
    );
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// LRC-AREQ8: a default session (no fixtures asked for, so the launcher
/// passes no `--plaintext-artifacts`) writes a constant number of files
/// whatever its length: 10 requests and 60 leave the same files, the request
/// log among them, and no `plaintext/`. On 2026-12-10 about 190,000 small
/// per-request files exhausted arch's btrfs metadata. The negative control:
/// with the plaintext writer on, the count grows with the requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_default_session_writes_a_constant_number_of_files() {
    let mut log = TestLog::new("a_default_session_writes_a_constant_number_of_files");
    let default = Setup {
        plaintext: false,
        recorder: false,
        fixtures: false,
        max_bytes: 1 << 30,
    };
    let mut counts = Vec::new();
    for requests in [10, 60] {
        let session = start_session(&default).await;
        for n in 1..=requests {
            send(&session, &request(n, 64)).await;
        }
        assert!(
            eventually(|| log_lines(&session.request_log()).len() == requests).await,
            "every request has its line in requests.jsonl"
        );
        let files = files_under(&session.out_dir);
        log.line(format!("{requests} requests: {files:?}"));
        assert!(
            !session.plaintext().exists(),
            "no plaintext/ in a default session"
        );
        counts.push(files.len());
    }
    assert_eq!(
        counts[0], counts[1],
        "the file count does not grow with the requests"
    );
    assert!(
        counts[1] <= 2,
        "a default session writes O(1) files: {counts:?}"
    );

    // Negative control: the plaintext writer makes files per request.
    let writer = start_session(&Setup {
        plaintext: true,
        ..default
    })
    .await;
    for n in 1..=10 {
        send(&writer, &request(n, 64)).await;
    }
    assert!(
        eventually(|| files_under(&writer.out_dir).len() >= 10 * 4).await,
        "control: the writer leaves four files per request"
    );
}
