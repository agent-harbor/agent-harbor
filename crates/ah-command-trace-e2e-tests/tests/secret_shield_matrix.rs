// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end Outbound Secret Shielding matrix (M6).
//!
//! This mirrors the transparent request-capture matrix
//! (`transparent_capture_ahr.rs`) exactly — the same real `ah agent record`
//! recorder + `llm-api-proxy raw-tls-mitm-launch` + command-trace connect
//! redirection + provider-shaped LOCAL TLS upstream + local custom backend —
//! but with secret shielding ACTIVE. There are NO live-provider calls: every
//! endpoint is a loopback TLS/TCP server the test controls.
//!
//! Shielding is driven through the REAL proxy activation path: the
//! `--secret-shield-mode` / `--shield-secret` / `--shield-patterns` flags are
//! passed to the production `raw-tls-mitm-launch` subcommand (the same flags
//! `secret_shielding_launch_args()` threads from the recorder session env), so
//! the matrix exercises the live M1 request tokenizer + M3 backstop + M2/M5
//! response rehydrator — not a manually-constructed transform.
//!
//! For each of the six agent shapes (Claude / Codex / Cursor / Gemini /
//! OpenCode / Grok) the matrix asserts:
//!
//! 1. `e2e_secret_shield_matrix_no_secret_upstream` — a KNOWN secret placed in
//!    the request context never reaches the (local, provider-shaped) backend
//!    that stands in for the upstream provider: the backend-captured request
//!    body contains only the `[AH_TKN_…]` placeholder, never the raw secret or
//!    a fragment of it.
//! 2. `e2e_secret_shield_matrix_agent_sees_real_value` — the backend echoes the
//!    placeholder back (in a non-streaming body AND a streaming SSE body); the
//!    proxy rehydrates it so the agent-facing response carries the REAL secret
//!    value, proving the round trip including streaming.
//! 3. `e2e_secret_shield_matrix_pattern_backstop` — an UNDECLARED secret-shaped
//!    value in the request context is caught by the pattern/entropy backstop
//!    (tokenized; absent from the backend-captured body).
//!
//! Gating mirrors the sibling matrix exactly: the only skip is the
//! platform gate (`macos`/`linux`), because the test depends on the
//! command-trace shim's POSIX-only `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`
//! connect redirection (see `transparent_capture_ahr.rs` for the full
//! rationale). All six shapes run on every supported platform via the
//! `https_origin_client` helper; there is no per-agent-binary gating because the
//! sibling matrix installs no agent binaries either.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Output,
    sync::Arc,
    time::Duration,
};

use tempfile::tempdir;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};

use llm_api_proxy::mitm::{
    GeneratedCa, GeneratedServerCertificate, generate_ca, issue_server_certificate,
};

// Each named test iterates the full agent-shape matrix, and the three tests run
// concurrently under nextest — so several recorder + proxy + shim process trees
// are live at once. The host can be heavily loaded, so this per-case ceiling is
// generous (the sibling single-test matrix uses 45s; here many cases overlap).
const RECORD_TIMEOUT: Duration = Duration::from_secs(120);
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(10);
const LOOPBACK_UPSTREAM_HOST: &str = "127.0.0.1";

/// A declared known secret value whose raw form must NEVER reach the backend.
/// High-entropy, mixed alnum, well above the min-length floor so the
/// known-value tokenizer accepts it.
const KNOWN_SECRET: &str = "ah-shield-known-C9f2K7pQ4xZ1mB8nL5tR3wDsecret";
/// A distinctive fragment of the known secret. Asserting the fragment is absent
/// rules out partial leaks (e.g. a half-tokenized body).
const KNOWN_SECRET_FRAGMENT: &str = "C9f2K7pQ4xZ1mB8nL5tR3wD";
/// An UNDECLARED secret-shaped value (GitHub-PAT signature) the pattern backstop
/// must detect and tokenize even though it was never declared as a known value.
const UNDECLARED_SECRET: &str = "ghp_AH6shieldUNDECLARED0a1b2c3d4e5f6g7h8i9";

#[derive(Clone, Copy, Debug)]
struct ShieldCase {
    agent: &'static str,
    origin_host: &'static str,
    request_path: &'static str,
}

const SHIELD_CASES: &[ShieldCase] = &[
    ShieldCase {
        agent: "claude",
        origin_host: "api.anthropic.com",
        request_path: "/v1/messages",
    },
    ShieldCase {
        agent: "codex",
        origin_host: "api.openai.com",
        request_path: "/v1/responses",
    },
    ShieldCase {
        agent: "cursor",
        origin_host: "api2.cursor.sh",
        request_path: "/aiserver.v1.AiService/StreamChat",
    },
    ShieldCase {
        agent: "gemini",
        origin_host: "generativelanguage.googleapis.com",
        request_path: "/v1beta/models/gemini-2.5-flash:generateContent",
    },
    ShieldCase {
        agent: "opencode",
        origin_host: "api.openai.com",
        request_path: "/v1/responses",
    },
    ShieldCase {
        agent: "grok",
        origin_host: "cli-chat-proxy.grok.com",
        request_path: "/v1/responses",
    },
    ShieldCase {
        agent: "agy",
        origin_host: "cloudcode-pa.googleapis.com",
        request_path: "/v1internal:streamGenerateContent",
    },
];

/// How the local backend frames the response it echoes back to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponseMode {
    /// One content-length-framed JSON body that echoes the request body.
    Echo,
    /// A chunked `text/event-stream` body that echoes the request body across
    /// several SSE frames, splitting any placeholder across chunk boundaries so
    /// the streaming rehydrator's carry-tail logic is exercised.
    EchoStreaming,
}

/// Which secrets are injected into the agent request context for a case.
#[derive(Clone, Copy, Debug)]
struct SecretInjection {
    /// The declared known secret value (always present).
    known: bool,
    /// The undeclared secret-shaped value for the backstop.
    undeclared: bool,
}

#[derive(Debug)]
struct ObservedRequest {
    head: String,
    body: Vec<u8>,
}

fn isolated_agent_harbor_dirs(root: &Path) -> (PathBuf, PathBuf) {
    let fake_home = root.join(".test-home");
    let ah_state = root.join(".test-ah-state");
    std::fs::create_dir_all(&fake_home).expect("create isolated test home");
    std::fs::create_dir_all(&ah_state).expect("create isolated AH_HOME");
    (fake_home, ah_state)
}

fn apply_isolated_agent_harbor_env(cmd: &mut Command, root: &Path) {
    let (fake_home, ah_state) = isolated_agent_harbor_dirs(root);
    cmd.env("_AH_TEST_HOME", fake_home).env("AH_HOME", ah_state);
}

// Genuinely platform-incompatible for the SAME reason as the sibling
// `transparent_request_capture_ahr_matrix_records_llm_requests` matrix: this
// test depends on the command-trace shim transparently redirecting the child's
// outbound TCP `connect(2)` to the local MITM proxy via the POSIX-only
// `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES` interposition. The Windows shim does
// not yet implement a Detours-based connect-redirection backend, so the matrix
// is gated to macOS/Linux exactly like its sibling. Re-enable on Windows once
// the Windows connect-redirection backend lands.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn e2e_secret_shield_matrix_no_secret_upstream() {
    let ctx = MatrixBinaries::resolve();
    for case in SHIELD_CASES {
        let outcome = run_shield_case(
            &ctx,
            *case,
            ResponseMode::Echo,
            SecretInjection {
                known: true,
                undeclared: false,
            },
        )
        .await;

        // The backend (provider-shaped upstream stand-in) received the shielded
        // request body: it carries the placeholder and NEVER the raw secret or
        // any fragment of it.
        let backend_body = String::from_utf8_lossy(&outcome.backend_request_body);
        assert!(
            backend_body.contains("[AH_TKN_"),
            "{}: backend request body should contain the shield placeholder: {backend_body}",
            case.agent
        );
        assert!(
            !backend_body.contains(KNOWN_SECRET),
            "{}: raw known secret reached the backend: {backend_body}",
            case.agent
        );
        assert!(
            !backend_body.contains(KNOWN_SECRET_FRAGMENT),
            "{}: a known-secret fragment reached the backend: {backend_body}",
            case.agent
        );
    }
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn e2e_secret_shield_matrix_agent_sees_real_value() {
    let ctx = MatrixBinaries::resolve();
    for case in SHIELD_CASES {
        // Cover BOTH a non-streaming body and a streaming SSE body so the
        // "streaming responses round-trip" requirement holds per shape.
        for mode in [ResponseMode::Echo, ResponseMode::EchoStreaming] {
            let outcome = run_shield_case(
                &ctx,
                *case,
                mode,
                SecretInjection {
                    known: true,
                    undeclared: false,
                },
            )
            .await;

            // The backend echoed the placeholder back; the proxy rehydrated it,
            // so the AGENT-facing response (the helper's printed stdout) carries
            // the REAL secret value and NOT the placeholder.
            assert!(
                outcome.agent_stdout.contains(KNOWN_SECRET),
                "{} ({mode:?}): agent did not receive the rehydrated real secret; stdout={}",
                case.agent,
                outcome.agent_stdout
            );
            assert!(
                !outcome.agent_stdout.contains("[AH_TKN_"),
                "{} ({mode:?}): placeholder leaked to the agent instead of being rehydrated; stdout={}",
                case.agent,
                outcome.agent_stdout
            );
            // And the secret still never reached the backend.
            let backend_body = String::from_utf8_lossy(&outcome.backend_request_body);
            assert!(
                !backend_body.contains(KNOWN_SECRET),
                "{} ({mode:?}): raw known secret reached the backend: {backend_body}",
                case.agent
            );
        }
    }
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn e2e_secret_shield_matrix_pattern_backstop() {
    let ctx = MatrixBinaries::resolve();
    for case in SHIELD_CASES {
        let outcome = run_shield_case(
            &ctx,
            *case,
            ResponseMode::Echo,
            SecretInjection {
                known: true,
                undeclared: true,
            },
        )
        .await;

        let backend_body = String::from_utf8_lossy(&outcome.backend_request_body);
        // The UNDECLARED secret-shaped value was caught by the backstop and
        // tokenized: it never reaches the backend.
        assert!(
            !backend_body.contains(UNDECLARED_SECRET),
            "{}: undeclared secret-shaped value reached the backend (backstop miss): {backend_body}",
            case.agent
        );
        // The body was tokenized (placeholders present) and the known secret is
        // still shielded too.
        assert!(
            backend_body.contains("[AH_TKN_"),
            "{}: backend request body should contain shield placeholders: {backend_body}",
            case.agent
        );
        assert!(
            !backend_body.contains(KNOWN_SECRET),
            "{}: raw known secret reached the backend: {backend_body}",
            case.agent
        );
    }
}

struct CaseOutcome {
    backend_request_body: Vec<u8>,
    agent_stdout: String,
}

struct MatrixBinaries {
    ah: PathBuf,
    proxy: PathBuf,
    helper: PathBuf,
    shim: PathBuf,
}

impl MatrixBinaries {
    fn resolve() -> Self {
        Self {
            ah: ah_path(),
            proxy: llm_api_proxy_path(),
            helper: https_origin_client_path(),
            shim: ah_command_trace_e2e_tests::find_shim_path(),
        }
    }
}

async fn run_shield_case(
    ctx: &MatrixBinaries,
    case: ShieldCase,
    response_mode: ResponseMode,
    injection: SecretInjection,
) -> CaseOutcome {
    let temp = tempdir().expect("tempdir");
    let tag = format!("{}-{:?}", case.agent, response_mode);
    let out_dir = temp.path().join(format!("mitm-{tag}"));
    let ahr_path = temp.path().join(format!("{tag}.ahr"));
    let socket_path = temp.path().join(format!("{tag}.sock"));
    let log_path = temp.path().join(format!("{tag}.log"));

    let upstream_ca = generate_ca(&format!("agent-harbor-{tag}-upstream-ca")).expect("generate ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &[LOOPBACK_UPSTREAM_HOST.to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join(format!("{tag}-upstream-ca.pem"));
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    // Origin sentinel: the loopback address the child helper dials. The
    // command-trace shim redirects this `connect(2)` to the MITM listener, so
    // the sentinel should normally never be reached. We bind it (like the
    // sibling matrix) to obtain a stable address to redirect away from.
    let origin_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin sentinel");
    let origin_addr = origin_listener.local_addr().expect("origin local addr");
    let origin_task = tokio::spawn(capture_origin_connect(origin_listener));

    // The provider-shaped non-LLM upstream the proxy relays the non-LLM probe to
    // (reached by the proxy via the route, not dialed directly by the child).
    let (upstream_addr, _upstream_rx) = start_upstream_https(
        upstream_ca,
        upstream_leaf,
        br#"{"ok":true,"source":"provider-upstream"}"#,
    )
    .await;

    // The custom backend stands in for the provider on INFERENCE requests: it
    // captures the (shielded) request body the proxy relays, and echoes that
    // body back so the proxy's response-path rehydration restores the real
    // secret for the agent.
    let (backend_addr, mut backend_rx) = start_echo_backend(response_mode).await;

    let route = format!(
        "{}=https://{}:{},backend=http://127.0.0.1:{}",
        case.origin_host,
        LOOPBACK_UPSTREAM_HOST,
        upstream_addr.port(),
        backend_addr.port()
    );

    let mut cmd = Command::new(&ctx.ah);
    cmd.arg("agent")
        .arg("record")
        .arg("--headless")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--notification-socket")
        .arg(&socket_path)
        .arg("--env")
        .arg("AH_HTTPS_ORIGIN_CLIENT_INITIAL_DELAY_MS=1000")
        .arg("--session-id")
        .arg(format!("secret-shield-{tag}"))
        .arg("--cols")
        .arg("120")
        .arg("--rows")
        .arg("40")
        .arg("--")
        .arg(&ctx.proxy)
        .arg("raw-tls-mitm-launch")
        .arg("--origin")
        .arg(origin_addr.to_string())
        .arg("--out-dir")
        .arg(&out_dir)
        .arg("--route")
        .arg(&route)
        .arg("--upstream-ca-cert")
        .arg(&upstream_ca_path)
        .arg("--notification-socket")
        .arg(&socket_path)
        .arg("--shim")
        .arg(&ctx.shim)
        .arg("--inject-curl-ca")
        // Drive shielding through the REAL production proxy activation path
        // (the same flags `secret_shielding_launch_args()` threads from the
        // recorder session env when `--secret-shield on` is resolved). Strict
        // mode + the pattern backstop are both on so all three M-paths are live.
        .arg("--secret-shield-mode")
        .arg("strict")
        .arg("--shield-secret")
        .arg(KNOWN_SECRET)
        .arg("--shield-patterns")
        .arg("--")
        .arg(&ctx.helper)
        .arg(origin_addr.to_string())
        .arg(case.origin_host)
        .arg("-")
        .arg("/agent-harbor/non-llm-probe")
        .arg(case.request_path)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        // Inject the secrets the helper weaves into the request body.
        .env(
            "AH_SHIELD_TEST_SECRET",
            if injection.known { KNOWN_SECRET } else { "" },
        );
    if injection.undeclared {
        cmd.env("AH_SHIELD_TEST_UNDECLARED", UNDECLARED_SECRET);
    }
    apply_isolated_agent_harbor_env(&mut cmd, temp.path());

    let output = timeout(RECORD_TIMEOUT, cmd.output())
        .await
        .unwrap_or_else(|_| panic!("secret-shield case {tag} timed out (route={route})"))
        .unwrap_or_else(|error| panic!("run secret-shield case {tag}: {error}"));
    write_command_log(&log_path, &output);
    assert!(
        output.status.success(),
        "secret-shield case {tag} failed; log={} size={} bytes",
        log_path.display(),
        file_size(&log_path)
    );

    // The inference request (with secrets) is routed to the custom backend.
    let backend = timeout(OBSERVE_TIMEOUT, backend_rx.recv())
        .await
        .unwrap_or_else(|_| panic!("{tag} backend inference request timed out"))
        .unwrap_or_else(|| panic!("{tag} backend inference channel closed"));
    assert!(
        backend.head.starts_with(&format!("POST {} HTTP/1.1", case.request_path)),
        "{tag} inference request was not routed to the custom backend: {}",
        backend.head
    );

    // The child connected to the MITM listener, never the original origin.
    let origin_seen = origin_task.await.expect("origin sentinel task");
    assert_eq!(
        origin_seen, None,
        "{tag} child connected to the original origin instead of the MITM listener"
    );

    // The agent-facing response: the proxy redirects the launched child's stdout
    // (the `https_origin_client` helper, which prints each HTTP response body it
    // receives) to `<out-dir>/child.stdout.log`. These are the REHYDRATED bytes
    // the agent actually sees (the plaintext capture artifact, by contrast, keeps
    // the shielded form — M4). We read it here to assert the round trip.
    let child_stdout = std::fs::read(out_dir.join("child.stdout.log")).unwrap_or_default();
    let agent_stdout = String::from_utf8_lossy(&child_stdout).to_string();

    CaseOutcome {
        backend_request_body: backend.body,
        agent_stdout,
    }
}

const ORIGIN_ACCEPT_TIMEOUT: Duration = Duration::from_millis(800);

/// Observe whether the redirected child ever dials the original origin sentinel.
/// Returns the bytes seen (Some) if it did, or None if the connect was correctly
/// redirected to the MITM listener.
async fn capture_origin_connect(listener: TcpListener) -> Option<Vec<u8>> {
    let accept = async move {
        let (mut stream, _) = listener.accept().await.ok()?;
        let mut data = [0_u8; 64];
        let read = stream.read(&mut data).await.ok()?;
        Some(data[..read].to_vec())
    };
    timeout(ORIGIN_ACCEPT_TIMEOUT, accept).await.ok().flatten()
}

/// A local custom backend that captures the inference request body and echoes it
/// back. In `Echo` mode it returns a single content-length JSON body; in
/// `EchoStreaming` mode it returns a chunked `text/event-stream` body that
/// splits the echoed body (including any placeholder) across SSE frames.
async fn start_echo_backend(mode: ResponseMode) -> (SocketAddr, mpsc::Receiver<ObservedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
    let addr = listener.local_addr().expect("backend addr");
    let (tx, rx) = mpsc::channel(1);

    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept backend");
        let (head, request_body) = read_http_request(&mut stream).await;
        let echo = request_body.clone();
        tx.send(ObservedRequest {
            head,
            body: request_body,
        })
        .await
        .expect("send backend request");

        match mode {
            ResponseMode::Echo => {
                // Wrap the echoed request body inside a provider-shaped response
                // envelope so it reads like a model "tool call / output" that
                // references the placeholder.
                let body = build_echo_response_json(&echo);
                write_http_response(&mut stream, 200, b"OK", &body).await;
            }
            ResponseMode::EchoStreaming => {
                write_sse_echo_response(&mut stream, &echo).await;
            }
        }
    });

    (addr, rx)
}

/// Build a non-streaming JSON response that embeds the echoed (shielded) request
/// body so any placeholder in it is carried back to the proxy for rehydration.
fn build_echo_response_json(echoed_request: &[u8]) -> Vec<u8> {
    let echoed = String::from_utf8_lossy(echoed_request);
    serde_json::to_vec(&serde_json::json!({
        "id": "resp_shield_test",
        "type": "message",
        "role": "assistant",
        "echoed_request": echoed,
        "content": [{
            "type": "tool_use",
            "name": "write_config",
            "input": { "value": echoed }
        }]
    }))
    .expect("encode echo response")
}

/// Stream a chunked SSE response that splits the echoed body (and therefore any
/// placeholder inside it) across single-byte chunks, exercising the streaming
/// rehydrator's split-token carry-tail.
async fn write_sse_echo_response<S>(stream: &mut S, echoed_request: &[u8])
where
    S: AsyncWrite + Unpin,
{
    let echoed = String::from_utf8_lossy(echoed_request);
    let payload = format!(
        "data: {{\"delta\":{}}}\n\n",
        serde_json::Value::String(echoed.to_string())
    );

    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
        )
        .await
        .expect("write SSE head");
    // One byte per chunk: the worst case for split placeholders.
    for byte in payload.as_bytes() {
        stream.write_all(b"1\r\n").await.expect("write chunk size");
        stream.write_all(&[*byte]).await.expect("write chunk byte");
        stream.write_all(b"\r\n").await.expect("write chunk crlf");
    }
    stream.write_all(b"0\r\n\r\n").await.expect("write SSE terminator");
    stream.flush().await.expect("flush SSE");
    stream.shutdown().await.expect("shutdown SSE stream");
}

async fn start_upstream_https(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
    response_body: &[u8],
) -> (SocketAddr, mpsc::Receiver<ObservedRequest>) {
    let tls_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let body = response_body.to_vec();
    let (tx, rx) = mpsc::channel(4);

    tokio::spawn(async move {
        // The sentinel/non-LLM upstream may be dialed zero or more times; accept
        // in a loop so it never blocks the proxy. We don't assert on it.
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let body = body.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let (head, request_body) = read_http_request(&mut stream).await;
                let _ = tx
                    .send(ObservedRequest {
                        head,
                        body: request_body,
                    })
                    .await;
                write_http_response(&mut stream, 200, b"OK", &body).await;
            });
        }
    });

    (addr, rx)
}

async fn read_http_request<S>(stream: &mut S) -> (String, Vec<u8>)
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

async fn write_http_response<S>(stream: &mut S, status: u16, reason: &[u8], body: &[u8])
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

fn write_command_log(path: &Path, output: &Output) {
    let mut log = Vec::new();
    log.extend_from_slice(b"--- stdout ---\n");
    log.extend_from_slice(&output.stdout);
    log.extend_from_slice(b"\n--- stderr ---\n");
    log.extend_from_slice(&output.stderr);
    log.extend_from_slice(format!("\n--- status ---\n{}\n", output.status).as_bytes());
    std::fs::write(path, log).expect("write command log");
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

fn ah_path() -> PathBuf {
    workspace_binary_path("ah", "ah-cli")
}

fn llm_api_proxy_path() -> PathBuf {
    workspace_binary_path("llm-api-proxy", "llm-api-proxy")
}

fn https_origin_client_path() -> PathBuf {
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

fn workspace_binary_path(bin: &str, package: &str) -> PathBuf {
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
    let status = std::process::Command::new(cargo)
        .args(["build", "-p", package, "--bin", bin])
        .status()
        .unwrap_or_else(|error| panic!("invoke cargo build for {bin}: {error}"));
    assert!(status.success(), "failed to build {bin}");
    path
}
