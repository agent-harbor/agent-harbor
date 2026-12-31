// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transparent request capture, end to end through `ah`, the recorder, the
//! real `llm-api-proxy` MITM and the command-trace shim, checked on the AHR the
//! recorder writes.
//!
//! Stand-ins, and why each is needed:
//! - Provider endpoints are local HTTPS/HTTP fixtures (`start_upstream_https`,
//!   `start_backend_http`): hermetic tests must never reach a real provider
//!   (`specs/LLM-Request-Capture.md`).
//! - The matrix's "agent" is `https_origin_client`, a small HTTPS client that
//!   sends a provider-shaped request, because a real agent CLI needs a real
//!   account and a real model.
//! - The host-home launch tests (HL3) run the real `ah <agent>` launchers
//!   against `fake_agent_cli`, installed through each agent's binary override:
//!   what they check is what Agent Harbor records and tells the agent, not what
//!   the agent does, and the stand-in records the environment it was given.
//!   They use fake credentials and temporary HOME and `AH_HOME` directories.

#[path = "support/capture_ahr.rs"]
mod capture_ahr;
use capture_ahr::*;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command as StdCommand,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use ah_rest_api_contract::types::{SessionEvent, TokenUsage, TokenUsagePhase, TokenUsageSource};
use llm_api_proxy::mitm::{
    GeneratedCa, GeneratedServerCertificate, generate_ca, issue_server_certificate,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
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

const RECORD_TIMEOUT: Duration = Duration::from_secs(120);
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(5);
const ORIGIN_ACCEPT_TIMEOUT: Duration = Duration::from_millis(800);
const LOOPBACK_UPSTREAM_HOST: &str = "127.0.0.1";
static NEXT_TEST_LOG_ID: AtomicU64 = AtomicU64::new(0);

fn isolated_agent_harbor_dirs(root: &Path) -> (PathBuf, PathBuf) {
    let fake_home = root.join(".test-home");
    let ah_state = root.join(".test-ah-state");
    std::fs::create_dir_all(&fake_home).expect("create isolated test home");
    std::fs::create_dir_all(&ah_state).expect("create isolated AH_HOME");
    (fake_home, ah_state)
}

fn apply_isolated_agent_harbor_env(cmd: &mut Command, root: &Path) {
    let (fake_home, ah_state) = isolated_agent_harbor_dirs(root);
    // A captured launch removes closed sessions' directories under the capture
    // root, which must not be the developer's own.
    cmd.env("_AH_TEST_HOME", fake_home)
        .env("AH_REQUEST_CAPTURE_ROOT", isolated_capture_root(root))
        .env("AH_HOME", ah_state);
}

#[derive(Clone, Copy, Debug)]
struct AhrCaptureCase {
    agent: &'static str,
    origin_host: &'static str,
    request_path: &'static str,
    response_body: &'static str,
    expected_input_tokens: u64,
    expected_output_tokens: u64,
    expected_total_tokens: u64,
}

#[derive(Debug)]
enum UpstreamEvent {
    Request(ObservedRequest),
    RejectedTls(String),
}

struct UpstreamHttpsFixture {
    addr: SocketAddr,
    events: mpsc::Receiver<UpstreamEvent>,
    accept_task: JoinHandle<()>,
}

impl UpstreamHttpsFixture {
    async fn receive_request(&mut self) -> Result<(ObservedRequest, Vec<String>), String> {
        let mut rejected_tls = Vec::new();
        let request = timeout(OBSERVE_TIMEOUT, async {
            loop {
                match self.events.recv().await {
                    Some(UpstreamEvent::Request(request)) => return Some(request),
                    Some(UpstreamEvent::RejectedTls(error)) => rejected_tls.push(error),
                    None => return None,
                }
            }
        })
        .await
        .map_err(|_| {
            format!("upstream HTTPS request timed out; rejected TLS connections: {rejected_tls:?}")
        })?
        .ok_or_else(|| {
            format!(
                "upstream HTTPS event channel closed; rejected TLS connections: {rejected_tls:?}"
            )
        })?;
        Ok((request, rejected_tls))
    }
}

impl Drop for UpstreamHttpsFixture {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

const TRANSPARENT_AHR_CASES: &[AhrCaptureCase] = &[
    AhrCaptureCase {
        agent: "claude",
        origin_host: "api.anthropic.com",
        request_path: "/v1/messages",
        response_body: r#"{"id":"msg_test","type":"message","role":"assistant","model":"claude-3-5-sonnet-20241022","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":11,"output_tokens":7,"cache_read_input_tokens":3,"cache_creation_input_tokens":2}}"#,
        expected_input_tokens: 11,
        expected_output_tokens: 7,
        expected_total_tokens: 18,
    },
    AhrCaptureCase {
        agent: "codex",
        origin_host: "api.openai.com",
        request_path: "/v1/responses",
        response_body: r#"{"id":"resp_test","object":"response","model":"gpt-5.5","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":13,"output_tokens":5,"total_tokens":18,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":2}}}"#,
        expected_input_tokens: 13,
        expected_output_tokens: 5,
        expected_total_tokens: 18,
    },
    AhrCaptureCase {
        agent: "cursor",
        origin_host: "api2.cursor.sh",
        request_path: "/aiserver.v1.AiService/StreamChat",
        response_body: r#"{"response":{"text":"hi"},"usage":{"input_tokens":17,"output_tokens":6,"total_tokens":23}}"#,
        expected_input_tokens: 17,
        expected_output_tokens: 6,
        expected_total_tokens: 23,
    },
    AhrCaptureCase {
        agent: "gemini",
        origin_host: "generativelanguage.googleapis.com",
        request_path: "/v1beta/models/gemini-2.5-flash:generateContent",
        response_body: r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":19,"candidatesTokenCount":8,"totalTokenCount":27,"cachedContentTokenCount":3,"thoughtsTokenCount":2,"promptTokensDetails":[{"modality":"TEXT","tokenCount":19}],"candidatesTokensDetails":[{"modality":"TEXT","tokenCount":8}]}}"#,
        expected_input_tokens: 19,
        expected_output_tokens: 8,
        expected_total_tokens: 27,
    },
    AhrCaptureCase {
        agent: "opencode",
        origin_host: "api.openai.com",
        request_path: "/v1/responses",
        response_body: r#"{"id":"resp_opencode","object":"response","model":"gpt-4o","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":23,"output_tokens":9,"total_tokens":32,"server_tool_use":{"web_search_requests":1}}}"#,
        expected_input_tokens: 23,
        expected_output_tokens: 9,
        expected_total_tokens: 32,
    },
    AhrCaptureCase {
        agent: "grok",
        origin_host: "cli-chat-proxy.grok.com",
        request_path: "/v1/responses",
        response_body: r#"{"id":"resp_grok","object":"response","model":"grok-build","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"prompt_tokens":29,"completion_tokens":11,"total_tokens":40}}"#,
        expected_input_tokens: 29,
        expected_output_tokens: 11,
        expected_total_tokens: 40,
    },
    AhrCaptureCase {
        agent: "agy",
        origin_host: "cloudcode-pa.googleapis.com",
        request_path: "/v1internal:streamGenerateContent",
        response_body: r#"{"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":31,"candidatesTokenCount":12,"totalTokenCount":43}},"traceId":"","metadata":{}}"#,
        expected_input_tokens: 31,
        expected_output_tokens: 12,
        expected_total_tokens: 43,
    },
    // MiniMax Code on a Token Plan key: MiniMax's Anthropic-compatible API,
    // mounted under `/anthropic` (specs/3rd-Party-Agents/MiniMax-Code.md
    // § Credential switching).
    AhrCaptureCase {
        agent: "minimax-code",
        origin_host: "api.minimax.io",
        request_path: "/anthropic/v1/messages",
        response_body: r#"{"id":"msg_minimax","type":"message","role":"assistant","model":"MiniMax-M3","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":37,"output_tokens":13}}"#,
        expected_input_tokens: 37,
        expected_output_tokens: 13,
        expected_total_tokens: 50,
    },
];

#[test]
fn proxy_llm_api_call_notification_decodes_with_core_client_wire_shape() {
    use ssz::{Decode, Encode};

    let proxy_event = llm_api_proxy::notification_socket::ExpectedEventRequest::LlmApiCall(
        llm_api_proxy::notification_socket::LlmApiCallData {
            session_id: b"api.openai.com".to_vec(),
            model: b"gpt-5.5".to_vec(),
            message_count: 1,
            has_tool_calls: false,
            input_tokens: 13,
            output_tokens: 5,
            raw_usage_json: br#"{"input_tokens":13,"output_tokens":5,"total_tokens":18}"#.to_vec(),
            response_summary: b"hi".to_vec(),
            received_at_ns: 1_706_400_000_000_000_000,
            request_started_at_ns: 1_706_399_999_000_000_000,
            latency_ms: 1_000,
            credential_wait_ms: 100,
            rate_limit_wait_ms: 200,
            serving_credential_account: b"primary".to_vec(),
            provider_host: b"api.openai.com".to_vec(),
            task_id: b"task-1".to_vec(),
            cache_read_tokens: 4,
            cache_write_tokens: 2,
            cache_write_5m_tokens: 0,
            cache_write_1h_tokens: 0,
            cache_observation_json: br#"{"schemaVersion":1}"#.to_vec(),
            remote_compaction: b"compaction_trigger".to_vec(),
            exchange_id: b"x-1".to_vec(),
            ..Default::default()
        },
    );

    let wire = proxy_event.as_ssz_bytes();
    let decoded = ah_core::expected_events_client::ExpectedEventRequest::from_ssz_bytes(&wire)
        .expect("ah-core client must decode proxy LlmApiCall notifications");

    let ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(decoded) = decoded else {
        panic!("expected LlmApiCall");
    };
    assert_eq!(decoded.model.as_slice(), b"gpt-5.5");
    assert_eq!(decoded.message_count, 1);
    assert_eq!(decoded.input_tokens, 13);
    assert_eq!(decoded.output_tokens, 5);
    assert_eq!(decoded.request_started_at_ns, 1_706_399_999_000_000_000);
    assert_eq!(decoded.latency_ms, 1_000);
    assert_eq!(decoded.credential_wait_ms, 100);
    assert_eq!(decoded.rate_limit_wait_ms, 200);
    assert_eq!(decoded.serving_credential_account.as_slice(), b"primary");
    assert_eq!(decoded.proxy_wait_ms(), 300);
    assert_eq!(decoded.model_wait_ms(), 700);
    // EP14 fields cross the wire in lockstep too.
    assert_eq!(decoded.provider_host.as_slice(), b"api.openai.com");
    assert_eq!(decoded.task_id.as_slice(), b"task-1");
    assert_eq!(
        (decoded.cache_read_tokens, decoded.cache_write_tokens),
        (4, 2)
    );
    assert_eq!(
        decoded.cache_observation_json.as_slice(),
        br#"{"schemaVersion":1}"#
    );
    assert_eq!(decoded.exchange_id.as_slice(), b"x-1");
}

/// HD-AREQ5: the proxy's LLM traffic notification decodes field for field in
/// the recorder's mirror (`ah_core::expected_events_client::LlmTrafficData`),
/// so a chunk, its cap and its exchange size reach the recorder intact.
#[test]
fn proxy_llm_traffic_notification_decodes_with_core_client_wire_shape() {
    use ssz::{Decode, Encode};

    let proxy_event = llm_api_proxy::notification_socket::ExpectedEventRequest::LlmTraffic(
        llm_api_proxy::notification_socket::LlmTrafficData {
            session_id: b"sess-1".to_vec(),
            exchange_id: b"x-1".to_vec(),
            kind: llm_api_proxy::notification_socket::llm_traffic_kinds::RESPONSE,
            chunk_index: 2,
            chunk_count: 3,
            head_json: br#"{"transport":"http"}"#.to_vec(),
            body: b"data: {}\n\n".to_vec(),
            captured_bytes: 11,
            max_bytes: 4096,
            exchange_bytes: 1234,
            received_at_ns: 1_706_400_000_000_000_000,
        },
    );
    let wire = proxy_event.as_ssz_bytes();
    let decoded = ah_core::expected_events_client::ExpectedEventRequest::from_ssz_bytes(&wire)
        .expect("ah-core client must decode proxy LlmTraffic notifications");
    let ah_core::expected_events_client::ExpectedEventRequest::LlmTraffic(decoded) = decoded else {
        panic!("expected LlmTraffic");
    };
    assert_eq!(
        decoded,
        ah_core::expected_events_client::LlmTrafficData {
            session_id: b"sess-1".to_vec(),
            exchange_id: b"x-1".to_vec(),
            kind: ah_core::expected_events_client::llm_traffic_kinds::RESPONSE,
            chunk_index: 2,
            chunk_count: 3,
            head_json: br#"{"transport":"http"}"#.to_vec(),
            body: b"data: {}\n\n".to_vec(),
            captured_bytes: 11,
            max_bytes: 4096,
            exchange_bytes: 1234,
            received_at_ns: 1_706_400_000_000_000_000,
        }
    );
}

#[test]
fn record_timeout_leaves_full_suite_headroom_for_proxy_capture() {
    assert!(
        RECORD_TIMEOUT >= Duration::from_secs(120),
        "transparent AHR capture launches ah, the MITM proxy, and a helper \
         client; under full-suite load it needs more than the historical 45s \
         command timeout"
    );
}

// Genuinely platform-incompatible: this test depends on the command-trace
// shim transparently redirecting the child's outbound TCP `connect(2)` to the
// local MITM proxy (`--inject-curl-ca` plus connect redirection). That
// redirection is implemented by interposing the libc `connect`/`connectx`
// syscalls via `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES` (see
// `ah-command-trace-shim/src/net_redirect.rs`), which is a POSIX-only
// mechanism. The Windows shim explicitly does not yet implement a
// Detours-based `WSAConnect`/`connect` redirection backend (see the
// `connect-redirect-only mode (not yet implemented on windows)` branch in
// `ah-command-trace-shim/src/platform/windows.rs`). The sibling
// `connect_redirect` / `connect_redirect_mitm` e2e tests are gated to
// macOS/Linux for the same reason. Re-enable on Windows once the Windows
// connect-redirection backend lands.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn transparent_request_capture_ahr_matrix_records_llm_requests() {
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let helper = https_origin_client_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();

    for case in TRANSPARENT_AHR_CASES {
        run_transparent_ahr_case(*case, &ah, &proxy, &helper, &shim).await;
    }
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn transparent_request_capture_ahr_matrix_agy() {
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let helper = https_origin_client_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();

    let case = AhrCaptureCase {
        agent: "agy",
        origin_host: "cloudcode-pa.googleapis.com",
        request_path: "/v1internal:streamGenerateContent",
        response_body: r#"{"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":31,"candidatesTokenCount":12,"totalTokenCount":43}},"traceId":"","metadata":{}}"#,
        expected_input_tokens: 31,
        expected_output_tokens: 12,
        expected_total_tokens: 43,
    };

    run_transparent_ahr_case(case, &ah, &proxy, &helper, &shim).await;
}

#[tokio::test]
async fn upstream_https_fixture_survives_malformed_connection() {
    let temp = tempdir().expect("tempdir");
    let log_path = unique_test_log("upstream-https-malformed-connection");
    let upstream_ca = generate_ca("agent-harbor-upstream-fixture-ca").expect("generate ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &[LOOPBACK_UPSTREAM_HOST.to_string()],
    )
    .expect("issue upstream leaf");
    let ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");
    let mut upstream = start_upstream_https(upstream_ca, upstream_leaf, br#"{"ok":true}"#).await;

    let mut malformed = TcpStream::connect(upstream.addr)
        .await
        .expect("connect malformed upstream client");
    malformed
        .write_all(b"GET /plaintext HTTP/1.1\r\nhost: fixture\r\n\r\n")
        .await
        .expect("write malformed TLS probe");
    malformed.shutdown().await.expect("close malformed TLS probe");
    let rejected = timeout(OBSERVE_TIMEOUT, upstream.events.recv())
        .await
        .expect("malformed TLS probe observation timed out")
        .expect("upstream fixture event channel closed");
    let UpstreamEvent::RejectedTls(rejection) = rejected else {
        panic!(
            "plaintext probe was not rejected as malformed TLS; log={}",
            log_path.display()
        );
    };

    let output = timeout(
        RECORD_TIMEOUT,
        Command::new(https_origin_client_path())
            .arg(upstream.addr.to_string())
            .arg(LOOPBACK_UPSTREAM_HOST)
            .arg(&ca_path)
            .arg("/valid-after-malformed")
            .output(),
    )
    .await
    .expect("valid HTTPS fixture client timed out")
    .expect("run valid HTTPS fixture client");
    write_command_log(&log_path, &output);
    append_fixture_log(&log_path, &format!("rejected_tls={rejection}\n"));
    assert!(
        output.status.success(),
        "valid HTTPS client failed after malformed probe; log={} size={} bytes",
        log_path.display(),
        file_size(&log_path)
    );

    let (request, later_rejections) = upstream
        .receive_request()
        .await
        .unwrap_or_else(|error| panic!("{error}; log={}", log_path.display()));
    assert!(
        later_rejections.is_empty(),
        "valid client produced additional TLS rejections: {later_rejections:?}; log={}",
        log_path.display()
    );
    assert!(
        request.head.starts_with("POST /valid-after-malformed HTTP/1.1"),
        "fixture did not observe valid HTTPS request after malformed probe: {}; log={}",
        request.head,
        log_path.display()
    );
}

#[tokio::test]
async fn no_monitoring_ahr_records_degraded_capability_without_llm_events() {
    let temp = tempdir().expect("tempdir");
    let ah = ah_path();
    let ahr_path = temp.path().join("no-monitoring.ahr");
    let log_path = temp.path().join("no-monitoring.log");

    // This test exercises `ah agent record` itself, not the shim/MITM/connect
    // redirection path, so it is platform-portable: only the recorded command
    // differs. Use the platform shell to print a fixed marker — `cmd /c` on
    // Windows, `/bin/sh -c` on POSIX. The PTY recorder runs the same code path
    // on all platforms (the Windows ConPTY child-exit handling is covered by
    // ah-recorder), so the AHR monitoring-capability assertions below hold
    // identically.
    let (shell, shell_flag, shell_cmd): (&str, &str, &str) = if cfg!(windows) {
        ("cmd", "/c", "echo no-monitoring")
    } else {
        ("/bin/sh", "-c", "printf no-monitoring")
    };

    let mut cmd = Command::new(ah);
    clear_enclosing_session_env(&mut cmd);
    cmd.arg("agent")
        .arg("record")
        .arg("--headless")
        .arg("--no-monitoring")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--cols")
        .arg("120")
        .arg("--rows")
        .arg("40")
        .arg("--")
        .arg(shell)
        .arg(shell_flag)
        .arg(shell_cmd);
    apply_isolated_agent_harbor_env(&mut cmd, temp.path());

    let output = timeout(RECORD_TIMEOUT, cmd.output())
        .await
        .expect("ah record no-monitoring timed out")
        .expect("run ah record no-monitoring");
    write_command_log(&log_path, &output);
    assert!(
        output.status.success(),
        "ah record --no-monitoring failed; log={} size={} bytes",
        log_path.display(),
        file_size(&log_path)
    );

    let events = session_events_from_ahr(&ahr_path);
    assert!(
        llm_request_events(&events).is_empty(),
        "--no-monitoring recording must not contain LLM request events"
    );
    let monitoring = monitoring_capabilities(&events);
    assert_eq!(monitoring["enabled"], false);
    assert_eq!(monitoring["llm_request_capture"], false);
    assert_eq!(monitoring["event_fusion"], "session-files-only");
    // LLM-Traffic-Sources M3: the launch declares that it records nothing by
    // design, so a reader may say "none" (`recording_off`).
    let declaration = sources_declaration(&events);
    assert_eq!(declaration.recording, "off");
    assert_eq!(
        declaration.off_reason.as_deref(),
        Some("monitoring_disabled")
    );
}

/// A stand-in agent for the host-home launch composition, launched through its
/// real `ah <launcher>` direct launcher with its binary override.
struct StandInAgent {
    launcher: &'static str,
    binary_env: &'static str,
    /// Fake provider credentials, so the adapter needs no login.
    fake_env: &'static [(&'static str, &'static str)],
    /// Whether the recorder fuses this agent's native session files (FM1),
    /// which keeps `event_fusion` "full" without request capture.
    has_session_watcher: bool,
    /// The agent's base-URL variables. One inherited from the caller would
    /// give the launch an endpoint of its own, which the capture default
    /// leaves alone, so the launch never inherits them.
    endpoint_env: &'static [&'static str],
}

const STAND_IN_CLAUDE: StandInAgent = StandInAgent {
    launcher: "claude",
    binary_env: "AH_CLAUDE_BINARY",
    fake_env: &[("ANTHROPIC_API_KEY", "test-key-not-a-real-credential")],
    has_session_watcher: true,
    endpoint_env: &["ANTHROPIC_BASE_URL"],
};

const STAND_IN_CODEX: StandInAgent = StandInAgent {
    launcher: "codex",
    binary_env: "AH_CODEX_BINARY",
    fake_env: &[("OPENAI_API_KEY", "test-key-not-a-real-credential")],
    has_session_watcher: true,
    endpoint_env: &["OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_BASE"],
};

const STAND_IN_AMP: StandInAgent = StandInAgent {
    launcher: "amp",
    binary_env: "AH_AMP_BINARY",
    fake_env: &[("AMP_API_KEY", "test-key-not-a-real-credential")],
    has_session_watcher: false,
    endpoint_env: &["AMP_URL"],
};

/// What one recorded host-home launch left behind.
struct HostHomeLaunch {
    events: Vec<SessionEvent>,
    /// `AH_MONITORING_CAPABILITIES` as the agent process saw it.
    agent_capabilities: serde_json::Value,
    /// What the launch left in the capture logs under its capture root, read
    /// outside the sandbox before the root was removed. A launch that is not
    /// captured leaves none.
    // Read only by the sandboxed test, which is Linux-only.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    capture_logs: Vec<String>,
    log_path: PathBuf,
}

/// The directory a launch isolated under `root` captures below.
fn isolated_capture_root(root: &Path) -> PathBuf {
    root.join(".test-request-capture")
}

/// The capture logs under `root` (`<root>/<agent>/<session>/captures.ndjson`).
/// A directory that is missing or cannot be read holds none.
fn capture_logs_under(root: &Path) -> Vec<String> {
    let entries = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect()
    };
    entries(root)
        .iter()
        .flat_map(|agent| entries(agent))
        .filter_map(|session| {
            std::fs::read_to_string(session.join(llm_api_proxy::capture_dir::CAPTURE_LOG_FILE_NAME))
                .ok()
        })
        .collect()
}

/// Run the wrapper's composition, `ah <agent> --no-sandbox --working-copy
/// in-place --fs-snapshots disable --home-isolation host`, recorded to an AHR,
/// against a `fake_agent_cli` stand-in. Request capture is left at its
/// default: no `AH_REQUEST_CAPTURE` reaches the launch (HL4).
///
/// `env` is added to the launch environment and `removed_env` taken out of it,
/// on top of the isolation every case gets: temporary HOME (`_AH_TEST_HOME`)
/// and `AH_HOME`, a fresh git workspace, no inherited capture overrides and no
/// inherited base URL for the agent.
///
/// With `sender`, the stand-in is a Claude Code stand-in that also sends one
/// provider-shaped exchange: after the fake has logged its invocation, a
/// launch that was given `ANTHROPIC_BASE_URL` runs `sender`
/// (`https_origin_client`) against that URL, trusting only the session's MITM
/// CA. It sends a non-inference probe and one `/v1/messages` request.
async fn run_recorded_host_home_launch(
    ah: &Path,
    agent: &StandInAgent,
    label: &str,
    env: &[(&str, std::ffi::OsString)],
    removed_env: &[&str],
    sender: Option<&Path>,
) -> HostHomeLaunch {
    run_recorded_launch(
        ah,
        agent,
        label,
        env,
        removed_env,
        sender.map_or(StandInTraffic::None, StandInTraffic::Host),
        false,
    )
    .await
}

/// What the stand-in agent sends.
enum StandInTraffic<'a> {
    /// Nothing.
    None,
    /// One non-inference probe and one inference request, with this
    /// `https_origin_client` ([`write_request_sending_stand_in`]).
    Host(&'a Path),
    /// One inference request and no probe, with this `https_origin_client`
    /// ([`write_request_sending_stand_in`]).
    // Constructed only by `sandboxed_capture_reaches_the_recorder_through_the_notification_sink`,
    // which is `#[cfg(target_os = "linux")]` because the local sandbox is.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    InferenceOnly(&'a Path),
    /// One inference request to `<OPENAI_BASE_URL>/responses`, through the
    /// environment proxy as Codex sends it, with this `proxied_http_client`
    /// ([`write_proxied_codex_stand_in`]).
    ProxiedCodex(&'a Path),
}

/// [`run_recorded_host_home_launch`], with any [`StandInTraffic`], in the
/// default local sandbox when `sandboxed`.
async fn run_recorded_launch(
    ah: &Path,
    agent: &StandInAgent,
    label: &str,
    env: &[(&str, std::ffi::OsString)],
    removed_env: &[&str],
    traffic: StandInTraffic<'_>,
    sandboxed: bool,
) -> HostHomeLaunch {
    let log_path = unique_test_log(&format!("{label}-{}", agent.launcher));
    let temp = tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    // The stand-in's programs and logs. The workspace is the one folder that a
    // sandbox shows at its path and lets the agent write, wherever `temp` is:
    // beside it a sandbox can refuse the write, and has a `/tmp` of its own.
    let stand_in_root = if sandboxed {
        workspace.as_path()
    } else {
        temp.path()
    };
    let stand_in_dir = stand_in_root.join("stand-in");
    for dir in [&workspace, &stand_in_dir] {
        std::fs::create_dir_all(dir).expect("create launch directory");
    }
    for args in [
        &["init", "--quiet"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=hl3-test",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = StdCommand::new("git")
            .args(args)
            .current_dir(&workspace)
            .status()
            .expect("run git");
        assert!(
            status.success(),
            "git {args:?} failed in the test workspace"
        );
    }

    // Another package's binary: built for this run by the nextest setup
    // script, so it is never an older build left in the target directory.
    let fake_agent_cli = ah_test_paths::require_workspace_binary("fake_agent_cli");
    let argv_log = stand_in_root.join("argv.log");
    let env_log = stand_in_root.join("env.log");
    let sender_dir = stand_in_root.join("sender");
    let stand_in = ah_agents::fake_agent_cli::install(
        &fake_agent_cli,
        &stand_in_dir,
        agent.launcher,
        &ah_agents::fake_agent_cli::FakeAgentCli {
            argv_log: Some(argv_log.clone()),
            append_log: Some(ah_agents::fake_agent_cli::FakeAppendLog::new(
                &env_log,
                vec![(
                    "capabilities",
                    ah_agents::fake_agent_cli::FakeLogValue::Env(
                        "AH_MONITORING_CAPABILITIES".to_string(),
                    ),
                )],
            )),
            // Version probes read this; the launch itself ignores it.
            stdout: "0.0.0".to_string(),
            ..Default::default()
        },
    )
    .expect("install the stand-in agent");
    let stand_in = match traffic {
        StandInTraffic::Host(sender) => {
            let paths = ["/agent-harbor/non-llm-probe", "/v1/messages"];
            write_request_sending_stand_in(&sender_dir, &stand_in, sender, &paths)
        }
        StandInTraffic::InferenceOnly(sender) => {
            let paths = ["/v1/messages"];
            write_request_sending_stand_in(&sender_dir, &stand_in, sender, &paths)
        }
        StandInTraffic::ProxiedCodex(client) => {
            write_proxied_codex_stand_in(&sender_dir, &stand_in, client)
        }
        StandInTraffic::None => stand_in,
    };

    let ahr_path = temp.path().join("session.ahr");
    let mut cmd = Command::new(ah);
    clear_enclosing_session_env(&mut cmd);
    cmd.arg(agent.launcher);
    if !sandboxed {
        cmd.arg("--no-sandbox");
    }
    cmd.args([
        "--working-copy",
        "in-place",
        "--fs-snapshots",
        "disable",
        "--home-isolation",
        "host",
        "--cwd",
    ])
    .arg(&workspace)
    .current_dir(&workspace)
    .env(agent.binary_env, &stand_in)
    .env("AH_RECORD_OUT_FILE", &ahr_path)
    .env("NO_COLOR", "1");
    for key in [
        "AH_REQUEST_CAPTURE",
        "AH_REQUEST_CAPTURE_ACTIVE",
        "AH_REQUEST_CAPTURE_ROUTES",
        "AH_REQUEST_CAPTURE_ROUTE",
        "AH_REQUEST_CAPTURE_ORIGINS",
        "AH_REQUEST_CAPTURE_BACKEND",
        "AH_REQUEST_CAPTURE_OUT_DIR",
        "AH_NOTIFICATION_SOCKET",
    ]
    .iter()
    .chain(agent.endpoint_env)
    .chain(removed_env)
    {
        cmd.env_remove(key);
    }
    for (key, value) in agent.fake_env {
        cmd.env(key, value);
    }
    for (key, value) in env {
        cmd.env(key, value);
    }
    apply_isolated_agent_harbor_env(&mut cmd, temp.path());
    // The default sandbox leaves the caller's files writable but covers `/tmp`
    // with one of its own. Below `/tmp`, only the launch's mount of the capture
    // directory carries what the capture writes to the host; below `temp`,
    // which may be in the home, the capture would get there without it.
    let sandboxed_capture_root = sandboxed.then(|| {
        tempfile::Builder::new()
            .prefix("ah-sandboxed-capture-")
            .tempdir_in("/tmp")
            .expect("create the capture root below /tmp")
    });
    let capture_root = match &sandboxed_capture_root {
        Some(root) => root.path().to_path_buf(),
        None => isolated_capture_root(temp.path()),
    };
    cmd.env("AH_REQUEST_CAPTURE_ROOT", &capture_root);
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);

    let output = timeout(RECORD_TIMEOUT, cmd.output())
        .await
        .unwrap_or_else(|_| panic!("ah {} ({label}) timed out", agent.launcher))
        .unwrap_or_else(|error| panic!("run ah {} ({label}): {error}", agent.launcher));
    write_command_log(&log_path, &output);
    let recorded_argv = std::fs::read_to_string(&argv_log).unwrap_or_default();
    let recorded_env = std::fs::read_to_string(&env_log).unwrap_or_default();
    append_fixture_log(
        &log_path,
        &format!(
            "\n--- stand-in argv ---\n{recorded_argv}\n--- stand-in env ---\n{recorded_env}\n"
        ),
    );
    assert!(
        output.status.success(),
        "ah {} ({label}) must still launch when request capture is unavailable; log={} size={} bytes",
        agent.launcher,
        log_path.display(),
        file_size(&log_path)
    );
    // The fake appends one block per invocation; version probes run it too,
    // and the launch itself is the last invocation.
    let agent_capabilities = recorded_env
        .lines()
        .filter_map(|line| line.strip_prefix("capabilities: "))
        .next_back()
        .map(|json| serde_json::from_str(json).expect("agent capabilities JSON"))
        .unwrap_or_else(|| {
            panic!(
                "ah {} ({label}): the stand-in agent never ran; log={}",
                agent.launcher,
                log_path.display()
            )
        });

    let events = session_events_from_ahr(&ahr_path);
    append_fixture_log(
        &log_path,
        &format!(
            "--- capability events ---\n{:#?}\n",
            all_monitoring_capabilities(&events)
        ),
    );
    HostHomeLaunch {
        events,
        agent_capabilities,
        capture_logs: capture_logs_under(&capture_root),
        log_path,
    }
}

/// The recording of a launch whose request capture did not run reports it:
/// monitoring on, no request capture, the command-trace/session-hook profile,
/// no proxy socket, shielding off, and no `LlmRequest` event. The agent was
/// told the same through `AH_MONITORING_CAPABILITIES`.
fn assert_uncaptured_recording(launch: &HostHomeLaunch, agent: &StandInAgent, label: &str) {
    let context = format!(
        "ah {} ({label}); log={}",
        agent.launcher,
        launch.log_path.display()
    );
    let monitoring = monitoring_capabilities(&launch.events);
    assert_eq!(monitoring["enabled"], true, "{context}");
    assert_eq!(
        monitoring["llm_request_capture"], false,
        "the recording must not claim request capture that never ran: {context}"
    );
    assert_eq!(
        monitoring["transport"], "command-trace/session-hooks",
        "{context}"
    );
    assert_eq!(
        monitoring["token_usage_source"], "session-file-if-available",
        "{context}"
    );
    assert_eq!(monitoring["notification_socket"], false, "{context}");
    assert_eq!(monitoring["secret_shielding"], "off", "{context}");
    // FM1: a native session-file watcher is a real fusion source on its own;
    // without one there is nothing to fuse.
    let expected_fusion = if agent.has_session_watcher {
        "full"
    } else {
        "degraded"
    };
    assert_eq!(monitoring["event_fusion"], expected_fusion, "{context}");
    assert!(
        llm_request_events(&launch.events).is_empty(),
        "no capture ran, so no LlmRequest can have been recorded: {context}"
    );
    assert_eq!(
        launch.agent_capabilities["llm_request_capture"], false,
        "the agent must not be told that its requests are captured: {context}"
    );
    assert_eq!(launch.agent_capabilities["enabled"], true, "{context}");
    // LLM-Traffic-Sources M3: with no wrapper to declare, the recorder
    // declares that capture did not run (`capture_off`), never local capture.
    let declaration = sources_declaration(&launch.events);
    assert_eq!(declaration.recording, "on", "{context}");
    assert_eq!(
        declaration.session_events.capture, "none",
        "an uncaptured launch declares capture none: {context}"
    );
}

/// HL3 (G2): when `llm-api-proxy` cannot be found, the launch fails open and
/// its AHR records the degraded capability.
///
/// Two ways the proxy goes missing, both real:
/// - an `ah` installed without its capture helpers (G5): the real `ah` binary
///   is hard-linked into an otherwise empty directory, so no `llm-api-proxy`
///   sits next to it, and every `PATH` entry holding one is dropped;
/// - an explicitly configured `AH_LLM_API_PROXY_BIN` that does not exist,
///   which used to hand the launch a program that could not start.
///
/// Before the fix the recorder claimed `llm_request_capture: true` because the
/// launcher hands every monitored session a notification socket. The claim is
/// now superseded at session end, because no capture proxy ever bound that
/// socket. claude has a native session-file watcher (event fusion stays
/// "full"); amp has none (event fusion is "degraded").
#[tokio::test]
async fn capture_wrapper_unavailable_records_degraded_capability() {
    let ah = ah_path();
    let proxy_name = if cfg!(windows) {
        "llm-api-proxy.exe"
    } else {
        "llm-api-proxy"
    };

    // An installed-looking `ah`: same binary, no helpers beside it. The link
    // lives under Cargo's target tmp dir, on the same filesystem as `ah`.
    let lone_dir = tempfile::Builder::new()
        .prefix("hl3-lone-ah-")
        .tempdir_in({
            let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
            std::fs::create_dir_all(&tmp).expect("create Cargo target tmp dir");
            tmp
        })
        .expect("lone ah dir");
    let lone_ah = lone_dir.path().join(ah.file_name().expect("ah file name"));
    if std::fs::hard_link(&ah, &lone_ah).is_err() {
        std::fs::copy(&ah, &lone_ah).expect("copy ah next to no helpers");
    }
    assert!(!lone_dir.path().join(proxy_name).exists());
    let path_without_proxy = std::env::join_paths(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|dir| !dir.join(proxy_name).exists()),
    )
    .expect("join PATH");
    let no_proxy_anywhere = [
        "AH_LLM_API_PROXY_BIN",
        "LLM_API_PROXY",
        "LLM_API_PROXY_BIN",
        "AH_CMDTRACE_SHIM_PATH",
        "AH_COMMAND_TRACE_SHIM",
    ];
    for agent in [&STAND_IN_CLAUDE, &STAND_IN_AMP] {
        let launch = run_recorded_host_home_launch(
            &lone_ah,
            agent,
            "installed-without-capture-helpers",
            &[("PATH", path_without_proxy.clone())],
            &no_proxy_anywhere,
            None,
        )
        .await;
        assert_uncaptured_recording(&launch, agent, "installed-without-capture-helpers");
    }

    let missing_proxy = lone_dir.path().join("missing").join(proxy_name);
    let launch = run_recorded_host_home_launch(
        &ah,
        &STAND_IN_CLAUDE,
        "configured-proxy-missing",
        &[("AH_LLM_API_PROXY_BIN", missing_proxy.into_os_string())],
        &["LLM_API_PROXY"],
        None,
    )
    .await;
    assert_uncaptured_recording(&launch, &STAND_IN_CLAUDE, "configured-proxy-missing");
}

/// An `AH_BIN` this test process inherited (as every test run from inside an
/// `ah` session does: the Nix wrapper exports it, specs/Live-Upgrades.md
/// § Daemon identity) must not reach the `ah` under test. `ah <agent>`
/// re-launches itself through the program `AH_BIN` names, so an inherited one
/// silently swaps the build under test for the installed one, which is how
/// `capture_wrapper_unavailable_records_degraded_capability` came to see
/// capture its helper-less `ah` cannot run (issue
/// 2026-11-06-transparent-capture-tests-inherit-an-enclosing-sessions-ah-bin-so-the-ah-under-test-hands-its-launch-to-the-installed-one).
///
/// The inherited `AH_BIN` names a stand-in that records that it ran and then
/// runs the real `ah` with `AH_BIN` cleared, so the launch succeeds either
/// way and only the record decides.
#[cfg(unix)]
#[tokio::test]
async fn the_ah_under_test_never_runs_an_inherited_ah_bin() {
    /// Sets an environment variable of this test process and restores it on
    /// drop. nextest runs every test in its own process; the restore keeps a
    /// plain `cargo test` run, which shares one, from leaking it afterwards,
    /// though tests running beside this one there inherit it meanwhile.
    struct InheritedEnv {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }
    impl Drop for InheritedEnv {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    let temp = tempdir().expect("tempdir");
    let marker = temp.path().join("inherited-ah-bin-ran");
    let inherited_ah = temp.path().join("inherited-ah");
    ah_test_process_tree::write_executable(
        &inherited_ah,
        format!(
            "#!/bin/sh\nset -e\n: > '{marker}'\nunset AH_BIN\nexec '{ah}' \"$@\"\n",
            marker = marker.display(),
            ah = ah_path().display(),
        ),
    )
    .expect("write the inherited ah stand-in");
    let _inherited = InheritedEnv {
        key: "AH_BIN",
        previous: std::env::var_os("AH_BIN"),
    };
    std::env::set_var("AH_BIN", &inherited_ah);

    run_recorded_host_home_launch(
        &ah_path(),
        &STAND_IN_CLAUDE,
        "inherited-ah-bin",
        &[],
        &[],
        None,
    )
    .await;
    assert!(
        !marker.exists(),
        "the ah under test handed its launch to the AH_BIN this test inherited \
         ({}); the launch harness must clear an enclosing session's launch variables",
        inherited_ah.display()
    );
}

/// HL3 (G4): an amp launch reports its capture capability truthfully. HL3's
/// rule (milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org,
/// HL3) is that the AHR claims `llm_request_capture: true` only when a
/// capture wrapper actually ran, and never reports capture off beside
/// captured requests. A wrapper that ran while its agent sent nothing keeps
/// the claim: the recorder connected to its socket.
///
/// When this test was written, `ampcode.com` was `HermeticTestOnly`, amp had
/// no capture route, and the launch ran unwrapped, so it asserted the degraded
/// profile. Remote-LLM-Proxy-Coverage G6 (commit 624b2f01e) made `ampcode.com`
/// a `Production` provider host, and that table also drives local capture
/// routes, so with every capture helper available amp now runs under the
/// wrapper. The stand-in sends no request, so the truthful recording claims
/// capture with no `LlmRequest`, which the old assertion rejected (issue
/// 2026-11-06-two-request-capture-e2e-tests-fail-on-agents-...).
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn amp_launch_reports_capture_capability_truthfully() {
    let ah = ah_path();
    // Make the proxy and shim discoverable as in a dev tree, so nothing but
    // amp's capture route decides whether capture runs.
    let proxy = llm_api_proxy_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let launch = run_recorded_host_home_launch(
        &ah,
        &STAND_IN_AMP,
        "amp-capture-requested",
        &[
            ("AH_LLM_API_PROXY_BIN", proxy.into_os_string()),
            ("AH_CMDTRACE_SHIM_PATH", shim.into_os_string()),
        ],
        &["LLM_API_PROXY"],
        None,
    )
    .await;

    let monitoring = monitoring_capabilities(&launch.events);
    let captured_requests = llm_request_events(&launch.events).len();
    let claimed = monitoring["llm_request_capture"] == true;
    // `ah agent start` hands the agent the captured profile only once it has
    // built the capture wrapper around it.
    let wrapped = launch.agent_capabilities["llm_request_capture"] == true;
    let context = format!(
        "claim={claimed}, wrapped={wrapped}, requests={captured_requests}; log={}",
        launch.log_path.display()
    );
    // G6: amp has a production capture route, so it runs wrapped.
    assert!(wrapped, "amp runs under the capture wrapper; {context}");
    assert!(
        !claimed || wrapped,
        "the recording claims request capture, but the agent did not run under the \
         capture wrapper; {context}"
    );
    assert!(
        claimed || captured_requests == 0,
        "the recording holds captured requests but reports capture off; {context}"
    );
    assert!(
        claimed,
        "a wrapper the recorder attached to keeps the claim though amp sent nothing; {context}"
    );
}

/// HL4 (G1): request capture is on by default. `ah claude` with no capture
/// opt-in variable at all wraps the agent in the capture proxy, and the AHR
/// holds exactly one token-bearing `LlmRequest` with a capture capability.
///
/// The stand-in Claude sends its inference request to the `ANTHROPIC_BASE_URL`
/// the wrapper gives it, as Claude Code does. `AH_REQUEST_CAPTURE_ROUTES`
/// routes the provider host to local fixtures (a provider-shaped HTTPS
/// upstream, and an HTTP backend for inference), so no real provider is
/// reached; `AH_REQUEST_CAPTURE_ORIGINS` names a loopback origin so nothing
/// resolves the real provider. Neither turns capture on.
///
/// Before HL4 the launch ran unwrapped: the stand-in got no base URL, sent
/// nothing, and the AHR held no `LlmRequest`.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn default_capture_ahr_records_llm_request_without_opt_in_env() {
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let helper = https_origin_client_path();
    let temp = tempdir().expect("tempdir");

    let upstream_ca = generate_ca("agent-harbor-hl4-upstream-ca").expect("generate ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &[LOOPBACK_UPSTREAM_HOST.to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");
    let mut upstream = start_upstream_https(
        upstream_ca,
        upstream_leaf,
        br#"{"ok":true,"source":"provider-upstream"}"#,
    )
    .await;
    let case = TRANSPARENT_AHR_CASES
        .iter()
        .find(|case| case.agent == "claude")
        .copied()
        .expect("the claude capture case");
    let (backend_addr, mut backend_rx) = start_backend_http(case.response_body.as_bytes()).await;
    let route = format!(
        "{}=https://{}:{},backend=http://127.0.0.1:{}",
        case.origin_host,
        LOOPBACK_UPSTREAM_HOST,
        upstream.addr.port(),
        backend_addr.port()
    );

    let launch = run_recorded_host_home_launch(
        &ah,
        &STAND_IN_CLAUDE,
        "default-capture",
        &[
            ("AH_LLM_API_PROXY_BIN", proxy.into_os_string()),
            ("AH_CMDTRACE_SHIM_PATH", shim.into_os_string()),
            ("AH_REQUEST_CAPTURE_ROUTES", route.into()),
            ("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".into()),
            (
                "AH_REQUEST_CAPTURE_UPSTREAM_CA_CERT",
                upstream_ca_path.into_os_string(),
            ),
        ],
        &["LLM_API_PROXY"],
        Some(&helper),
    )
    .await;
    let context = format!("log={}", launch.log_path.display());

    let backend = timeout(OBSERVE_TIMEOUT, backend_rx.recv())
        .await
        .unwrap_or_else(|_| panic!("the inference request never reached the backend; {context}"))
        .unwrap_or_else(|| panic!("backend channel closed; {context}"));
    assert!(
        backend.head.starts_with("POST /v1/messages HTTP/1.1"),
        "inference request was not routed to the backend: {}; {context}",
        backend.head
    );
    let (probe, _) = upstream
        .receive_request()
        .await
        .unwrap_or_else(|error| panic!("{error}; {context}"));
    assert!(
        probe.head.starts_with("POST /agent-harbor/non-llm-probe HTTP/1.1"),
        "the non-inference probe was not forwarded upstream: {}; {context}",
        probe.head
    );

    let monitoring = monitoring_capabilities(&launch.events);
    assert_eq!(monitoring["enabled"], true, "{context}");
    assert_eq!(
        monitoring["llm_request_capture"], true,
        "a default launch is captured; {context}"
    );
    let llm_events = llm_request_events(&launch.events);
    assert_eq!(
        llm_events.len(),
        1,
        "exactly one LlmRequest: the inference request, not the probe; {context}"
    );
    let usage = llm_events[0]
        .usage
        .as_ref()
        .unwrap_or_else(|| panic!("the LlmRequest carries no token usage; {context}"));
    assert_token_usage(case, usage);
    assert_eq!(
        launch.agent_capabilities["llm_request_capture"], true,
        "the agent is told that its requests are captured; {context}"
    );
    // LLM-Traffic-Sources M3: the capture wrapper declares the launch's
    // sources, and records no bodies without the opt-in.
    let declaration = sources_declaration(&launch.events);
    assert_eq!(declaration.recording, "on", "{context}");
    assert_eq!(
        declaration.session_events.capture, "local-mitm",
        "the capture wrapper declares local capture; {context}"
    );
    assert!(
        !declaration.session_events.bodies,
        "no bodies without record-llm-traffic-in-ahr; {context}"
    );
}

/// HL24 (`specs/LLM-Request-Capture.md` § "When capture runs": "A launch with
/// its own endpoint is captured, and its traffic goes to that endpoint"): a
/// Claude launch whose `ANTHROPIC_BASE_URL` names a local provider-shaped
/// endpoint, with no capture variable set, is wrapped by default; its
/// inference request reaches that endpoint (there is no route to any other
/// upstream) and is recorded as one token-bearing `LlmRequest`. The same
/// launch with `AH_REQUEST_CAPTURE=0` reaches the endpoint directly and
/// records none (the control).
#[cfg(unix)]
#[tokio::test]
async fn own_endpoint_capture_forwards_to_the_named_endpoint() {
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let helper = https_origin_client_path();
    let case = TRANSPARENT_AHR_CASES
        .iter()
        .find(|case| case.agent == "claude")
        .copied()
        .expect("the claude capture case");

    for captured in [true, false] {
        let temp = tempdir().expect("tempdir");
        let ca = generate_ca("agent-harbor-hl24-endpoint-ca").expect("generate ca");
        let leaf = issue_server_certificate(
            &ca.cert_pem,
            &ca.key_pem,
            &[LOOPBACK_UPSTREAM_HOST.to_string()],
        )
        .expect("issue endpoint leaf");
        let ca_path = temp.path().join("endpoint-ca.pem");
        std::fs::write(&ca_path, ca.cert_pem.as_bytes()).expect("write endpoint ca");
        let mut endpoint = start_upstream_https(ca, leaf, case.response_body.as_bytes()).await;
        let base_url = format!("https://{LOOPBACK_UPSTREAM_HOST}:{}", endpoint.addr.port());

        let mut env: Vec<(&str, std::ffi::OsString)> = vec![
            ("AH_LLM_API_PROXY_BIN", proxy.clone().into_os_string()),
            ("AH_CMDTRACE_SHIM_PATH", shim.clone().into_os_string()),
            ("ANTHROPIC_BASE_URL", base_url.clone().into()),
            // The wrapper trusts the endpoint's CA to forward to it.
            (
                "AH_REQUEST_CAPTURE_UPSTREAM_CA_CERT",
                ca_path.clone().into_os_string(),
            ),
            // Hermetic: the production route's origin is not resolved.
            ("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".into()),
        ];
        if !captured {
            env.push(("AH_REQUEST_CAPTURE", "0".into()));
            // Uncaptured, the stand-in talks to the endpoint itself and
            // trusts its CA where it would trust the MITM's.
            env.push(("AH_RAW_TLS_MITM_CA_CERT", ca_path.clone().into_os_string()));
        }
        let label = if captured {
            "own-endpoint"
        } else {
            "own-endpoint-control"
        };
        let launch = run_recorded_host_home_launch(
            &ah,
            &STAND_IN_CLAUDE,
            label,
            &env,
            &["LLM_API_PROXY"],
            Some(&helper),
        )
        .await;
        let context = format!("captured={captured}; log={}", launch.log_path.display());

        let mut heads = Vec::new();
        for _ in 0..2 {
            let (request, _) = endpoint
                .receive_request()
                .await
                .unwrap_or_else(|error| panic!("{error}; {context}"));
            heads.push(request.head);
        }
        assert!(
            heads.iter().any(|head| head.starts_with("POST /v1/messages HTTP/1.1")),
            "the inference request reached the launch's own endpoint: {heads:?}; {context}"
        );
        assert!(
            heads
                .iter()
                .any(|head| head.starts_with("POST /agent-harbor/non-llm-probe HTTP/1.1")),
            "the probe reached the launch's own endpoint too: {heads:?}; {context}"
        );

        let llm_events = llm_request_events(&launch.events);
        if captured {
            assert_eq!(
                monitoring_capabilities(&launch.events)["llm_request_capture"],
                true,
                "an own-endpoint launch is captured by default; {context}"
            );
            assert_eq!(
                llm_events.len(),
                1,
                "one LlmRequest, the inference; {context}"
            );
            let usage = llm_events[0]
                .usage
                .as_ref()
                .unwrap_or_else(|| panic!("the LlmRequest carries no token usage; {context}"));
            assert_token_usage(case, usage);
        } else {
            assert!(
                llm_events.is_empty(),
                "capture off records nothing; {context}"
            );
        }
    }
}

/// HL24 for an agent redirected at the network (`specs/LLM-Request-Capture.md`
/// § "When capture runs", second bullet: "the launch's route covers the
/// endpoint's host and port, with the endpoint as the upstream … A plain-HTTP
/// endpoint, such as a local backend, is proxied the same way"): a Codex
/// launch whose `OPENAI_BASE_URL` names a plain-HTTP endpoint on loopback,
/// with no capture variable set, sends its inference request through the
/// capture proxy's environment proxy (the loopback bypass no longer covers
/// the endpoint); the request reaches the endpoint and is recorded as one
/// token-bearing `LlmRequest`. The same launch with `AH_REQUEST_CAPTURE=0`
/// reaches the endpoint directly and records none (the control).
#[cfg(unix)]
#[tokio::test]
async fn own_plain_http_endpoint_of_a_network_agent_is_captured() {
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let client = https_origin_client_path().with_file_name("proxied_http_client");
    let case = TRANSPARENT_AHR_CASES
        .iter()
        .find(|case| case.agent == "codex")
        .copied()
        .expect("the codex capture case");

    for captured in [true, false] {
        let (endpoint, mut heads, endpoint_task) =
            start_plain_http_endpoint(case.response_body).await;
        let mut env: Vec<(&str, std::ffi::OsString)> = vec![
            ("AH_LLM_API_PROXY_BIN", proxy.clone().into_os_string()),
            ("AH_CMDTRACE_SHIM_PATH", shim.clone().into_os_string()),
            ("OPENAI_BASE_URL", format!("http://{endpoint}/v1").into()),
            // Hermetic: the production routes' origins are not resolved.
            ("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".into()),
        ];
        if !captured {
            env.push(("AH_REQUEST_CAPTURE", "0".into()));
        }
        let label = if captured {
            "own-plain-endpoint"
        } else {
            "own-plain-endpoint-control"
        };
        let launch = run_recorded_launch(
            &ah,
            &STAND_IN_CODEX,
            label,
            &env,
            // An inherited proxy would carry the control's request elsewhere.
            &[
                "LLM_API_PROXY",
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "ALL_PROXY",
                "all_proxy",
                "NO_PROXY",
                "no_proxy",
            ],
            StandInTraffic::ProxiedCodex(&client),
            false,
        )
        .await;
        let context = format!("captured={captured}; log={}", launch.log_path.display());

        let head = timeout(Duration::from_secs(10), heads.recv())
            .await
            .unwrap_or_else(|_| panic!("the endpoint received no request; {context}"))
            .expect("endpoint channel");
        assert!(
            head.starts_with("POST /v1/responses HTTP/1.1"),
            "the inference request reached the launch's own endpoint: {head}; {context}"
        );
        endpoint_task.abort();

        let llm_events = llm_request_events(&launch.events);
        if captured {
            assert_eq!(
                monitoring_capabilities(&launch.events)["llm_request_capture"],
                true,
                "an own-endpoint launch is captured by default; {context}"
            );
            assert_eq!(
                llm_events.len(),
                1,
                "one LlmRequest, the inference; {context}"
            );
            let usage = llm_events[0]
                .usage
                .as_ref()
                .unwrap_or_else(|| panic!("the LlmRequest carries no token usage; {context}"));
            assert_token_usage(case, usage);
        } else {
            assert!(
                llm_events.is_empty(),
                "capture off records nothing; {context}"
            );
        }
    }
}

/// A **sandboxed** launch's captured requests reach the recorder
/// (`specs/LLM-Request-Capture.md` § "The notification sink").
///
/// The capture wrapper runs inside the Linux local sandbox, which carries the
/// recorder's endpoint directories read-only, so it cannot bind the
/// notification socket the recorder connects to; before the sink, the session
/// recorded no `LlmRequest` and superseded its capability with the degraded
/// profile. The capture now connects to the recorder's sink instead.
///
/// The backend listens on the host's loopback. A captured launch's route
/// target there is a necessary service of the session
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7): the launch has the
/// capture reach it through the sandbox's uplink.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandboxed_capture_reaches_the_recorder_through_the_notification_sink() {
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let client = https_origin_client_path();
    let case = TRANSPARENT_AHR_CASES
        .iter()
        .find(|case| case.agent == "claude")
        .copied()
        .expect("the claude capture case");
    let (backend_addr, mut backend_rx) = start_backend_http(case.response_body.as_bytes()).await;
    // The upstream is never reached: only the inference request is sent, and
    // the route sends it to the backend.
    let route = format!(
        "{}=https://{LOOPBACK_UPSTREAM_HOST}:9,backend=http://{backend_addr}",
        case.origin_host
    );

    let launch = run_recorded_launch(
        &ah,
        &STAND_IN_CLAUDE,
        "sandboxed-capture",
        &[
            ("AH_LLM_API_PROXY_BIN", proxy.into_os_string()),
            ("AH_CMDTRACE_SHIM_PATH", shim.into_os_string()),
            ("AH_REQUEST_CAPTURE_ROUTES", route.into()),
            ("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".into()),
        ],
        &["LLM_API_PROXY"],
        StandInTraffic::InferenceOnly(&client),
        true,
    )
    .await;
    let context = format!("log={}", launch.log_path.display());

    let served = timeout(OBSERVE_TIMEOUT, backend_rx.recv())
        .await
        .unwrap_or_else(|_| panic!("the inference request never reached the backend; {context}"))
        .expect("backend channel");
    assert!(
        served.head.starts_with("POST /v1/messages HTTP/1.1"),
        "the backend is sent the inference request: {:?}; {context}",
        served.head
    );
    let llm_events = llm_request_events(&launch.events);
    assert_eq!(
        llm_events.len(),
        1,
        "the sandboxed capture's request reaches the recorder; {context}"
    );
    let usage = llm_events[0]
        .usage
        .as_ref()
        .unwrap_or_else(|| panic!("the LlmRequest carries no token usage; {context}"));
    assert_token_usage(case, usage);
    let monitoring = monitoring_capabilities(&launch.events);
    assert_eq!(
        monitoring["llm_request_capture"], true,
        "a sandboxed capture that reached the recorder is not degraded; {context}"
    );
    assert_eq!(monitoring["event_fusion"], "full", "{context}");
    assert_eq!(
        monitoring["transport"], "transparent-mitm-or-proxy",
        "{context}"
    );
    // LLM-Traffic-Sources M3: the wrapper's declaration reaches the recorder
    // through the sink too.
    assert_eq!(
        sources_declaration(&launch.events).session_events.capture,
        "local-mitm",
        "{context}"
    );
    // The capture runs in the sandbox and writes into the capture root of the
    // host. This launch's root is below `/tmp`, which the sandbox covers, so
    // the launch has to mount the capture directory. Without the mount its
    // files stay in the sandbox and are gone with it, and no later launch can
    // find or bound them (LRC-AREQ8, LRC-AREQ9).
    assert!(
        matches!(launch.capture_logs.as_slice(), [log] if log.contains(r#""path":"/v1/messages""#)),
        "the sandboxed capture writes its log into the launch's capture root: {:?}; {context}",
        launch.capture_logs
    );
}

/// Write a Claude stand-in at `dir/claude` that runs `fake` with its
/// arguments (keeping the fake's logs and version output), and then, for a
/// launch given `ANTHROPIC_BASE_URL`, sends one request for each of `paths` to
/// that URL with `sender`, trusting only the MITM CA the capture wrapper
/// provides (`AH_RAW_TLS_MITM_CA_CERT`).
#[cfg(unix)]
fn write_request_sending_stand_in(
    dir: &Path,
    fake: &Path,
    sender: &Path,
    paths: &[&str],
) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::create_dir_all(dir).expect("create sender stand-in dir");
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
    let script = format!(
        r#"#!/bin/sh
{fake} "$@" || exit $?
case " $* " in *" --version "*|*" -v "*) exit 0 ;; esac
[ -n "${{ANTHROPIC_BASE_URL:-}}" ] || exit 0
addr=${{ANTHROPIC_BASE_URL#https://}}
addr=${{addr%%/*}}
exec {sender} "$addr" 127.0.0.1 "${{AH_RAW_TLS_MITM_CA_CERT:?no MITM CA}}" {paths}
"#,
        fake = quote(fake),
        sender = quote(sender),
        paths = paths.join(" "),
    );
    let path = dir.join("claude");
    std::fs::write(&path, script).expect("write sender stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make sender stand-in executable");
    path
}

#[cfg(not(unix))]
fn write_request_sending_stand_in(
    _dir: &Path,
    fake: &Path,
    _sender: &Path,
    _paths: &[&str],
) -> PathBuf {
    fake.to_path_buf()
}

/// Write a Codex stand-in at `dir/codex` that runs `fake` with its
/// arguments, and then, for a launch given `OPENAI_BASE_URL`, POSTs one
/// request to `<OPENAI_BASE_URL>/responses` with `client`, which goes through
/// whatever environment proxy the launch was given, as Codex's own client
/// does.
#[cfg(unix)]
fn write_proxied_codex_stand_in(dir: &Path, fake: &Path, client: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::create_dir_all(dir).expect("create sender stand-in dir");
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
    let script = format!(
        r#"#!/bin/sh
{fake} "$@" || exit $?
case " $* " in *" --version "*|*" -v "*) exit 0 ;; esac
[ -n "${{OPENAI_BASE_URL:-}}" ] || exit 0
exec {client} "${{OPENAI_BASE_URL%/}}/responses"
"#,
        fake = quote(fake),
        client = quote(client),
    );
    let path = dir.join("codex");
    std::fs::write(&path, script).expect("write sender stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make sender stand-in executable");
    path
}

#[cfg(not(unix))]
fn write_proxied_codex_stand_in(_dir: &Path, fake: &Path, _client: &Path) -> PathBuf {
    fake.to_path_buf()
}

/// A plain-HTTP endpoint on loopback that answers each request with `body`
/// and reports each request's head on the returned channel.
async fn start_plain_http_endpoint(
    body: &'static str,
) -> (SocketAddr, mpsc::UnboundedReceiver<String>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind plain endpoint");
    let addr = listener.local_addr().expect("plain endpoint address");
    let (heads, received) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let heads = heads.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut chunk = [0_u8; 4096];
                // The head, then as much body as it announces.
                let complete = loop {
                    let Ok(read) = stream.read(&mut chunk).await else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    seen.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&seen).to_string();
                    let Some(end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if seen.len() >= end + 4 + length {
                        break text[..end].to_string();
                    }
                };
                let _ = heads.send(complete);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (addr, received, task)
}

async fn run_transparent_ahr_case(
    case: AhrCaptureCase,
    ah: &Path,
    proxy: &Path,
    helper: &Path,
    shim: &Path,
) {
    let temp = tempdir().expect("tempdir");
    let out_dir = temp.path().join(format!("mitm-{}", case.agent));
    let ahr_path = temp.path().join(format!("{}.ahr", case.agent));
    let socket_path = temp.path().join(format!("{}.sock", case.agent));
    let log_path = unique_test_log(&format!("transparent-capture-{}", case.agent));

    let upstream_ca =
        generate_ca(&format!("agent-harbor-{}-upstream-ca", case.agent)).expect("generate ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &[LOOPBACK_UPSTREAM_HOST.to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join(format!("{}-upstream-ca.pem", case.agent));
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let origin_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin sentinel");
    let origin_addr = origin_listener.local_addr().expect("origin local addr");
    let origin_task = tokio::spawn(capture_origin_connect(origin_listener));

    let mut upstream = start_upstream_https(
        upstream_ca,
        upstream_leaf,
        br#"{"ok":true,"source":"provider-upstream"}"#,
    )
    .await;
    let (backend_addr, mut backend_rx) = start_backend_http(case.response_body.as_bytes()).await;

    let route = format!(
        "{}=https://{}:{},backend=http://127.0.0.1:{}",
        case.origin_host,
        LOOPBACK_UPSTREAM_HOST,
        upstream.addr.port(),
        backend_addr.port()
    );

    let mut cmd = Command::new(ah);
    clear_enclosing_session_env(&mut cmd);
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
        .arg(format!("transparent-capture-{}", case.agent))
        .arg("--cols")
        .arg("120")
        .arg("--rows")
        .arg("40")
        .arg("--")
        .arg(proxy)
        .arg("raw-tls-mitm-launch")
        .arg("--origin")
        .arg(origin_addr.to_string())
        .arg("--out-dir")
        .arg(&out_dir)
        .arg("--route")
        .arg(route)
        .arg("--upstream-ca-cert")
        .arg(&upstream_ca_path)
        .arg("--notification-socket")
        .arg(&socket_path)
        .arg("--shim")
        .arg(shim)
        .arg("--inject-curl-ca")
        .arg("--")
        .arg(helper)
        .arg(origin_addr.to_string())
        .arg(case.origin_host)
        .arg("-")
        .arg("/agent-harbor/non-llm-probe")
        .arg(case.request_path)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0");
    apply_isolated_agent_harbor_env(&mut cmd, temp.path());

    let output = timeout(RECORD_TIMEOUT, cmd.output())
        .await
        .unwrap_or_else(|_| panic!("transparent AHR case {} timed out", case.agent))
        .unwrap_or_else(|error| panic!("run transparent AHR case {}: {error}", case.agent));
    write_command_log(&log_path, &output);
    assert!(
        output.status.success(),
        "transparent AHR case {} failed; log={} size={} bytes",
        case.agent,
        log_path.display(),
        file_size(&log_path)
    );

    let (upstream_request, rejected_tls) =
        upstream.receive_request().await.unwrap_or_else(|error| {
            panic!(
                "{} upstream pass-through failed: {error}; log={}",
                case.agent,
                log_path.display()
            )
        });
    for rejection in rejected_tls {
        append_fixture_log(&log_path, &format!("rejected_tls={rejection}\n"));
    }
    assert!(
        upstream_request.head.starts_with("POST /agent-harbor/non-llm-probe HTTP/1.1"),
        "{} non-LLM request was not forwarded to the provider-shaped upstream: {}",
        case.agent,
        upstream_request.head
    );

    let backend = timeout(OBSERVE_TIMEOUT, backend_rx.recv())
        .await
        .unwrap_or_else(|_| panic!("{} backend inference request timed out", case.agent))
        .unwrap_or_else(|| panic!("{} backend inference channel closed", case.agent));
    assert!(
        backend.head.starts_with(&format!("POST {} HTTP/1.1", case.request_path)),
        "{} inference request was not routed to the custom backend: {}",
        case.agent,
        backend.head
    );
    assert!(
        String::from_utf8_lossy(&backend.body).contains("shim-mitm-test-model"),
        "{} backend request body did not preserve the child request payload",
        case.agent
    );

    let origin_seen = origin_task.await.expect("origin sentinel task");
    assert_eq!(
        origin_seen, None,
        "{} child connected to the original origin instead of the MITM listener",
        case.agent
    );

    let events = session_events_from_ahr(&ahr_path);
    let monitoring = monitoring_capabilities(&events);
    assert_eq!(
        monitoring["enabled"], true,
        "{} monitoring capability should be enabled",
        case.agent
    );
    assert_eq!(
        monitoring["llm_request_capture"], true,
        "{} monitoring capability should advertise request capture",
        case.agent
    );
    assert_eq!(
        monitoring["event_fusion"], "full",
        "{} monitoring capability should advertise full event fusion",
        case.agent
    );

    let llm_events = llm_request_events(&events);
    assert_eq!(
        llm_events.len(),
        1,
        "{} should record exactly one LLM request; non-LLM pass-through must not emit one",
        case.agent
    );
    let event = llm_events[0];
    assert_eq!(event.model.as_slice(), b"shim-mitm-test-model");
    assert_eq!(event.message_count, 1);
    assert!(
        event.response_summary.windows(2).any(|window| window == b"hi"),
        "{} LLM request summary should include backend response text",
        case.agent
    );
    let usage = event
        .usage
        .as_ref()
        .unwrap_or_else(|| panic!("{} LLM request should carry token usage", case.agent));
    assert_token_usage(case, usage);
}

async fn start_upstream_https(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
    response_body: &[u8],
) -> UpstreamHttpsFixture {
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
    let (tx, events) = mpsc::channel(8);

    let accept_task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((stream, peer)) = accepted else {
                        return;
                    };
                    let acceptor = acceptor.clone();
                    let body = body.clone();
                    let tx = tx.clone();
                    connections.spawn(async move {
                        let mut stream = match acceptor.accept(stream).await {
                            Ok(stream) => stream,
                            Err(error) => {
                                let _ = tx
                                    .send(UpstreamEvent::RejectedTls(format!(
                                        "peer={peer} error={error}"
                                    )))
                                    .await;
                                return;
                            }
                        };
                        let (head, request_body) = read_http_request(&mut stream).await;
                        if tx
                            .send(UpstreamEvent::Request(ObservedRequest {
                                head,
                                body: request_body,
                            }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        write_http_response(&mut stream, 200, b"OK", &body).await;
                    });
                }
                Some(_) = connections.join_next(), if !connections.is_empty() => {
                    // Completed handlers are reaped here; dropping this JoinSet
                    // aborts any remaining connection when the fixture stops.
                }
            }
        }
    });

    UpstreamHttpsFixture {
        addr,
        events,
        accept_task,
    }
}

async fn capture_origin_connect(listener: TcpListener) -> Option<Vec<u8>> {
    let accept = async move {
        let (mut stream, _) = listener.accept().await.ok()?;
        let mut data = [0_u8; 64];
        let read = stream.read(&mut data).await.ok()?;
        Some(data[..read].to_vec())
    };

    timeout(ORIGIN_ACCEPT_TIMEOUT, accept).await.ok().flatten()
}

fn assert_token_usage(case: AhrCaptureCase, usage: &TokenUsage) {
    assert_eq!(
        usage.source,
        TokenUsageSource::ProxyResponse,
        "{} token usage should be sourced from proxy response",
        case.agent
    );
    assert_eq!(usage.input_tokens, Some(case.expected_input_tokens));
    assert_eq!(usage.output_tokens, Some(case.expected_output_tokens));
    assert_eq!(usage.total_tokens, Some(case.expected_total_tokens));
    assert!(
        usage.raw_provider_usage_json.as_ref().is_some_and(|raw| {
            String::from_utf8_lossy(raw).contains(&case.expected_input_tokens.to_string())
        }),
        "{} raw provider usage JSON should be preserved",
        case.agent
    );
    if case.agent == "gemini" {
        assert!(
            usage
                .modality_details
                .iter()
                .any(|detail| detail.phase == TokenUsagePhase::Input
                    && detail.modality.as_slice() == b"TEXT"
                    && detail.tokens == case.expected_input_tokens),
            "Gemini modality token details should be preserved"
        );
        assert_eq!(usage.cached_content_tokens, Some(3));
        assert_eq!(usage.output_thoughts_tokens, Some(2));
    }
    if case.agent == "claude" {
        assert_eq!(usage.cache_read_input_tokens, Some(3));
        assert_eq!(usage.cache_creation_input_tokens, Some(2));
    }
    if case.agent == "opencode" {
        assert_eq!(usage.server_web_search_requests, Some(1));
    }
}

fn unique_test_log(test_name: &str) -> PathBuf {
    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/transparent-capture-ahr");
    std::fs::create_dir_all(&log_dir).expect("create transparent capture test log directory");
    let id = NEXT_TEST_LOG_ID.fetch_add(1, Ordering::Relaxed);
    let path = log_dir.join(format!("{test_name}-{}-{id}.log", std::process::id()));
    std::fs::write(&path, format!("test={test_name}\n"))
        .expect("create unique transparent capture test log");
    path
}
