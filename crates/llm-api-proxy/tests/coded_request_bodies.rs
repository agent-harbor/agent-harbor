// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request bodies that carry a `Content-Encoding`
//! (<https://www.rfc-editor.org/rfc/rfc9110#section-8.4>) through the raw TLS
//! MITM: outbound secret shielding reads them decoded, and so does the
//! capture.
//!
//! An agent may compress its model requests; Copilot CLI's interactive
//! session sends every one as a `zstd` frame (RFC 8878 § 7.2,
//! <https://www.rfc-editor.org/rfc/rfc8878#section-7.2>). The claims under
//! test (`specs/Outbound-Secret-Shielding.md` § Content-coded request bodies,
//! `specs/LLM-Request-Capture.md`):
//!
//! - a coded body is decoded before the shield scans it, for every coding the
//!   proxy reads (`zstd`, `br`, `gzip`, `deflate`, a stacked list), so a
//!   known secret or a pattern hit inside it never reaches the provider;
//! - a body the shield rewrote is forwarded plain, with no
//!   `Content-Encoding` and a `Content-Length` that matches it; a body it did
//!   not change is forwarded byte-identical with its own coding;
//! - while shielding is active, a body declaring a coding the proxy cannot
//!   decode (an unknown coding, a corrupt stream, a decompression bomb) is
//!   refused and never relayed, in `on` mode as in `strict`;
//! - the capture (`requests.jsonl`, the semantic events) records a coded
//!   request decoded.
//!
//! # Stand-ins, and why
//!
//! - **The provider** is a plain-HTTP loopback server the MITM route points
//!   at. It records every request's head and its raw body bytes. What crossed
//!   the proxy toward the provider is the leak oracle, which only a recording
//!   upstream can show; no real provider is called (tests must not use real
//!   accounts).
//! - **The agent** is a `reqwest` client that speaks TLS to the MITM listener
//!   (trusting the MITM CA) over HTTP/1.1 or HTTP/2, and sends a body it
//!   compressed itself with the real codec crates (`zstd`, `brotli`,
//!   `flate2`), with the `Content-Encoding` an agent would declare. The
//!   request shape, not the agent, is what the proxy acts on.
//!
//! Everything between them is production code: the MITM listener, both
//! request handlers, the shielding runtime the launcher builds
//! ([`build_shielding_components`]) and the request recorder.
//!
//! @spec specs/Outbound-Secret-Shielding.md
//! @spec specs/LLM-Request-Capture.md

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_active_proxy::shield::ShieldPattern;
use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use llm_api_proxy::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir};
use llm_api_proxy::notification_socket::ExpectedEventRequest;
use llm_api_proxy::request_recorder::{RequestRecordTee, RequestRecorder};
use llm_api_proxy::request_shield::RequestShieldRuntime;
use llm_api_proxy::shielding_launch::{ShieldingLaunch, build_shielding_components};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;

/// The provider host the agent believes it is talking to. `/v1/messages` on
/// it is an inference endpoint, the only kind the shield scans.
const HOST: &str = "api.anthropic.com";

/// An invented declared secret.
const SECRET: &str = "ah-test-coded-secret-4d1e8b9a27c6";

/// An invented IBAN that passes its checksum (a department pattern hit).
const IBAN: &str = "DE89370400440532013000";

/// The proxy's bound on a request body (`mitm::MAX_BODY_BYTES`, 16 MiB): the
/// most it reads off the wire, and the most a coded body may decode to.
const BODY_LIMIT: usize = 16 * 1024 * 1024;

/// How long a test waits for any one exchange.
const DEADLINE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Codecs (the agent's side and the oracle's side)
// ---------------------------------------------------------------------------

fn zstd_encode(body: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(body, 3).expect("zstd encode")
}

fn brotli_encode(body: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    {
        let mut encoder = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
        encoder.write_all(body).expect("brotli encode");
    }
    encoded
}

fn gzip_encode(body: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body).expect("gzip encode");
    encoder.finish().expect("gzip encode")
}

fn zlib_encode(body: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body).expect("deflate encode");
    encoder.finish().expect("deflate encode")
}

/// `body` coded with each coding of the comma-separated `codings`, applied in
/// the order listed (RFC 9110 § 8.4: the list names them in that order).
fn encode_with(codings: &str, body: &[u8]) -> Vec<u8> {
    codings
        .split(',')
        .map(str::trim)
        .fold(body.to_vec(), |coded, coding| match coding {
            "zstd" => zstd_encode(&coded),
            "br" => brotli_encode(&coded),
            "gzip" | "x-gzip" => gzip_encode(&coded),
            "deflate" => zlib_encode(&coded),
            other => panic!("the test encodes no {other}"),
        })
}

/// The oracle's own decoder (the codec crates, not the proxy's decoder):
/// `body` with every coding of `codings` undone, last applied first. `None`
/// when a layer does not decode.
fn decode_with(codings: &str, body: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = body.to_vec();
    for coding in codings.split(',').map(str::trim).filter(|c| !c.is_empty()).rev() {
        let mut out = Vec::new();
        match coding.to_ascii_lowercase().as_str() {
            "identity" => continue,
            "zstd" => out = zstd::stream::decode_all(decoded.as_slice()).ok()?,
            "br" => {
                brotli::Decompressor::new(decoded.as_slice(), 4096).read_to_end(&mut out).ok()?;
            }
            "gzip" | "x-gzip" => {
                flate2::read::GzDecoder::new(decoded.as_slice()).read_to_end(&mut out).ok()?;
            }
            "deflate" => {
                flate2::read::ZlibDecoder::new(decoded.as_slice()).read_to_end(&mut out).ok()?;
            }
            _ => return None,
        }
        decoded = out;
    }
    Some(decoded)
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

// ---------------------------------------------------------------------------
// The recording provider
// ---------------------------------------------------------------------------

/// One request as the provider received it.
#[derive(Debug, Clone)]
struct Received {
    /// Header names lowercased, in arrival order.
    headers: Vec<(String, String)>,
    /// The body as it came off the wire (de-chunked when chunked).
    raw_body: Vec<u8>,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The `x-case` marker the agent set, naming the test case.
    fn case(&self) -> &str {
        self.header("x-case").unwrap_or_default()
    }

    /// The body decoded with the `Content-Encoding` the provider saw.
    fn decoded_body(&self) -> Option<Vec<u8>> {
        decode_with(
            self.header("content-encoding").unwrap_or(""),
            &self.raw_body,
        )
    }
}

/// A loopback HTTP/1.1 provider recording every request.
struct Provider {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Provider {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
        let addr = listener.local_addr().expect("provider address");
        let received = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&received);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut stream).await else {
                        return;
                    };
                    recorded.lock().unwrap().push(request);
                    let answer = json!({
                        "id": "msg_coded_request",
                        "type": "message",
                        "role": "assistant",
                        "model": "test-model",
                        "content": [{ "type": "text", "text": "ok" }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 3, "output_tokens": 1 }
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { addr, received }
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    /// The requests of test case `case`.
    fn of_case(&self, case: &str) -> Vec<Received> {
        self.received().into_iter().filter(|r| r.case() == case).collect()
    }
}

/// Read one HTTP/1.1 request (content-length or chunked).
async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Received> {
    let mut buffer = Vec::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let headers: Vec<(String, String)> = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let header = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let mut rest = buffer[header_end + 4..].to_vec();
    let raw_body = if header("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        while !rest.windows(5).any(|window| window == b"0\r\n\r\n") {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            rest.extend_from_slice(&chunk[..read]);
        }
        let mut body = Vec::new();
        let mut cursor = 0;
        loop {
            let line_end = cursor + rest[cursor..].windows(2).position(|w| w == b"\r\n")?;
            let size = usize::from_str_radix(
                std::str::from_utf8(&rest[cursor..line_end]).ok()?.trim(),
                16,
            )
            .ok()?;
            if size == 0 {
                break body;
            }
            let start = line_end + 2;
            body.extend_from_slice(rest.get(start..start + size)?);
            cursor = start + size + 2;
        }
    } else {
        let length = header("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        while rest.len() < length {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            rest.extend_from_slice(&chunk[..read]);
        }
        rest.truncate(length);
        rest
    };
    Some(Received { headers, raw_body })
}

// ---------------------------------------------------------------------------
// The MITM and the agent
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Http1,
    Http2,
}

/// A running MITM in front of a [`Provider`], and an agent client per
/// transport.
struct Session {
    _temp: tempfile::TempDir,
    provider: Provider,
    clients: HashMap<&'static str, reqwest::Client>,
    request_log: std::path::PathBuf,
    events: broadcast::Receiver<ExpectedEventRequest>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Session {
    /// A MITM with `runtime` as its request shield (none: shielding off) and
    /// a request recorder writing `requests.jsonl`.
    async fn start(runtime: Option<Arc<RequestShieldRuntime>>) -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let provider = Provider::start().await;
        let mitm_ca = generate_ca("agent-harbor-coded-request-ca").expect("generate mitm ca");
        let (ca_cert_path, ca_key_path) =
            write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");
        let request_log = temp.path().join("requests.jsonl");
        let (event_tx, events) = broadcast::channel(256);
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                HOST.to_string(),
                MitmRoute {
                    upstream_base_url: format!("http://{}", provider.addr),
                    custom_backend_base_url: None,
                },
            )]),
            upstream_ca_cert_path: None,
            enable_http2: true,
            capture_tx: None,
            event_tx: Some(event_tx),
            request_shield_runtime: runtime,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: Some(RequestRecordTee {
                recorder: RequestRecorder::new(Some(request_log.to_string_lossy().to_string())),
                agent: "copilot".to_string(),
                version: "1.0.105".to_string(),
            }),
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .expect("bind mitm");
        let mitm_addr = mitm.local_addr().expect("mitm addr");
        let task = tokio::spawn(mitm.run());
        let client = |http1: bool| {
            let builder = reqwest::Client::builder()
                .use_rustls_tls()
                // Straight to the MITM: an ambient HTTPS_PROXY must not
                // intercept the agent and present a foreign CA.
                .no_proxy()
                .tls_built_in_root_certs(false)
                .add_root_certificate(
                    reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes())
                        .expect("mitm root cert"),
                )
                .resolve(HOST, mitm_addr)
                .timeout(DEADLINE);
            let builder = if http1 { builder.http1_only() } else { builder };
            builder.build().expect("build agent client")
        };
        let clients = HashMap::from([("http1", client(true)), ("http2", client(false))]);
        Self {
            _temp: temp,
            provider,
            clients,
            request_log,
            events,
            task,
        }
    }

    /// Send `body` declared as `content_encoding` (`None`: no header) over
    /// `transport`, marked `case`; the status the agent got.
    async fn send(
        &self,
        transport: Transport,
        case: &str,
        content_encoding: Option<&str>,
        body: Vec<u8>,
    ) -> u16 {
        let client = &self.clients[match transport {
            Transport::Http1 => "http1",
            Transport::Http2 => "http2",
        }];
        let mut request = client
            .post(format!("https://{HOST}/v1/messages"))
            .header("x-case", case)
            .header("x-api-key", "invented-fixture-key")
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .body(body);
        if let Some(coding) = content_encoding {
            request = request.header("content-encoding", coding);
        }
        let response = request.send().await.expect("the agent's request completed");
        let expected = match transport {
            Transport::Http1 => reqwest::Version::HTTP_11,
            Transport::Http2 => reqwest::Version::HTTP_2,
        };
        assert_eq!(
            response.version(),
            expected,
            "{case}: the agent spoke {transport:?}"
        );
        let status = response.status().as_u16();
        let _ = response.bytes().await;
        status
    }

    /// The `requests.jsonl` records, once `count` have been written.
    async fn request_records(&self, count: usize) -> Vec<Value> {
        let read = async {
            loop {
                let records: Vec<Value> = std::fs::read_to_string(&self.request_log)
                    .ok()
                    .map(|raw| {
                        serde_json::Deserializer::from_str(&raw)
                            .into_iter::<Value>()
                            .filter_map(Result::ok)
                            .collect()
                    })
                    .unwrap_or_default();
                if records.len() >= count {
                    return records;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .unwrap_or_else(|_| panic!("requests.jsonl holds {count} record(s)"))
    }

    /// The model of the next `LlmApiCall` semantic event.
    async fn next_llm_call_model(&mut self) -> String {
        let next = async {
            loop {
                match self.events.recv().await {
                    Ok(ExpectedEventRequest::LlmApiCall(data)) => {
                        return data.model_str().unwrap_or_default().to_string();
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => panic!("event channel closed"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), next)
            .await
            .expect("an LlmApiCall event")
    }
}

/// The request runtime the launcher builds for `launch` in a trusted-local
/// session.
fn runtime_for(launch: ShieldingLaunch) -> Arc<RequestShieldRuntime> {
    let class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    build_shielding_components(&launch, &class)
        .expect("shielding is active")
        .request_shield_runtime
}

/// `--secret-shield-mode <mode> --shield-secret SECRET`.
fn secret_runtime(mode: &str) -> Arc<RequestShieldRuntime> {
    runtime_for(ShieldingLaunch {
        mode: Some(mode.to_string()),
        secrets: vec![SECRET.to_string()],
        ..Default::default()
    })
}

/// A Messages request whose user turn says `text`.
fn messages_body(text: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "test-model",
        "max_tokens": 64,
        "messages": [{ "role": "user", "content": text }]
    }))
    .unwrap()
}

/// A Messages request of exactly `len` bytes (padded inside its one string
/// with spaces, which nothing detects), carrying no secret.
fn messages_body_of_len(len: usize) -> Vec<u8> {
    let prefix =
        r#"{"model":"test-model","max_tokens":64,"messages":[{"role":"user","content":"pad"#;
    let suffix = r#""}]}"#;
    let body = format!(
        "{prefix}{}{suffix}",
        " ".repeat(len - prefix.len() - suffix.len())
    );
    assert_eq!(body.len(), len);
    serde_json::from_str::<Value>(&body).expect("the padded body is JSON");
    body.into_bytes()
}

/// Assert that the provider received `case` exactly once, with `value` in
/// neither its raw nor its decoded bytes, a shield token in its place, and a
/// framing consistent with the body: no coding the bytes do not carry, and a
/// `Content-Length` (when present) equal to the body's length.
fn assert_masked(provider: &Provider, case: &str, value: &str) {
    let received = provider.of_case(case);
    assert_eq!(
        received.len(),
        1,
        "{case}: the provider received the one request"
    );
    let sent = &received[0];
    assert!(
        !contains(&sent.raw_body, value),
        "{case}: the value reached the provider raw"
    );
    let decoded = sent.decoded_body().unwrap_or_else(|| {
        panic!(
            "{case}: the body the provider received does not decode with the \
             Content-Encoding it was sent ({:?})",
            sent.header("content-encoding")
        )
    });
    assert!(
        !contains(&decoded, value),
        "{case}: the value reached the provider coded"
    );
    assert!(
        contains(&decoded, "[AH_TKN_"),
        "{case}: the provider received a token in the value's place: {}",
        String::from_utf8_lossy(&decoded)
    );
    serde_json::from_slice::<Value>(&decoded)
        .unwrap_or_else(|e| panic!("{case}: the provider received JSON: {e}"));
    if let Some(length) = sent.header("content-length") {
        assert_eq!(
            length.parse::<usize>().ok(),
            Some(sent.raw_body.len()),
            "{case}: Content-Length matches the body"
        );
    } else {
        assert!(
            sent.header("transfer-encoding").is_some_and(|v| v.contains("chunked")),
            "{case}: the body is framed by Content-Length or chunked"
        );
    }
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// A declared secret inside a `zstd` body (Copilot CLI's interactive
/// requests) reaches the provider tokenized, over HTTP/1.1 and HTTP/2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_in_a_zstd_body_reaches_the_provider_masked() {
    let session = Session::start(Some(secret_runtime("on"))).await;
    let plaintext = messages_body(&format!("connect with {SECRET} please"));
    let coded = zstd_encode(&plaintext);
    // Vacuity guard: the secret is in the plaintext, and not literally in
    // the frame, so a scan of the coded bytes cannot see it.
    assert!(contains(&plaintext, SECRET) && !contains(&coded, SECRET));
    for transport in [Transport::Http1, Transport::Http2] {
        let case = format!("zstd-{transport:?}");
        let status = session.send(transport, &case, Some("zstd"), coded.clone()).await;
        assert_eq!(status, 200, "{case}: the agent got the provider's answer");
        assert_masked(&session.provider, &case, SECRET);
    }
}

/// The same for every other coding the proxy reads, and a stacked list, over
/// both transports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_is_masked_in_every_coding_the_proxy_reads() {
    let session = Session::start(Some(secret_runtime("on"))).await;
    let plaintext = messages_body(&format!("the password is {SECRET}"));
    for codings in [
        "br",
        "gzip",
        "x-gzip",
        "deflate",
        "gzip, zstd",
        "deflate, br",
    ] {
        let coded = encode_with(codings, &plaintext);
        assert!(!contains(&coded, SECRET), "{codings}: the secret is coded");
        assert_eq!(
            decode_with(codings, &coded).as_deref(),
            Some(plaintext.as_slice())
        );
        for transport in [Transport::Http1, Transport::Http2] {
            let case = format!("{codings}-{transport:?}");
            let status = session.send(transport, &case, Some(codings), coded.clone()).await;
            assert_eq!(status, 200, "{case}: the agent got the provider's answer");
            assert_masked(&session.provider, &case, SECRET);
        }
    }
}

/// A department pattern hit (an IBAN) inside a `zstd` body is tokenized too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pattern_hit_in_a_zstd_body_is_masked() {
    let session = Session::start(Some(runtime_for(ShieldingLaunch {
        department_patterns: vec![ShieldPattern::Iban],
        ..Default::default()
    })))
    .await;
    let plaintext = messages_body(&format!("pay to IBAN {IBAN} today"));
    let coded = zstd_encode(&plaintext);
    assert!(contains(&plaintext, IBAN) && !contains(&coded, IBAN));
    for transport in [Transport::Http1, Transport::Http2] {
        let case = format!("iban-zstd-{transport:?}");
        let status = session.send(transport, &case, Some("zstd"), coded.clone()).await;
        assert_eq!(status, 200, "{case}: the agent got the provider's answer");
        assert_masked(&session.provider, &case, IBAN);
    }
}

/// Send `body` as `coding` and assert the proxy refused it without relaying
/// it; a readable `zstd` control on the same session reaches the provider
/// (vacuity guard: the route works and the refusal is the coding's).
async fn assert_refused(
    session: &Session,
    transport: Transport,
    case: &str,
    coding: &str,
    body: Vec<u8>,
) {
    let status = session.send(transport, case, Some(coding), body).await;
    assert_eq!(status, 400, "{case}: the agent was refused");
    assert!(
        session.provider.of_case(case).is_empty(),
        "{case}: the provider received nothing"
    );
    let control = format!("{case}-control");
    let status = session
        .send(
            transport,
            &control,
            Some("zstd"),
            zstd_encode(&messages_body("hello")),
        )
        .await;
    assert_eq!(status, 200, "{control}: a readable body is forwarded");
    assert_eq!(
        session.provider.of_case(&control).len(),
        1,
        "{control}: relayed"
    );
}

/// While shielding is active, a body declaring a coding the proxy does not
/// read is refused in `on` mode as in `strict`, whatever its bytes look
/// like: here they are the JSON plaintext with the secret, which a scan of
/// the bytes as sent would read and forward.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_coding_is_refused_and_never_relayed() {
    for mode in ["on", "strict"] {
        let session = Session::start(Some(secret_runtime(mode))).await;
        for transport in [Transport::Http1, Transport::Http2] {
            for coding in ["compress", "x-custom", "gzip, x-custom"] {
                let case = format!("{mode}-{coding}-{transport:?}");
                let body = messages_body("nothing secret here");
                assert_refused(&session, transport, &case, coding, body).await;
            }
        }
    }
}

/// A corrupt `zstd` stream (the magic number, then garbage) and a truncated
/// one are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_corrupt_zstd_stream_is_refused() {
    let session = Session::start(Some(secret_runtime("on"))).await;
    let full = zstd_encode(&messages_body(&format!("token {SECRET}")));
    let mut garbage = vec![0x28, 0xB5, 0x2F, 0xFD];
    garbage.extend_from_slice(b"\x00\x01this is not a zstd frame at all");
    for (label, body) in [
        ("garbage", garbage),
        ("truncated", full[..full.len() / 2].to_vec()),
    ] {
        for transport in [Transport::Http1, Transport::Http2] {
            let case = format!("corrupt-{label}-{transport:?}");
            assert_refused(&session, transport, &case, "zstd", body.clone()).await;
        }
    }
}

/// A small `zstd` frame decoding to one byte more than the proxy's body bound
/// is refused; one decoding to exactly the bound is scanned and forwarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_decompression_bomb_is_refused_and_a_body_at_the_bound_is_forwarded() {
    let session = Session::start(Some(secret_runtime("on"))).await;
    let over = zstd_encode(&messages_body_of_len(BODY_LIMIT + 1));
    assert!(
        over.len() < 64 * 1024,
        "the bomb is small on the wire: {}",
        over.len()
    );
    assert_refused(&session, Transport::Http1, "bomb", "zstd", over).await;

    let at_plain = messages_body_of_len(BODY_LIMIT);
    let at = zstd_encode(&at_plain);
    let status = session.send(Transport::Http1, "at-bound", Some("zstd"), at.clone()).await;
    assert_eq!(
        status, 200,
        "a body decoding to exactly the bound is forwarded"
    );
    let received = session.provider.of_case("at-bound");
    assert_eq!(
        received.len(),
        1,
        "the body at the bound reached the provider"
    );
    assert_eq!(
        received[0].raw_body, at,
        "unchanged, it is forwarded as sent"
    );
}

/// A coded body the shield does not change is forwarded byte-identical,
/// with its own `Content-Encoding`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_coded_body_is_forwarded_as_sent() {
    let session = Session::start(Some(secret_runtime("on"))).await;
    for codings in ["zstd", "br", "gzip, zstd"] {
        let coded = encode_with(codings, &messages_body("nothing secret here"));
        for transport in [Transport::Http1, Transport::Http2] {
            let case = format!("unchanged-{codings}-{transport:?}");
            let status = session.send(transport, &case, Some(codings), coded.clone()).await;
            assert_eq!(status, 200, "{case}: forwarded");
            let received = session.provider.of_case(&case);
            assert_eq!(
                received.len(),
                1,
                "{case}: the provider received the request"
            );
            assert_eq!(received[0].raw_body, coded, "{case}: byte-identical");
            assert_eq!(
                received[0].header("content-encoding"),
                Some(codings),
                "{case}: with its own Content-Encoding"
            );
        }
    }
}

/// Without shielding, the capture records a `zstd` request decoded: its body
/// in `requests.jsonl` and its model in the semantic `LlmApiCall` event. A
/// body that does not decode is forwarded as sent (capture alone blocks
/// nothing) and recorded with no body and its coding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_capture_records_a_zstd_request_decoded() {
    let mut session = Session::start(None).await;
    let plaintext = messages_body("record me");
    let coded = zstd_encode(&plaintext);
    let status = session
        .send(
            Transport::Http2,
            "capture-zstd",
            Some("zstd"),
            coded.clone(),
        )
        .await;
    assert_eq!(status, 200);
    let received = session.provider.of_case("capture-zstd");
    assert_eq!(received.len(), 1, "the provider received the request");
    assert_eq!(
        received[0].raw_body, coded,
        "capture alone forwards the body as sent"
    );
    let records = session.request_records(1).await;
    let expected: Value = serde_json::from_slice(&plaintext).unwrap();
    assert_eq!(
        records[0]["body"], expected,
        "requests.jsonl holds the decoded body"
    );
    assert_eq!(
        session.next_llm_call_model().await,
        "test-model",
        "the event read the body"
    );

    let corrupt = b"\x28\xB5\x2F\xFDnot a frame".to_vec();
    let status = session
        .send(
            Transport::Http1,
            "capture-corrupt",
            Some("zstd"),
            corrupt.clone(),
        )
        .await;
    assert_eq!(status, 200, "capture alone blocks nothing");
    let received = session.provider.of_case("capture-corrupt");
    assert_eq!(received.len(), 1, "the undecodable body was forwarded");
    assert_eq!(received[0].raw_body, corrupt, "as sent");
    let records = session.request_records(2).await;
    assert_eq!(
        records[1]["body"],
        Value::Null,
        "an undecodable body is recorded empty"
    );
    assert_eq!(
        records[1]["content_encoding"],
        json!("zstd"),
        "with the coding it declared: {}",
        records[1]
    );
}
