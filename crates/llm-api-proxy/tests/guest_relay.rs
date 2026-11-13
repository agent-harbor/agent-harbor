// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guest relay: the per-session relay a devcontainer or VM guest is
//! served through (RLP-AREQ5, `specs/Remote-LLM-Proxy-Launch.md` § Devcontainer
//! and VM guests, decisions Q63 and Q64).
//!
//! Each test runs the real `llm-api-proxy serve-remote` on a loopback port
//! (its own state directory and CA, a temporary registry holding the fake
//! proxy-host key) and binds real guest relays in-process with the production
//! `DeviceRelay::bind_for_guest`, one per capture session, as `ah` does for
//! each guest session. The guest's agent is the `remote-proxy-probe-agent`
//! binary, given only what a guest is given: `HTTPS_PROXY` with the session's
//! guest key (`relay::guest_proxy_env`) and the CA certificate. What the
//! proxy served under which session is read from its per-session capture log;
//! what reached the provider from the provider. None of it is the relay
//! reporting on itself.
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server that `serve-remote`
//!   routes `api.anthropic.com` to. Justification: external determinism, no
//!   metered or credentialed calls to a real provider.
//! - **Probe agent.** `remote-proxy-probe-agent` stands in for the guest's
//!   agent CLI. Justification: the property under test is which session a
//!   guest connection is served under, and a real CLI would need a real
//!   provider.
//! - **Static device-token verifier** (`--device-tokens`), as in
//!   `tests/device_relay.rs`; the server verifier is covered end to end in
//!   `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`.
//!
//! Every key and token here is a fake test value.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "support/remote_proxy.rs"]
mod support;

use llm_api_proxy::remote::relay::{
    self, DeviceRelay, GuestAccessKey, RelayCredential, RelayHandle, RelayTarget,
};
use serde_json::Value;
use support::*;

const PLACEHOLDER: &str = "ah-proxy-managed";
const PROBE_DEADLINE: Duration = Duration::from_secs(60);

/// The capture session's `requests.jsonl` line count: one line per request
/// the proxy served under that session.
fn served_requests(setup: &ProxySetup, capture_session_id: &str) -> usize {
    std::fs::read_to_string(
        setup
            .state_dir
            .join("capture-sessions")
            .join(capture_session_id)
            .join("requests.jsonl"),
    )
    .map(|text| text.lines().filter(|line| !line.trim().is_empty()).count())
    .unwrap_or(0)
}

/// Open a Claude capture session for [`VALID_TOKEN`].
async fn open_session(
    proxy: &ProxyProcess,
    setup: &ProxySetup,
    ah_session: &str,
    log: &mut TestLog,
) -> String {
    let response = open_capture_session(
        proxy.addr(),
        &setup.ca_pem(),
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": ah_session, "agent": "claude" }),
    )
    .await;
    log.check(
        response.status == 201,
        format!("capture session opened: {}", response.body_text()),
    );
    capture_session_id(&response)
}

/// A guest relay for `capture_session_id`, as `ah` binds one per guest
/// session.
async fn guest_relay(
    proxy: &ProxyProcess,
    setup: &ProxySetup,
    capture_session_id: &str,
    key: &GuestAccessKey,
) -> RelayHandle {
    let url = ah_config_types::llm_proxy::LlmProxyUrl::parse(&format!(
        "https://{PUBLIC_NAME}:{}",
        proxy.addr().port()
    ))
    .expect("proxy URL");
    let relay = DeviceRelay::bind_for_guest(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        RelayTarget {
            url,
            ca_pem: setup.ca_pem(),
            credential: RelayCredential::new(
                capture_session_id.to_string(),
                VALID_TOKEN.to_string(),
            )
            .expect("credential"),
            dial: None,
        },
        &[] as &[&str],
        key.clone(),
    )
    .await
    .expect("bind the guest relay");
    relay.spawn().expect("serve the guest relay")
}

/// Run the probe as a guest agent with `https_proxy`, trusting only the
/// proxy's CA; its report.
async fn probe(work: &Path, setup: &ProxySetup, https_proxy: &str, log: &mut TestLog) -> Value {
    let home = work.join(format!("guest-home-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&home).expect("guest home");
    let report_path = home.join("probe-report.json");
    let mut command = Command::new(env!("CARGO_BIN_EXE_remote-proxy-probe-agent"));
    command
        .arg("--report")
        .arg(&report_path)
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("HTTPS_PROXY", https_proxy)
        .env("NODE_EXTRA_CA_CERTS", setup.state_dir.join("ca.pem"))
        .env("ANTHROPIC_API_KEY", PLACEHOLDER)
        .stdin(Stdio::null());
    let output = tokio::task::spawn_blocking(move || command.reliable_output());
    let output = timeout(PROBE_DEADLINE, output)
        .await
        .unwrap_or_else(|_| log.fail("the probe did not finish"))
        .expect("join")
        .expect("run the probe");
    log.line(format!(
        "probe exited {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    let report = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    log.line(format!("probe report: {}", report["request"]));
    report
}

/// The `HTTPS_PROXY` a guest of `relay` gets with `key`.
fn proxy_url(relay: &RelayHandle, key: &GuestAccessKey) -> String {
    relay::guest_proxy_env("127.0.0.1", relay.local_addr().port(), key)
        .into_iter()
        .find(|(name, _)| *name == "HTTPS_PROXY")
        .map(|(_, value)| value)
        .expect("HTTPS_PROXY")
}

/// `CONNECT api.anthropic.com:443` to `relay` with `auth`; the response's
/// status and the open stream.
async fn raw_connect(relay: &RelayHandle, auth: Option<String>) -> (u16, TcpStream) {
    let mut tcp = TcpStream::connect(relay.local_addr()).await.expect("connect to the relay");
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    tcp.write_all(
        format!("CONNECT {PROVIDER_HOST}:443 HTTP/1.1\r\nHost: {PROVIDER_HOST}:443\r\n{auth}\r\n")
            .as_bytes(),
    )
    .await
    .expect("write CONNECT");
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, tcp.read(&mut byte)).await.expect("head timed out") {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    let status = String::from_utf8_lossy(&head)
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    (status, tcp)
}

fn guest_basic(key: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("ah-guest:{key}"))
    )
}

/// Decision Q64: a connection on guest A's relay is served under A's capture
/// session and only with A's key; B's key, no key, or the device token
/// presented as a key are refused there and serve nothing under any session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guest_relay_serves_only_its_own_session_and_key() {
    let mut log = TestLog::new("a_guest_relay_serves_only_its_own_session_and_key");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "guest-relay").await;
    let session_a = open_session(&proxy, &setup, "guest-a", &mut log).await;
    let session_b = open_session(&proxy, &setup, "guest-b", &mut log).await;
    let key_a = GuestAccessKey::generate().expect("key A");
    let key_b = GuestAccessKey::generate().expect("key B");
    let relay_a = guest_relay(&proxy, &setup, &session_a, &key_a).await;
    let relay_b = guest_relay(&proxy, &setup, &session_b, &key_b).await;

    // ---- vacuity guard: guest A is served, under session A ----
    let report = probe(work.path(), &setup, &proxy_url(&relay_a, &key_a), &mut log).await;
    log.check(
        report["request"]["status"] == 200,
        format!("guest A's request was served: {}", report["request"]),
    );
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the provider saw the proxy-host key, so the request went through the proxy",
    );
    log.check(
        served_requests(&setup, &session_a) == 1 && served_requests(&setup, &session_b) == 0,
        "the request was served under guest A's session only",
    );

    // ---- A's relay refuses B's key, no key and the device token ----
    let refused = [
        ("guest B's key", Some(guest_basic(key_b.expose()))),
        ("no key", None),
        ("the device token", Some(guest_basic(VALID_TOKEN))),
        (
            "the device credential",
            Some(basic(&session_a, VALID_TOKEN)),
        ),
    ];
    for (what, auth) in refused {
        let (status, _) = raw_connect(&relay_a, auth).await;
        log.check(
            status == 407,
            format!("guest A's relay answers {what} 407, not {status}"),
        );
    }
    let report = probe(work.path(), &setup, &proxy_url(&relay_a, &key_b), &mut log).await;
    log.check(
        report["request"]["status"].is_null()
            && report["request"]["error"].as_str().is_some_and(|error| error.contains("407")),
        format!(
            "a guest with B's key is refused at A's relay: {}",
            report["request"]
        ),
    );
    log.check(
        served_requests(&setup, &session_a) == 1 && served_requests(&setup, &session_b) == 0,
        "no refused connection was served under any session",
    );
    log.check(
        provider.drain().is_empty(),
        "no refused connection reached the provider",
    );

    // ---- negative control: B's relay with B's key is served under B ----
    let report = probe(work.path(), &setup, &proxy_url(&relay_b, &key_b), &mut log).await;
    log.check(
        report["request"]["status"] == 200,
        format!("guest B's request was served: {}", report["request"]),
    );
    log.check(
        served_requests(&setup, &session_a) == 1 && served_requests(&setup, &session_b) == 1,
        "guest B's request was served under guest B's session",
    );
}

/// Teardown: once a guest session's relay is shut down its endpoint is gone
/// (no listener) and a tunnel it carried is closed; another guest's relay
/// keeps serving.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guest_relay_is_gone_after_its_session_ends() {
    let mut log = TestLog::new("a_guest_relay_is_gone_after_its_session_ends");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "guest-relay-teardown").await;
    let session_a = open_session(&proxy, &setup, "guest-a", &mut log).await;
    let session_b = open_session(&proxy, &setup, "guest-b", &mut log).await;
    let key_a = GuestAccessKey::generate().expect("key A");
    let key_b = GuestAccessKey::generate().expect("key B");
    let relay_a = guest_relay(&proxy, &setup, &session_a, &key_a).await;
    let relay_b = guest_relay(&proxy, &setup, &session_b, &key_b).await;
    let addr_a = relay_a.local_addr();
    let url_a = proxy_url(&relay_a, &key_a);

    // ---- vacuity guard: an open tunnel through A ----
    let (status, mut tunnel) = raw_connect(&relay_a, Some(guest_basic(key_a.expose()))).await;
    log.check(status == 200, format!("guest A's tunnel opened: {status}"));

    relay_a.shutdown().await;

    let mut buffer = [0_u8; 16];
    let read = timeout(STEP_TIMEOUT, tunnel.read(&mut buffer))
        .await
        .unwrap_or_else(|_| log.fail("the tunnel stayed open after the session ended"));
    log.check(
        matches!(read, Ok(0) | Err(_)),
        format!("the open tunnel was closed with the session: {read:?}"),
    );
    log.check(
        TcpStream::connect(addr_a).await.is_err(),
        "nothing listens at guest A's endpoint any more",
    );
    let report = probe(work.path(), &setup, &url_a, &mut log).await;
    log.check(
        report["request"]["status"].is_null(),
        format!(
            "guest A's proxy URL serves nothing after the session: {}",
            report["request"]
        ),
    );
    log.check(
        served_requests(&setup, &session_a) == 0,
        "nothing was served under guest A's session",
    );

    // ---- negative control: B still serves ----
    let report = probe(work.path(), &setup, &proxy_url(&relay_b, &key_b), &mut log).await;
    log.check(
        report["request"]["status"] == 200,
        format!("guest B is still served: {}", report["request"]),
    );
    log.check(
        served_requests(&setup, &session_b) == 1,
        "guest B's request was served under its session",
    );
}
