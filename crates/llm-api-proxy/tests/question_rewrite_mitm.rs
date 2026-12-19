// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end coverage of the asynchronous question rewrite through the real
//! TLS MITM (M2 of
//! `milestones/2026-12-16-Active-Proxy-Async-Question-Rewrite.milestones.org`,
//! `specs/Active-Proxy.md` § "Asynchronous question rewrite").
//!
//! A mock provider streams a question tool call; the agent side reads the
//! response through the MITM (HTTP/1.1 and HTTP/2), takes the shell call it
//! was delivered, and runs it with `/bin/sh -c` exactly as a harness would.
//! The command is a mock `target-cmd` that records the payload it decoded and
//! prints the asynchronous receipt; that receipt is the tool result the model
//! would read. [`round_trip`] is the single checker, and the negative
//! controls (rewrite off, no shell tool, a tampered command) are shown to
//! fail it.
//!
//! Each test writes its full log to `<tempdir>/test.log`; on failure the
//! assertion message names that path.

use std::{collections::HashMap, io::Write as _, net::SocketAddr, path::Path, sync::Arc};

use ah_config_types::active_proxy::RewriteSyncQuestionsConfig;
use ah_process_output::ReliableOutput as _;
use bytes::Bytes;
use llm_api_proxy::{
    mitm::{
        GeneratedCa, MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, issue_server_certificate,
        write_ca_to_dir,
    },
    question_rewrite::{LEDGER_FILE_NAME, QuestionRewriter},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Duration, timeout},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    },
};

const HOST: &str = "api.test.local";
const QUESTION: &str =
    "Deploy now? 'quotes' \"double\" `backticks` $(touch PWNED) ; rm -rf ~ \n☃ Ωμέγα 🚀";
const RECEIPT_ID: &str = "q-20261216-0001";

/// Per-test scratch: temp dir, log, and the mock target command.
struct Harness {
    dir: TempDir,
    log: std::fs::File,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = std::fs::File::create(dir.path().join("test.log")).expect("log");
        let stub = dir.path().join("mock-fleet-ask");
        // The mock `target-cmd` (the R81 contract): `submit-from-tool --tool
        // <name>`, then either `--payload-file <path> --unlink` or the payload
        // on stdin. It records the payload in `payload.json` and prints the
        // asynchronous receipt.
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nset -eu\nout=\"$(dirname \"$0\")\"\n[ \"$1\" = submit-from-tool ] || exit 64\n\
                 [ \"$2\" = --tool ] || exit 65\nprintf '%s\\n' \"$3\" > \"$out/tool.txt\"\n\
                 if [ \"${{4:-}}\" = --payload-file ]; then\n  [ \"$6\" = --unlink ] || exit 67\n  cat \"$5\" > \"$out/payload.json\"\n  rm -f \"$5\"\n\
                 else\n  [ $# -eq 3 ] || exit 66\n  cat | head -c -1 > \"$out/payload.json\"\nfi\n\
                 echo \"Question {RECEIPT_ID} was submitted and will be answered asynchronously (status: pending).\"\n\
                 echo \"Check it: fleet-ask status {RECEIPT_ID}; wait for it: fleet-ask wait {RECEIPT_ID}\"\n"
            ),
        )
        .expect("write stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        Self { dir, log }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn log(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", line.as_ref());
    }

    fn log_path(&self) -> String {
        self.path().join("test.log").display().to_string()
    }

    /// A rewriter whose payload files go to this harness's directory.
    /// `agent_host` picks the `auto` mode: files on the agent's host, else a
    /// here-document.
    fn rewriter(&self, target_cmd: Option<&str>, agent_host: bool) -> Arc<QuestionRewriter> {
        let stub = self.path().join("mock-fleet-ask");
        let config = RewriteSyncQuestionsConfig {
            enabled: Some(true),
            target_cmd: Some(
                target_cmd
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{} submit-from-tool", stub.display())),
            ),
            payload_dir: Some(self.path().display().to_string()),
            ..Default::default()
        }
        .resolve()
        .expect("valid config")
        .expect("enabled");
        Arc::new(QuestionRewriter::new(
            config,
            self.path().join(LEDGER_FILE_NAME),
            agent_host,
        ))
    }
}

/// A mock provider over HTTPS that answers every request with `body`.
async fn start_provider(ca: &GeneratedCa, content_type: &'static str, body: Vec<u8>) -> SocketAddr {
    let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["localhost".to_string()])
        .expect("leaf");
    let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der.clone()),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("tls");
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let body = body.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                read_request(&mut stream).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
                // Provider chunks cut at awkward places (mid-event, mid-UTF-8).
                for piece in body.chunks(37) {
                    let _ = stream.write_all(format!("{:x}\r\n", piece.len()).as_bytes()).await;
                    let _ = stream.write_all(piece).await;
                    let _ = stream.write_all(b"\r\n").await;
                    let _ = stream.flush().await;
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

async fn read_request<S: AsyncReadExt + Unpin>(stream: &mut S) {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            if buf.len() >= end + 4 + length {
                return;
            }
        }
    }
}

/// A MITM routing [`HOST`] to the provider, with `rewriter` when given.
async fn start_mitm(
    harness: &Harness,
    provider: SocketAddr,
    provider_ca: &GeneratedCa,
    rewriter: Option<Arc<QuestionRewriter>>,
) -> (SocketAddr, GeneratedCa) {
    let mitm_ca = generate_ca("question-rewrite-test-ca").expect("ca");
    let ca_dir = harness.path().join(format!("ca-{}", provider.port()));
    std::fs::create_dir_all(&ca_dir).expect("ca dir");
    let (cert, key) = write_ca_to_dir(&mitm_ca, &ca_dir).expect("write ca");
    let upstream_ca = ca_dir.join("upstream-ca.pem");
    std::fs::write(&upstream_ca, provider_ca.cert_pem.as_bytes()).expect("upstream ca");
    let proxy = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        ca_cert_path: cert,
        ca_key_path: key,
        routes: HashMap::from([(
            HOST.to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", provider.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca),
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
    .expect("bind mitm");
    let proxy = match rewriter {
        Some(rewriter) => proxy.with_question_rewriter(rewriter),
        None => proxy,
    };
    let addr = proxy.local_addr().expect("mitm addr");
    tokio::spawn(proxy.run());
    (addr, mitm_ca)
}

fn tls_client(ca: &GeneratedCa, alpn: &[u8]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca.cert_der.clone())).expect("root");
    let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![alpn.to_vec()];
    TlsConnector::from(Arc::new(config))
}

/// POST `body` to `path` over HTTP/1.1 and return the de-chunked response body.
async fn post_http11(mitm: SocketAddr, ca: &GeneratedCa, path: &str, body: &Value) -> Vec<u8> {
    let tcp = TcpStream::connect(mitm).await.expect("connect");
    let mut tls = tls_client(ca, b"http/1.1")
        .connect(ServerName::try_from(HOST.to_string()).expect("name"), tcp)
        .await
        .expect("tls");
    let body = body.to_string();
    tls.write_all(
        format!(
            "POST {path} HTTP/1.1\r\nhost: {HOST}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .expect("write");
    let mut raw = Vec::new();
    timeout(Duration::from_secs(20), tls.read_to_end(&mut raw))
        .await
        .expect("timely")
        .ok();
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head") + 4;
    dechunk(&raw[end..])
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(line_end) = raw.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(std::str::from_utf8(&raw[..line_end]).unwrap().trim(), 16)
            .unwrap();
        if size == 0 {
            break;
        }
        out.extend_from_slice(&raw[line_end + 2..line_end + 2 + size]);
        raw = &raw[line_end + 2 + size + 2..];
    }
    out
}

/// POST `body` to `path` over HTTP/2 and return the response body.
async fn post_h2(mitm: SocketAddr, ca: &GeneratedCa, path: &str, body: &Value) -> Vec<u8> {
    let tcp = TcpStream::connect(mitm).await.expect("connect");
    let tls = tls_client(ca, b"h2")
        .connect(ServerName::try_from(HOST.to_string()).expect("name"), tcp)
        .await
        .expect("tls");
    let (mut client, connection) = h2::client::handshake(tls).await.expect("h2");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{HOST}{path}"))
        .header("content-type", "application/json")
        .body(())
        .expect("request");
    let (response, mut send) = client.send_request(request, false).expect("send");
    send.send_data(Bytes::from(body.to_string()), true).expect("data");
    let response = timeout(Duration::from_secs(20), response)
        .await
        .expect("timely")
        .expect("response");
    let mut stream = response.into_body();
    let mut out = Vec::new();
    while let Some(chunk) = timeout(Duration::from_secs(20), stream.data()).await.expect("timely") {
        let chunk = chunk.expect("chunk");
        let _ = stream.flow_control().release_capacity(chunk.len());
        out.extend_from_slice(&chunk);
    }
    out
}

fn sse(events: &[(&str, Value)]) -> Vec<u8> {
    events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect::<String>()
        .into_bytes()
}

fn data_events(body: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(body)
        .split("\n\n")
        .filter_map(|e| {
            e.lines()
                .find_map(|l| l.strip_prefix("data: "))
                .and_then(|d| serde_json::from_str(d).ok())
        })
        .collect()
}

fn ask_payload() -> String {
    json!({"questions": [{"question": QUESTION, "header": "Deploy", "multiSelect": false,
        "options": [{"label": "yes", "description": "it's fine"}, {"label": "no", "description": "$(no)"}]}]})
    .to_string()
}

/// Claude Code's request: `AskUserQuestion` and `Bash` declared (or not).
fn claude_request(with_bash: bool) -> Value {
    let mut tools = vec![json!({"name": "AskUserQuestion", "input_schema": {"type": "object"}})];
    if with_bash {
        tools.push(json!({"name": "Bash", "input_schema": {"type": "object",
            "properties": {"command": {"type": "string"}, "description": {"type": "string"}},
            "required": ["command"]}}));
    }
    json!({"model": "claude-test", "stream": true, "max_tokens": 64, "messages": [{"role": "user", "content": "go"}], "tools": tools})
}

/// The Anthropic SSE a provider sends: text, then `AskUserQuestion`.
fn anthropic_response(payload: &str) -> Vec<u8> {
    let mid = payload.char_indices().nth(payload.chars().count() / 2).map(|(i, _)| i).unwrap();
    sse(&[
        (
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "content": [], "model": "claude-test", "usage": {"input_tokens": 1, "output_tokens": 1}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "I need a decision."}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_e2e", "name": "AskUserQuestion", "input": {}}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": &payload[..mid]}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": &payload[mid..]}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 1}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 9}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ])
}

/// The agent side of the round trip: find the delivered shell call, run it as
/// a harness does, and check what the target command received and printed.
/// `Err` names the first thing that does not hold.
fn round_trip(
    harness: &mut Harness,
    delivered: &[Value],
    expected_payload: &str,
) -> Result<String, String> {
    let (tool, command) = delivered
        .iter()
        .find_map(|e| {
            let block = e.get("content_block")?;
            (e["type"] == "content_block_start" && block["type"] == "tool_use").then(|| {
                (
                    block["name"].as_str().unwrap_or_default().to_string(),
                    e["index"].clone(),
                )
            })
        })
        .map(|(name, index)| {
            let input: String = delivered
                .iter()
                .filter(|e| e["type"] == "content_block_delta" && e["index"] == index)
                .filter_map(|e| e["delta"]["partial_json"].as_str())
                .collect();
            (name, input)
        })
        .ok_or("no tool_use block was delivered")?;
    if tool != "Bash" {
        return Err(format!("the delivered tool is {tool}, not Bash"));
    }
    let input: Value =
        serde_json::from_str(&command).map_err(|e| format!("input is not JSON: {e}"))?;
    let command = input["command"].as_str().ok_or("Bash call has no command")?.to_string();
    harness.log(format!("delivered command: {command}"));
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&command)
        .current_dir(harness.path())
        .reliable_output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    harness.log(format!(
        "status {:?}\nstdout {stdout}\nstderr {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    if !output.status.success() {
        return Err(format!("the target command failed: {:?}", output.status));
    }
    if harness.path().join("PWNED").exists() {
        return Err("question text reached the shell".into());
    }
    let received = std::fs::read(harness.path().join("payload.json"))
        .map_err(|e| format!("the target recorded no payload: {e}"))?;
    if received != expected_payload.as_bytes() {
        return Err("the payload the target received differs from the model's arguments".into());
    }
    let tool_seen = std::fs::read_to_string(harness.path().join("tool.txt")).unwrap_or_default();
    if tool_seen.trim() != "AskUserQuestion" {
        return Err(format!("the target was told the tool is {tool_seen:?}"));
    }
    let leftover = std::fs::read_dir(harness.path())
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with("ah-syncq-"));
    if leftover {
        return Err("the payload file was not unlinked".into());
    }
    if !stdout.contains(RECEIPT_ID) || !stdout.contains("asynchronously") {
        return Err("the receipt does not name the question and its async status".into());
    }
    Ok(stdout)
}

/// The command of the delivered Bash call.
fn start_command(events: &[Value]) -> String {
    let input: String = events
        .iter()
        .filter(|e| e["type"] == "content_block_delta" && e["index"] == 1)
        .filter_map(|e| e["delta"]["partial_json"].as_str())
        .collect();
    serde_json::from_str::<Value>(&input).expect("input")["command"]
        .as_str()
        .expect("command")
        .to_string()
}

fn ledger(harness: &Harness) -> Vec<Value> {
    std::fs::read_to_string(harness.path().join(LEDGER_FILE_NAME))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("ledger line"))
        .collect()
}

#[tokio::test]
async fn claude_ask_user_question_round_trips_through_the_mitm_over_http11_and_h2() {
    let mut harness = Harness::new();
    let payload = ask_payload();
    let provider_ca = generate_ca("provider-ca").expect("ca");
    let provider = start_provider(
        &provider_ca,
        "text/event-stream",
        anthropic_response(&payload),
    )
    .await;
    for agent_host in [false, true] {
        let (mitm, mitm_ca) = start_mitm(
            &harness,
            provider,
            &provider_ca,
            Some(harness.rewriter(None, agent_host)),
        )
        .await;
        for transport in ["http/1.1", "h2"] {
            let body = match transport {
                "h2" => post_h2(mitm, &mitm_ca, "/v1/messages", &claude_request(true)).await,
                _ => post_http11(mitm, &mitm_ca, "/v1/messages", &claude_request(true)).await,
            };
            harness.log(format!(
                "[{transport}] delivered:\n{}",
                String::from_utf8_lossy(&body)
            ));
            let events = data_events(&body);
            let receipt = round_trip(&mut harness, &events, &payload)
                .unwrap_or_else(|e| panic!("[{transport}] {e}; log: {}", harness.log_path()));
            assert!(receipt.contains("fleet-ask status q-"), "{receipt}");
            // The provider's text and stop reason reach the agent unchanged.
            assert_eq!(events[2]["delta"]["text"], "I need a decision.");
            assert_eq!(events[8]["delta"]["stop_reason"], "tool_use");
            let start = events
                .iter()
                .find(|e| e["index"] == 1 && e["type"] == "content_block_start")
                .unwrap();
            assert_eq!(
                start["content_block"]["id"], "toolu_e2e",
                "the tool_use id is kept"
            );
            let command = start_command(&events);
            if agent_host {
                // Only a short path is left in the conversation history.
                assert!(
                    command.contains("--payload-file") && !command.contains("Deploy now"),
                    "{command}"
                );
            } else {
                assert!(
                    command.contains("<<'AHQ_") && !command.contains("--payload-file"),
                    "{command}"
                );
            }
            std::fs::remove_file(harness.path().join("payload.json")).ok();
        }
    }
    let ledger = ledger(&harness);
    assert_eq!(
        ledger.len(),
        4,
        "one record per response; log: {}",
        harness.log_path()
    );
    assert!(
        ledger
            .iter()
            .all(|r| r["decision"] == "rewritten" && r["call_id"] == "toolu_e2e")
    );
    assert_eq!(
        ledger.iter().filter(|r| r["payload_mode"] == "file").count(),
        2
    );
}

#[tokio::test]
async fn rewrite_off_or_no_shell_tool_delivers_the_question_untouched() {
    let mut harness = Harness::new();
    let payload = ask_payload();
    let provider_body = anthropic_response(&payload);
    let provider_ca = generate_ca("provider-ca").expect("ca");
    let provider = start_provider(&provider_ca, "text/event-stream", provider_body.clone()).await;

    // Negative control 1: the rewrite is off (the default).
    let (off, off_ca) = start_mitm(&harness, provider, &provider_ca, None).await;
    let delivered = post_http11(off, &off_ca, "/v1/messages", &claude_request(true)).await;
    assert_eq!(
        delivered,
        provider_body,
        "off: byte-identical; log: {}",
        harness.log_path()
    );
    let error = round_trip(&mut harness, &data_events(&delivered), &payload).unwrap_err();
    assert!(error.contains("not Bash"), "{error}");

    // Negative control 2: on, but the agent declared no shell tool.
    let (on, on_ca) = start_mitm(
        &harness,
        provider,
        &provider_ca,
        Some(harness.rewriter(None, false)),
    )
    .await;
    let delivered = post_h2(on, &on_ca, "/v1/messages", &claude_request(false)).await;
    assert_eq!(
        delivered,
        provider_body,
        "no shell tool: byte-identical; log: {}",
        harness.log_path()
    );
    assert!(round_trip(&mut harness, &data_events(&delivered), &payload).is_err());
    let ledger = ledger(&harness);
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["decision"], "passthrough");
    assert_eq!(ledger[0]["reason"], "no_shell_tool");
}

#[tokio::test]
async fn a_changed_target_command_fails_the_round_trip() {
    // Falsifying mutation: the same pipeline with the target command pointed
    // elsewhere (here `true`, which accepts and prints nothing) must fail the
    // checker that passes above.
    let mut harness = Harness::new();
    let payload = ask_payload();
    let provider_ca = generate_ca("provider-ca").expect("ca");
    let provider = start_provider(
        &provider_ca,
        "text/event-stream",
        anthropic_response(&payload),
    )
    .await;
    let (mitm, mitm_ca) = start_mitm(
        &harness,
        provider,
        &provider_ca,
        Some(harness.rewriter(Some("true"), false)),
    )
    .await;
    let delivered = post_http11(mitm, &mitm_ca, "/v1/messages", &claude_request(true)).await;
    let events = data_events(&delivered);
    let error = round_trip(&mut harness, &events, &payload).unwrap_err();
    assert!(
        error.contains("payload"),
        "{error}; log: {}",
        harness.log_path()
    );

    // And tampering with the delivered base64 is caught too.
    let tampered: Vec<Value> = events
        .into_iter()
        .map(|mut e| {
            if let Some(fragment) = e.pointer_mut("/delta/partial_json") {
                let text = fragment
                    .as_str()
                    .unwrap_or_default()
                    .replace("submit-from-tool", "submit-from-tool-x");
                *fragment = Value::from(text);
            }
            e
        })
        .collect();
    assert!(round_trip(&mut harness, &tampered, &payload).is_err());
}

#[tokio::test]
async fn codex_responses_request_user_input_becomes_exec_command_over_h2() {
    let mut harness = Harness::new();
    let payload = json!({"questions": [{"id": "q", "header": "Pick", "question": QUESTION, "options": [{"label": "A", "description": "a"}]}]}).to_string();
    let item = |args: &str| json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "request_user_input", "arguments": args, "status": "completed"});
    let provider_body = sse(&[
        (
            "response.created",
            json!({"type": "response.created", "sequence_number": 0, "response": {"id": "r", "output": []}}),
        ),
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added", "sequence_number": 1, "output_index": 0, "item": item("")}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({"type": "response.function_call_arguments.delta", "sequence_number": 2, "item_id": "fc_1", "output_index": 0, "delta": payload}),
        ),
        (
            "response.function_call_arguments.done",
            json!({"type": "response.function_call_arguments.done", "sequence_number": 3, "item_id": "fc_1", "output_index": 0, "arguments": payload}),
        ),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done", "sequence_number": 4, "output_index": 0, "item": item(&payload)}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "sequence_number": 5, "response": {"id": "r", "output": [item(&payload)]}}),
        ),
    ]);
    let provider_ca = generate_ca("provider-ca").expect("ca");
    let provider = start_provider(&provider_ca, "text/event-stream", provider_body).await;
    let (mitm, mitm_ca) = start_mitm(
        &harness,
        provider,
        &provider_ca,
        Some(harness.rewriter(None, false)),
    )
    .await;
    let request = json!({"model": "gpt-test", "stream": true, "input": [], "tools": [
        {"type": "function", "name": "request_user_input", "parameters": {"type": "object"}},
        {"type": "function", "name": "exec_command", "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}, "workdir": {"type": "string"}}, "required": ["cmd"]}}
    ]});
    let delivered = post_h2(mitm, &mitm_ca, "/v1/responses", &request).await;
    harness.log(String::from_utf8_lossy(&delivered));
    let events = data_events(&delivered);
    let completed = &events[5]["response"]["output"][0];
    assert_eq!(
        completed["name"],
        "exec_command",
        "log: {}",
        harness.log_path()
    );
    assert_eq!(completed["call_id"], "call_1");
    let args: Value = serde_json::from_str(completed["arguments"].as_str().unwrap()).unwrap();
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(args["cmd"].as_str().unwrap())
        .current_dir(harness.path())
        .reliable_output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains(RECEIPT_ID));
    assert_eq!(
        std::fs::read(harness.path().join("payload.json")).unwrap(),
        payload.as_bytes()
    );
    // A here-document carries the JSON as written (no inflated encoding).
    assert!(args["cmd"].as_str().unwrap().contains(&payload));
}
