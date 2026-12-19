// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote proxy credential injection and capture sessions
//! (`specs/Remote-LLM-Proxy.md` § The proxy service, "Upstream credentials";
//! milestone M2 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with its own state directory, and talks to it
//! over real sockets with real TLS: TLS to the listener, then `CONNECT` with a
//! nested TLS session (HTTP/1.1, HTTP/2 or a WebSocket upgrade) or a
//! base-URL request (`/p/<host>/...`). The proxy host's credential registry
//! is a real temporary `ah-credentials` registry (`--credentials-dir`), its
//! default accounts a real configuration file (`--credentials-config`).
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server (a throwaway CA and a
//!   `localhost` leaf) stands in for the provider hosts the proxy routes to
//!   it (`--route HOST=https://localhost:<port>`, trusted through
//!   `--upstream-ca-cert`). It records every request head and body it
//!   receives and counts accepted TCP connections. Justification: external
//!   determinism and no metered or credentialed calls to a real provider; the
//!   recorded headers are what proves which credential reached "the
//!   provider", and the connection count proves that a refused request never
//!   caused an upstream connection.
//! - **Plaintext WebSocket simulator.** The same simulator without TLS,
//!   routed with `http://` for the one host whose WebSocket upgrade is
//!   tested: the MITM's WebSocket upstream client trusts only the public web
//!   PKI, not `--upstream-ca-cert`. Justification as above.
//! - **Static device-token verifier.** Device tokens are throwaway values in
//!   the static token file (`--device-tokens`); the server-introspection
//!   verifier is covered in M3.
//!
//! Every key, token and account in these tests is a fake test value.

#[path = "support/remote_proxy.rs"]
mod support;

use support::*;

const AGENT_KEY: &str = "sk-agent-supplied-fake-key-0f4e2a";
const PLACEHOLDER: &str = "ah-proxy-managed";
const ALPHA_KEY: &str = "sk-ant-api03-fake-alpha-account-key";
const BETA_KEY: &str = "sk-ant-api03-fake-beta-account-key";
const GEMINI_KEY: &str = "fake-gemini-proxy-host-account-key";
const ROTATING_ACCESS: &str = "sk-ant-oat01-fake-rotating-access-token";
const ROTATING_REFRESH: &str = "sk-ant-ort01-fake-rotating-refresh-token";
const OTHER_TOKEN: &str = "ahpx_test_second_device_token_0003";
const OTHER_DEVICE_ID: &str = "test-device-2";
const GEMINI_HOST: &str = "generativelanguage.googleapis.com";
const CHATGPT_HOST: &str = "chatgpt.com";
const REQUEST_BODY: &str = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;

/// A POST with arbitrary extra headers (`name: value` lines).
fn post_with(path: &str, host: &str, auth: Option<&str>, headers: &[(&str, &str)]) -> String {
    let auth = auth
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    let extra: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\n{auth}{extra}content-length: {}\r\n\r\n{REQUEST_BODY}",
        REQUEST_BODY.len()
    )
}

/// Send `CONNECT target` and return the answer. A refusal's body is read to
/// the end; on `200` the tunnel is dropped at once and the body is empty, so
/// a wrongly accepted `CONNECT` fails the caller's status assertion instead
/// of waiting for a close that never comes.
async fn connect_answer(addr: SocketAddr, ca_pem: &str, target: &str, auth: &str) -> HttpResponse {
    let mut tls = listener_tls(addr, ca_pem).await.expect("TLS to listener");
    tls.write_all(
        format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: {auth}\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .expect("write CONNECT");
    tls.flush().await.expect("flush CONNECT");
    // The head byte by byte, so no tunnel bytes are consumed.
    let mut raw = Vec::new();
    let mut byte = [0_u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, tls.read(&mut byte))
            .await
            .expect("CONNECT answer timed out")
        {
            Ok(1) => raw.push(byte[0]),
            _ => break,
        }
    }
    if parse_response(&raw).status != 200 {
        let mut chunk = [0_u8; 4096];
        loop {
            match timeout(STEP_TIMEOUT, tls.read(&mut chunk))
                .await
                .expect("refusal body timed out")
            {
                Ok(0) | Err(_) => break,
                Ok(read) => raw.extend_from_slice(&chunk[..read]),
            }
        }
    }
    parse_response(&raw)
}

/// One request through an authenticated `CONNECT` tunnel to `host` over
/// HTTP/1.1; the response.
async fn tunnel_exchange(
    proxy: &ProxyProcess,
    ca_pem: &str,
    host: &str,
    auth: &str,
    request: &str,
) -> HttpResponse {
    let (status, head, tunnel) =
        connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
    assert_eq!(status, 200, "CONNECT {host}: {head:?}");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), ca_pem, host)
        .await
        .expect("TLS inside the tunnel");
    exchange(&mut inner, request.as_bytes()).await
}

/// One HTTP/2 POST with extra headers through an authenticated tunnel to
/// `host`; the status.
async fn tunnel_h2_post(
    proxy: &ProxyProcess,
    ca_pem: &str,
    host: &str,
    auth: &str,
    headers: &[(&str, &str)],
) -> u16 {
    let (status, head, tunnel) =
        connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
    assert_eq!(status, 200, "CONNECT {host}: {head:?}");
    let tls = TlsConnector::from(client_config_with_alpn(ca_pem, b"h2"))
        .connect(
            ServerName::try_from(host.to_string()).expect("server name"),
            tunnel.expect("tunnel"),
        )
        .await
        .expect("h2 TLS inside the tunnel");
    assert_eq!(
        tls.get_ref().1.alpn_protocol(),
        Some(&b"h2"[..]),
        "h2 negotiated"
    );
    let (mut client, connection) = h2::client::handshake(tls).await.expect("h2 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = http::Request::builder()
        .method("POST")
        .uri(format!("https://{host}/v1/messages"))
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(()).expect("h2 request");
    let (response, mut send) = client.send_request(request, false).expect("send h2 request");
    send.send_data(bytes::Bytes::from_static(REQUEST_BODY.as_bytes()), true)
        .expect("send h2 body");
    let response = timeout(STEP_TIMEOUT, response)
        .await
        .expect("h2 response timed out")
        .expect("h2 response");
    let status = response.status().as_u16();
    let mut body = response.into_body();
    while let Some(chunk) = timeout(STEP_TIMEOUT, body.data()).await.expect("h2 body timed out") {
        let chunk = chunk.expect("h2 body chunk");
        let _ = body.flow_control().release_capacity(chunk.len());
    }
    status
}

/// Everything a request could carry a credential in, as text: head (request
/// line with query, headers) and body.
fn observed_text(request: &ObservedRequest) -> String {
    format!(
        "{}\n{}",
        request.head,
        String::from_utf8_lossy(&request.body)
    )
}

/// Wait until `path` holds `lines` lines (the proxy appends a log line after
/// it has answered), then return them.
async fn wait_for_log_lines(log: &mut TestLog, path: &Path, lines: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let current: Vec<String> = text.lines().map(str::to_string).collect();
        if current.len() >= lines {
            // Settle: no further line may arrive for requests not sent.
            sleep(Duration::from_millis(200)).await;
            let text = std::fs::read_to_string(path).unwrap_or_default();
            return text.lines().map(str::to_string).collect();
        }
        if tokio::time::Instant::now() > deadline {
            log.fail(format!(
                "{} holds {} lines, expected {lines}",
                path.display(),
                current.len()
            ));
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// Every file under `dir`, recursively, as text.
fn read_tree(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let text =
                    String::from_utf8_lossy(&std::fs::read(&path).expect("read")).into_owned();
                out.push((path, text));
            }
        }
    }
    out
}

/// Fails if `haystack` contains any of `secrets`. The message names the
/// secret by its position in the list, never by its value.
fn assert_absent(log: &mut TestLog, label: &str, haystack: &str, secrets: &[&str]) {
    for (index, secret) in secrets.iter().enumerate() {
        log.check(
            !haystack.contains(secret),
            format!("{label}: does not contain fake secret #{index}"),
        );
    }
}

#[tokio::test]
async fn remote_injection_replaces_placeholder_and_never_forwards_agent_credential() {
    let mut log = TestLog::new("remote_injection_replaces_placeholder");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut ws_provider = ProviderSim::start_plaintext(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    setup.routes.push(provider.route_arg_for(GEMINI_HOST));
    setup.routes.push(ws_provider.route_arg_for(CHATGPT_HOST));
    setup
        .add_account(
            ah_credentials::AgentSoftware::Gemini,
            "host-gemini",
            serde_json::json!({ "GEMINI_API_KEY": GEMINI_KEY }),
        )
        .await;
    setup.set_default_account("gemini", "host-gemini");
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let claude = proxy.session_auth_for(&ca_pem, "claude").await;
    let gemini = proxy.session_auth_for(&ca_pem, "gemini").await;
    let codex = proxy.session_auth_for(&ca_pem, "codex").await;

    let every_agent_credential: &[(&str, &str)] = &[
        ("Authorization", &format!("Bearer {AGENT_KEY}")),
        ("x-api-key", AGENT_KEY),
        ("x-goog-api-key", AGENT_KEY),
        ("chatgpt-account-id", AGENT_KEY),
        ("OpenAI-Organization", AGENT_KEY),
    ];

    // 1. HTTP/1.1 in a tunnel, carrying only the placeholder.
    let response = tunnel_exchange(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        &claude,
        &post_with(
            "/v1/messages",
            PROVIDER_HOST,
            None,
            &[("x-api-key", PLACEHOLDER)],
        ),
    )
    .await;
    log.check(response.status == 200, "the placeholder request is served");
    // 2. HTTP/1.1 in a tunnel, carrying a fake agent key in every header.
    let response = tunnel_exchange(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        &claude,
        &post_with("/v1/messages", PROVIDER_HOST, None, every_agent_credential),
    )
    .await;
    log.check(response.status == 200, "the agent-key request is served");
    // 3. HTTP/2 in a tunnel.
    let status = tunnel_h2_post(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        &claude,
        every_agent_credential,
    )
    .await;
    log.check(status == 200, "the h2 agent-key request is served");
    // 4. Base-URL mode, with the key in the query too.
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &format!("/p/{PROVIDER_HOST}/v1/messages?key={AGENT_KEY}&beta=true"),
            PUBLIC_NAME,
            Some(&claude),
            every_agent_credential,
        ),
    )
    .await;
    log.check(
        response.status == 200,
        "the base-URL agent-key request is served",
    );
    // 5. Gemini: the key in x-goog-api-key and in ?key=.
    let response = tunnel_exchange(
        &proxy,
        &ca_pem,
        GEMINI_HOST,
        &gemini,
        &post_with(
            &format!("/v1beta/models/test-model:streamGenerateContent?alt=sse&key={AGENT_KEY}"),
            GEMINI_HOST,
            None,
            &[("x-goog-api-key", AGENT_KEY)],
        ),
    )
    .await;
    log.check(
        response.status == 200,
        "the Gemini agent-key request is served",
    );
    // 6. A WebSocket upgrade (the Codex transport) in a tunnel.
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{CHATGPT_HOST}:443"),
        Some(&codex),
    )
    .await;
    assert_eq!(status, 200, "CONNECT {CHATGPT_HOST}: {head:?}");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &ca_pem, CHATGPT_HOST)
        .await
        .expect("TLS inside the tunnel");
    let upgrade = format!(
        "GET /backend-api/codex/responses HTTP/1.1\r\nHost: {CHATGPT_HOST}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer {AGENT_KEY}\r\nchatgpt-account-id: {AGENT_KEY}\r\n\r\n"
    );
    let response = try_exchange(&mut inner, upgrade.as_bytes()).await;
    log.line(format!(
        "websocket: {:?}",
        response.as_ref().map(|r| r.status)
    ));
    log.check(
        response.is_some_and(|response| response.status == 101),
        "the WebSocket upgrade is switched",
    );

    // What the provider saw.
    let mut anthropic_requests = Vec::new();
    for _ in 0..4 {
        anthropic_requests.push(provider.next_request(&mut log).await);
    }
    let gemini_request = provider.next_request(&mut log).await;
    let ws_request = ws_provider.next_request(&mut log).await;
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.drain().is_empty() && ws_provider.drain().is_empty(),
        "the providers saw exactly the requests sent",
    );
    log.check(provider.accepted() == 5, "five provider connections");
    log.check(
        ws_provider.accepted() == 1,
        "one WebSocket provider connection",
    );

    // Vacuity guard: the injected credential is on every request.
    for request in &anthropic_requests {
        log.check(
            request.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
            format!(
                "{}: x-api-key is exactly the proxy host's key",
                request.request_line()
            ),
        );
        for header in [
            "authorization",
            "x-goog-api-key",
            "chatgpt-account-id",
            "openai-organization",
        ] {
            log.check(
                !request.has_header(header),
                format!(
                    "{}: no {header} reaches the Anthropic provider",
                    request.request_line()
                ),
            );
        }
    }
    log.check(
        anthropic_requests[3].target() == "/v1/messages?beta=true",
        "the base-URL request keeps its other query parameters and loses key=",
    );
    log.check(
        gemini_request.header_values("x-goog-api-key") == vec![GEMINI_KEY.to_string()],
        "Gemini: x-goog-api-key is exactly the proxy host's key",
    );
    log.check(
        gemini_request.target() == "/v1beta/models/test-model:streamGenerateContent?alt=sse",
        "Gemini: ?key= is stripped and alt=sse kept",
    );
    log.check(
        ws_request.header_values("authorization") == vec![format!("Bearer {HOST_CODEX_KEY}")],
        "WebSocket: the upgrade carries the proxy host's Codex key",
    );
    log.check(
        !ws_request.has_header("chatgpt-account-id"),
        "WebSocket: the agent's chatgpt-account-id is dropped",
    );

    // Negative control: the agent's key and the placeholder appear nowhere
    // the provider can see.
    for request in anthropic_requests.iter().chain([&gemini_request, &ws_request]) {
        let text = observed_text(request);
        assert_absent(
            &mut log,
            request.request_line(),
            &text,
            &[AGENT_KEY, PLACEHOLDER],
        );
    }
    // Nor do the injected keys or the device token appear in the proxy's
    // own output (RUST_LOG=trace).
    let output = proxy.output();
    assert_absent(
        &mut log,
        "proxy output",
        &output,
        &[
            HOST_CLAUDE_KEY,
            HOST_CODEX_KEY,
            GEMINI_KEY,
            AGENT_KEY,
            VALID_TOKEN,
        ],
    );
}

#[tokio::test]
async fn remote_injection_resolves_account_from_proxy_host_registry() {
    let mut log = TestLog::new("remote_injection_resolves_account");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    for (name, key) in [("alpha", ALPHA_KEY), ("beta", BETA_KEY)] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key }),
            )
            .await;
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    log.check(ALPHA_KEY != BETA_KEY, "the two fake keys differ");

    // Each capture session belongs to its own AH session: a capture session
    // of the same AH session would keep that session's account (Q34).
    let next_session = AtomicUsize::new(0);
    let session = |account: Option<&str>| {
        let ah_session_id = format!("s-{}", next_session.fetch_add(1, Ordering::SeqCst));
        let body = match account {
            Some(account) => serde_json::json!({
                "ah_session_id": ah_session_id, "agent": "claude", "account": account
            }),
            None => serde_json::json!({"ah_session_id": ah_session_id, "agent": "claude"}),
        };
        let addr = proxy.addr();
        let ca_pem = ca_pem.clone();
        async move {
            let response = open_capture_session(addr, &ca_pem, VALID_TOKEN, &body).await;
            assert_eq!(response.status, 201, "{}", response.body_text());
            basic(&capture_session_id(&response), VALID_TOKEN)
        }
    };
    let base_url_key = |auth: String| {
        let addr = proxy.addr();
        let ca_pem = ca_pem.clone();
        async move {
            let response = fetch(
                addr,
                &ca_pem,
                &post_with(
                    &format!("/p/{PROVIDER_HOST}/v1/messages"),
                    PUBLIC_NAME,
                    Some(&auth),
                    &[("x-api-key", PLACEHOLDER)],
                ),
            )
            .await;
            assert_eq!(response.status, 200, "{}", response.body_text());
        }
    };

    // Phase 1: the device selects alpha.
    let alpha = session(Some("alpha")).await;
    base_url_key(alpha.clone()).await;
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![ALPHA_KEY.to_string()],
        "phase 1 injects alpha's key",
    );

    // Phase 2: the selection switches to beta (tunnel and base URL).
    let beta = session(Some("beta")).await;
    let response = tunnel_exchange(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        &beta,
        &post_with(
            "/v1/messages",
            PROVIDER_HOST,
            None,
            &[("x-api-key", PLACEHOLDER)],
        ),
    )
    .await;
    log.check(response.status == 200, "the beta tunnel request is served");
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![BETA_KEY.to_string()],
        "phase 2 injects beta's key",
    );
    // The alpha session is unaffected by the switch.
    base_url_key(alpha).await;
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![ALPHA_KEY.to_string()],
        "the alpha session still injects alpha's key",
    );

    // Phase 3: no account named -> the proxy host selects; its configured
    // default is the preferred account while it has room (decision Q33,
    // `remote_account_selection.rs` covers the cap), re-read when it changes.
    let default = session(None).await;
    base_url_key(default.clone()).await;
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "an unnamed session prefers the host's default",
    );
    setup.set_default_account("claude", "beta");
    let switched = session(None).await;
    base_url_key(switched).await;
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![BETA_KEY.to_string()],
        "the host's changed default applies to the next session",
    );
    let accepted = provider.accepted();
    log.check(accepted == 5, "five requests reached the provider");

    // Negative control: a device with no permitted account is refused before
    // any upstream connection — an agent without any account, or a named
    // account the host does not have.
    for (body, code) in [
        (
            serde_json::json!({"ah_session_id": "s", "agent": "gemini"}),
            "remote_proxy_no_account",
        ),
        (
            serde_json::json!({"ah_session_id": "s", "agent": "claude", "account": "gamma"}),
            "remote_proxy_account_not_found",
        ),
    ] {
        let response = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &body).await;
        log.line(format!(
            "refused session: {} {}",
            response.status,
            response.body_text()
        ));
        log.check(
            response.status == 403 && error_code(&response) == code,
            format!(
                "a session without a permitted account is refused with a final 403 {code} (Q111)"
            ),
        );
    }
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == accepted,
        "the refused selections opened no upstream connection",
    );
}

#[tokio::test]
async fn remote_injection_refuses_rotating_token_account() {
    let mut log = TestLog::new("remote_injection_refuses_rotating_token_account");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let rotating = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": ROTATING_ACCESS,
            "refreshToken": ROTATING_REFRESH,
            "expiresAt": 4_102_444_800_000_u64,
        }
    });
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            "oauth-login",
            rotating.clone(),
        )
        .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // A session selecting the OAuth login is refused at once.
    let response = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({"ah_session_id": "s", "agent": "claude", "account": "oauth-login"}),
    )
    .await;
    log.line(format!(
        "oauth-login session: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(
        response.status == 403
            && error_code(&response) == "remote_proxy_rotating_credential_unsupported",
        "the rotating account is refused with a final 403 remote_proxy_rotating_credential_unsupported",
    );
    assert_absent(
        &mut log,
        "refusal body",
        &response.body_text(),
        &[ROTATING_ACCESS, ROTATING_REFRESH],
    );
    log.check(
        provider.accepted() == 0,
        "the refusal opened no upstream connection",
    );

    // Negative control: a static API key account on the same proxy is served.
    let auth = proxy.session_auth(&ca_pem).await;
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            PUBLIC_NAME,
            Some(&auth),
            &[],
        ),
    )
    .await;
    log.check(response.status == 200, "the static key account is served");
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the static key is injected",
    );

    // The same session's account turns into an OAuth login on the host: the
    // next connection resolves it again and is refused before any dial.
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            HOST_CLAUDE_ACCOUNT,
            rotating,
        )
        .await;
    let accepted = provider.accepted();
    let connect = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        &auth,
    )
    .await;
    log.line(format!(
        "CONNECT: {} {}",
        connect.status,
        connect.body_text()
    ));
    log.check(
        connect.status == 403
            && error_code(&connect) == "remote_proxy_rotating_credential_unsupported",
        "a CONNECT for the now-rotating account is refused 403 with the code",
    );
    let base = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            PUBLIC_NAME,
            Some(&auth),
            &[],
        ),
    )
    .await;
    log.check(
        base.status == 403 && error_code(&base) == "remote_proxy_rotating_credential_unsupported",
        "a base-URL request for the now-rotating account is refused 403 with the code",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == accepted,
        "the refused requests opened no upstream connection",
    );
    assert_absent(
        &mut log,
        "proxy output",
        &proxy.output(),
        &[ROTATING_ACCESS, ROTATING_REFRESH, HOST_CLAUDE_KEY],
    );
}

#[tokio::test]
async fn capture_session_rejected_for_other_devices_token() {
    let mut log = TestLog::new("capture_session_rejected_for_other_devices_token");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    setup.add_device_token(OTHER_TOKEN, OTHER_DEVICE_ID);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let base_url = format!("/p/{PROVIDER_HOST}/v1/messages");

    let response = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({"ah_session_id": "device-a-session", "agent": "claude"}),
    )
    .await;
    log.check(response.status == 201, "device A opens a capture session");
    let session_a = capture_session_id(&response);

    // Device B's valid token with device A's session: refused, on both
    // request forms, before any upstream connection.
    let stolen = basic(&session_a, OTHER_TOKEN);
    let connect = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        &stolen,
    )
    .await;
    log.line(format!(
        "B with A's session, CONNECT: {} {}",
        connect.status,
        connect.body_text()
    ));
    log.check(
        connect.status == 403 && error_code(&connect) == "remote_proxy_capture_session_rejected",
        "CONNECT with another device's capture session is 403",
    );
    let base = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(&base_url, PUBLIC_NAME, Some(&stolen), &[]),
    )
    .await;
    log.check(
        base.status == 403 && error_code(&base) == "remote_proxy_capture_session_rejected",
        "a base-URL request with another device's capture session is 403",
    );
    // Without any capture session a request is not forwarded either.
    let bare = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(&base_url, PUBLIC_NAME, Some(&bearer(OTHER_TOKEN)), &[]),
    )
    .await;
    log.check(
        bare.status == 403 && error_code(&bare) == "remote_proxy_capture_session_required",
        "a request without a capture session is 403",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 0,
        "no refused request opened an upstream connection",
    );

    // Vacuity guard: device A's own token with the same id is accepted.
    let own = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &base_url,
            PUBLIC_NAME,
            Some(&basic(&session_a, VALID_TOKEN)),
            &[],
        ),
    )
    .await;
    log.check(
        own.status == 200,
        "device A's token with its own session is served",
    );
    provider.next_request(&mut log).await;

    // Negative control: device B with its own newly issued session.
    let response = open_capture_session(
        proxy.addr(),
        &ca_pem,
        OTHER_TOKEN,
        &serde_json::json!({"ah_session_id": "device-b-session", "agent": "claude"}),
    )
    .await;
    log.check(
        response.status == 201,
        "device B opens its own capture session",
    );
    let session_b = capture_session_id(&response);
    log.check(session_a != session_b, "the sessions have distinct ids");
    let own = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &base_url,
            PUBLIC_NAME,
            Some(&basic(&session_b, OTHER_TOKEN)),
            &[],
        ),
    )
    .await;
    log.check(own.status == 200, "device B's own session is served");
    provider.next_request(&mut log).await;
    // And the binding is symmetric: A cannot use B's session.
    let reverse = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &base_url,
            PUBLIC_NAME,
            Some(&basic(&session_b, VALID_TOKEN)),
            &[],
        ),
    )
    .await;
    log.check(
        reverse.status == 403,
        "device A cannot use device B's session",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 2,
        "only the two bound requests reached the provider",
    );
}

#[tokio::test]
async fn remote_capture_log_attributes_requests_to_capture_session() {
    let mut log = TestLog::new("remote_capture_log_attributes_requests");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    for (name, key) in [("alpha", ALPHA_KEY), ("beta", BETA_KEY)] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key }),
            )
            .await;
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let mut sessions = Vec::new();
    for (ah_session, account) in [("ahr-session-one", "alpha"), ("ahr-session-two", "beta")] {
        let response = open_capture_session(
            proxy.addr(),
            &ca_pem,
            VALID_TOKEN,
            &serde_json::json!({"ah_session_id": ah_session, "agent": "claude", "account": account}),
        )
        .await;
        log.check(
            response.status == 201,
            format!("session for {account} issued"),
        );
        sessions.push((capture_session_id(&response), ah_session, account));
    }
    let (one, two) = (&sessions[0], &sessions[1]);
    let auth_one = basic(&one.0, VALID_TOKEN);
    let auth_two = basic(&two.0, VALID_TOKEN);

    // Session one: two base-URL requests (one with a query credential) and a
    // tunnel request; session two: two base-URL requests.
    let agent_headers: &[(&str, &str)] = &[("x-api-key", AGENT_KEY)];
    for (auth, path) in [
        (
            &auth_one,
            format!("/p/{PROVIDER_HOST}/v1/messages?key={AGENT_KEY}"),
        ),
        (
            &auth_one,
            format!("/p/{PROVIDER_HOST}/v1/messages/count_tokens"),
        ),
        (&auth_two, format!("/p/{PROVIDER_HOST}/v1/messages")),
        (
            &auth_two,
            format!("/p/{PROVIDER_HOST}/v1/messages/count_tokens"),
        ),
    ] {
        let response = fetch(
            proxy.addr(),
            &ca_pem,
            &post_with(&path, PUBLIC_NAME, Some(auth), agent_headers),
        )
        .await;
        log.check(response.status == 200, format!("{path} is served"));
    }
    let response = tunnel_exchange(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        &auth_one,
        &post_with("/v1/messages", PROVIDER_HOST, None, agent_headers),
    )
    .await;
    log.check(response.status == 200, "the tunnel request is served");
    for _ in 0..5 {
        provider.next_request(&mut log).await;
    }

    let root = setup.state_dir.join("capture-sessions");
    let one_lines =
        wait_for_log_lines(&mut log, &root.join(&one.0).join("requests.jsonl"), 3).await;
    let two_lines =
        wait_for_log_lines(&mut log, &root.join(&two.0).join("requests.jsonl"), 2).await;
    // Vacuity guard: each log holds exactly the requests of its session.
    log.check(
        one_lines.len() == 3,
        format!(
            "session one logged {} requests, expected 3",
            one_lines.len()
        ),
    );
    log.check(
        two_lines.len() == 2,
        format!(
            "session two logged {} requests, expected 2",
            two_lines.len()
        ),
    );
    for (lines, account) in [(&one_lines, "alpha"), (&two_lines, "beta")] {
        for line in lines {
            let entry: serde_json::Value = serde_json::from_str(line).expect("log line is JSON");
            log.check(
                entry["account"] == account
                    && entry["host"] == PROVIDER_HOST
                    && entry["status"] == 200,
                format!("{account}: {line}"),
            );
            log.check(
                !entry["path"].as_str().unwrap_or("?").contains('?'),
                "logged paths carry no query",
            );
        }
    }
    let one_paths: Vec<String> = one_lines
        .iter()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("json")["path"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    log.check(
        one_paths.iter().filter(|path| path.as_str() == "/v1/messages").count() == 2
            && one_paths.iter().any(|path| path == "/v1/messages/count_tokens"),
        "session one logged its own paths",
    );

    // The session records carry the binding and the AHR session id.
    for (id, ah_session, account) in &sessions {
        let record: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(id).join("session.json")).expect("session.json"),
        )
        .expect("session.json is JSON");
        log.check(
            record["capture_session_id"] == id.as_str()
                && record["device_id"] == DEVICE_ID
                && record["ah_session_id"] == *ah_session
                && record["account"] == *account
                && record["agent"] == "claude",
            format!("session.json of {account} records the session"),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for file in ["session.json", "requests.jsonl", "events.jsonl"] {
                let mode =
                    std::fs::metadata(root.join(id).join(file)).expect("stat").permissions().mode();
                log.check(mode & 0o077 == 0, format!("{file} is private"));
            }
        }
    }

    // Negative control: no credential or token is in any log.
    let tree = read_tree(&root);
    // session.json, requests.jsonl, events.jsonl (the account events) and
    // last-inference.json (each session served an inference).
    log.check(tree.len() == 8, "two sessions, four files each");
    for (path, text) in &tree {
        assert_absent(
            &mut log,
            &path.display().to_string(),
            text,
            &[ALPHA_KEY, BETA_KEY, HOST_CLAUDE_KEY, AGENT_KEY, VALID_TOKEN],
        );
    }
}

const OPENCODE_HOST: &str = "opencode.ai";
const OPENAI_HOST: &str = "api.openai.com";
const CLOUD_CODE_HOST: &str = "cloudcode-pa.googleapis.com";

/// A credential is never presented to a host it does not belong to, before
/// any upstream connection and whichever session asks, instead of the
/// agent's own credential being forwarded: another provider's host, and
/// OpenCode's gateway for a session whose account is not an OpenCode key
/// (`remote_proxy_host_not_served_by_account`; since OpenCode accounts are
/// storable, G5, the gateway has an injection rule, so no provider host is
/// left without one: `remote_proxy_no_injection_rule` is pinned by
/// `intercepted_hosts_without_injection_rule_are_pinned`). An OpenCode
/// session without an OpenCode account or a held ChatGPT or grok login is
/// `remote_proxy_no_account`. The Cloud Code host has a
/// rule for agy's Google login only (decision Q32), so a Gemini API key is
/// not presented there either.
#[tokio::test]
async fn remote_injection_refuses_hosts_without_injection_rule() {
    let mut log = TestLog::new("remote_injection_refuses_hosts_without_injection_rule");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    // Every host is routed to the simulator, so a refusal is the injection
    // rule's doing, not a missing route (which would be a 403).
    for host in [OPENCODE_HOST, OPENAI_HOST, CLOUD_CODE_HOST] {
        setup.routes.push(provider.route_arg_for(host));
    }
    setup
        .add_account(
            ah_credentials::AgentSoftware::Gemini,
            "host-gemini",
            serde_json::json!({ "GEMINI_API_KEY": GEMINI_KEY }),
        )
        .await;
    setup.set_default_account("gemini", "host-gemini");
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let claude = proxy.session_auth_for(&ca_pem, "claude").await;
    let codex = proxy.session_auth_for(&ca_pem, "codex").await;
    let gemini = proxy.session_auth_for(&ca_pem, "gemini").await;
    let agent_headers: &[(&str, &str)] = &[
        ("Authorization", &format!("Bearer {AGENT_KEY}")),
        ("x-api-key", AGENT_KEY),
    ];

    // OpenCode cannot even open a session: the proxy host holds no OpenCode
    // account and no held login of a family that serves OpenCode (Q39).
    let response = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({"ah_session_id": "s", "agent": "opencode"}),
    )
    .await;
    log.line(format!(
        "opencode session: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(
        response.status == 403 && error_code(&response) == "remote_proxy_no_account",
        "an OpenCode capture session is refused 403 with remote_proxy_no_account",
    );

    for (auth, label, host, code) in [
        (
            &claude,
            "claude",
            OPENCODE_HOST,
            "remote_proxy_host_not_served_by_account",
        ),
        (
            &codex,
            "codex",
            OPENCODE_HOST,
            "remote_proxy_host_not_served_by_account",
        ),
        (
            &gemini,
            "gemini",
            CLOUD_CODE_HOST,
            "remote_proxy_host_not_served_by_account",
        ),
        (
            &claude,
            "claude",
            OPENAI_HOST,
            "remote_proxy_host_not_served_by_account",
        ),
        (
            &codex,
            "codex",
            PROVIDER_HOST,
            "remote_proxy_host_not_served_by_account",
        ),
    ] {
        let connect = connect_answer(proxy.addr(), &ca_pem, &format!("{host}:443"), auth).await;
        log.line(format!(
            "{label} CONNECT {host}: {} {}",
            connect.status,
            connect.body_text()
        ));
        log.check(
            connect.status == 403 && error_code(&connect) == code,
            format!("{label}: CONNECT {host} is refused with a final 403 {code} (Q111)"),
        );
        let base = fetch(
            proxy.addr(),
            &ca_pem,
            &post_with(
                &format!("/p/{host}/v1/chat/completions?key={AGENT_KEY}"),
                PUBLIC_NAME,
                Some(auth),
                agent_headers,
            ),
        )
        .await;
        log.check(
            base.status == 403 && error_code(&base) == code,
            format!("{label}: a base-URL request to {host} is refused with a final 403 {code}"),
        );
    }
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 0 && provider.drain().is_empty(),
        "no refused request opened a provider connection",
    );

    // Vacuity guard: the same sessions are served at their own hosts, on a
    // path each host's allowlist names (decision Q42).
    for (auth, host, path) in [
        (&claude, PROVIDER_HOST, "/v1/messages"),
        (&codex, OPENAI_HOST, "/v1/chat/completions"),
    ] {
        let response = fetch(
            proxy.addr(),
            &ca_pem,
            &post_with(
                &format!("/p/{host}{path}"),
                PUBLIC_NAME,
                Some(auth),
                agent_headers,
            ),
        )
        .await;
        log.check(response.status == 200, format!("{host} is served"));
        let seen = provider.next_request(&mut log).await;
        assert_absent(
            &mut log,
            seen.request_line(),
            &observed_text(&seen),
            &[AGENT_KEY],
        );
    }
    assert_absent(
        &mut log,
        "proxy output",
        &proxy.output(),
        &[
            GEMINI_KEY,
            HOST_CLAUDE_KEY,
            HOST_CODEX_KEY,
            AGENT_KEY,
            VALID_TOKEN,
        ],
    );
}

/// One POST stream on an open HTTP/2 connection presenting the placeholder
/// key; status and body (`support::h2_post`).
async fn h2_stream(
    client: &mut h2::client::SendRequest<bytes::Bytes>,
    host: &str,
) -> (u16, String) {
    h2_post(client, host, PLACEHOLDER, REQUEST_BODY).await
}

/// The capture-session table is bounded: a device holds at most
/// `--capture-sessions-per-device` sessions (issuing one more evicts its
/// least recently used one, never another device's), and a session unused
/// for `--capture-session-idle-ttl` expires — also inside a tunnel opened
/// before it expired, where the next HTTP/2 stream is refused before
/// anything is sent upstream.
#[tokio::test]
async fn capture_sessions_expire_and_are_capped_per_device() {
    const IDLE_TTL_SECS: u64 = 4;
    let mut log = TestLog::new("capture_sessions_expire_and_are_capped_per_device");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    setup.add_device_token(OTHER_TOKEN, OTHER_DEVICE_ID);
    setup.extra_args = vec![
        "--capture-sessions-per-device".into(),
        "2".into(),
        "--capture-session-idle-ttl".into(),
        IDLE_TTL_SECS.to_string(),
        "--capture-session-max-age".into(),
        "3600".into(),
    ];
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let base_url = format!("/p/{PROVIDER_HOST}/v1/messages");
    let open = |token: &'static str| {
        let addr = proxy.addr();
        let ca_pem = ca_pem.clone();
        async move {
            let response = open_capture_session(
                addr,
                &ca_pem,
                token,
                &serde_json::json!({"ah_session_id": "s", "agent": "claude"}),
            )
            .await;
            assert_eq!(response.status, 201, "{}", response.body_text());
            capture_session_id(&response)
        }
    };
    let send = |session: String, token: &'static str| {
        let addr = proxy.addr();
        let ca_pem = ca_pem.clone();
        let base_url = base_url.clone();
        async move {
            fetch(
                addr,
                &ca_pem,
                &post_with(&base_url, PUBLIC_NAME, Some(&basic(&session, token)), &[]),
            )
            .await
        }
    };

    // Per-device cap of 2: a1 is used after a2 is issued, so a2 is A's least
    // recently used session when a3 is issued.
    let a1 = open(VALID_TOKEN).await;
    let a2 = open(VALID_TOKEN).await;
    let b1 = open(OTHER_TOKEN).await;
    log.check(
        send(a1.clone(), VALID_TOKEN).await.status == 200,
        "a1 serves",
    );
    provider.next_request(&mut log).await;
    let a3 = open(VALID_TOKEN).await;
    let evicted = send(a2.clone(), VALID_TOKEN).await;
    log.line(format!(
        "a2 after eviction: {} {}",
        evicted.status,
        evicted.body_text()
    ));
    log.check(
        evicted.status == 403 && error_code(&evicted) == "remote_proxy_capture_session_expired",
        "the evicted a2 is refused to its owner with remote_proxy_capture_session_expired",
    );
    let foreign = send(a2.clone(), OTHER_TOKEN).await;
    log.check(
        foreign.status == 403 && error_code(&foreign) == "remote_proxy_capture_session_rejected",
        "another device presenting the evicted id learns nothing more",
    );
    let a2_dir = setup.state_dir.join("capture-sessions").join(&a2);
    log.check(
        !a2_dir.join("session.json").exists() && a2_dir.join("session.closed.json").exists(),
        "the evicted session's record is closed on disk",
    );
    // Vacuity guard and negative control: A's other sessions and B's
    // session (another device, not subject to A's cap) still serve.
    for (session, token, label) in [
        (&a1, VALID_TOKEN, "a1"),
        (&a3, VALID_TOKEN, "a3"),
        (&b1, OTHER_TOKEN, "b1"),
    ] {
        let response = send(session.clone(), token).await;
        log.check(response.status == 200, format!("{label} still serves"));
        provider.next_request(&mut log).await;
    }
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.drain().is_empty(),
        "the refused requests reached no provider",
    );

    // Idle expiry inside an open tunnel: the first HTTP/2 stream is served,
    // the stream after the idle TTL is refused before anything goes
    // upstream, and the session cannot open a new tunnel either.
    let mut client = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &basic(&a3, VALID_TOKEN)).await;
    let (status, _) = h2_stream(&mut client, PROVIDER_HOST).await;
    log.check(status == 200, "the first stream in the tunnel is served");
    let first = provider.next_request(&mut log).await;
    log.check(
        first.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the first stream carries the injected key",
    );
    sleep(Duration::from_secs(IDLE_TTL_SECS) + Duration::from_millis(1500)).await;
    let (status, body) = h2_stream(&mut client, PROVIDER_HOST).await;
    log.line(format!("stream after idle TTL: {status} {body}"));
    log.check(
        status == 502 && body.contains("remote_proxy_capture_session_expired"),
        "a stream after the idle TTL is refused with remote_proxy_capture_session_expired",
    );
    let reconnect = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        &basic(&a3, VALID_TOKEN),
    )
    .await;
    log.check(
        reconnect.status == 403 && error_code(&reconnect) == "remote_proxy_capture_session_expired",
        "the expired session cannot open a new tunnel",
    );
    // a1 and b1 idled out as well.
    for (session, token, label) in [(&a1, VALID_TOKEN, "a1"), (&b1, OTHER_TOKEN, "b1")] {
        let response = send(session.clone(), token).await;
        log.check(
            response.status == 403
                && error_code(&response) == "remote_proxy_capture_session_expired",
            format!("{label} expired after the idle TTL"),
        );
    }
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.drain().is_empty(),
        "nothing after the idle TTL reached the provider",
    );
    // A fresh session serves again.
    let fresh = open(VALID_TOKEN).await;
    log.check(
        send(fresh, VALID_TOKEN).await.status == 200,
        "a new session serves after the old ones expired",
    );
    provider.next_request(&mut log).await;
}

/// Make the capture session `id` under `state_dir` look issued eight days ago
/// and last used a minute ago, as a busy agent's session looks after a week:
/// `session.json`'s `created_at` moves back eight days, and `requests.jsonl`
/// (whose last write is the session's last use after a restart) gets an
/// mtime one minute in the past.
fn age_capture_session(log: &mut TestLog, state_dir: &Path, id: &str) {
    let dir = state_dir.join("capture-sessions").join(id);
    let session_path = dir.join("session.json");
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).expect("read session.json"))
            .expect("session.json is JSON");
    let created_at = chrono::Utc::now() - chrono::Duration::days(8);
    record["created_at"] = serde_json::Value::String(created_at.to_rfc3339());
    std::fs::write(
        &session_path,
        serde_json::to_vec(&record).expect("serialize session.json"),
    )
    .expect("write session.json");
    let requests = dir.join("requests.jsonl");
    log.check(
        requests.exists(),
        "requests.jsonl exists, so a reload takes its last use from it",
    );
    std::fs::File::options()
        .append(true)
        .open(&requests)
        .expect("open requests.jsonl")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
        .expect("set requests.jsonl mtime");
}

/// Operator decision 2026-11-14 (`specs/LLM-Request-Capture.md` §
/// Capture-session bounds): a capture session has no maximum age unless
/// `--capture-session-max-age` sets one. A real `serve-remote` started
/// without the flag reloads a session issued eight days ago and used a
/// minute ago and serves it; restarted with a seven-day maximum age, it
/// refuses the same session with `remote_proxy_capture_session_expired`.
#[tokio::test]
async fn a_reloaded_old_session_is_served_when_no_max_age_is_set() {
    const SEVEN_DAYS_SECS: &str = "604800";
    let mut log = TestLog::new("a_reloaded_old_session_is_served_when_no_max_age_is_set");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let base_url = format!("/p/{PROVIDER_HOST}/v1/messages");

    // Issue the session and serve one request, so it has a request log.
    let proxy = setup.start(&mut log, "issue").await;
    let ca_pem = setup.ca_pem();
    let response = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({"ah_session_id": "s", "agent": "claude"}),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.body_text());
    let id = capture_session_id(&response);
    let auth = basic(&id, VALID_TOKEN);
    let served = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(&base_url, PUBLIC_NAME, Some(&auth), &[]),
    )
    .await;
    log.check(served.status == 200, "the new session serves");
    provider.next_request(&mut log).await;
    let requests = setup.state_dir.join("capture-sessions").join(&id).join("requests.jsonl");
    wait_for_log_lines(&mut log, &requests, 1).await;
    drop(proxy);

    // 1. No --capture-session-max-age: the eight-day-old, busy session is
    //    reloaded and served.
    age_capture_session(&mut log, &setup.state_dir, &id);
    let proxy = setup.start(&mut log, "no-max-age").await;
    let ca_pem = setup.ca_pem();
    let answer = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        &auth,
    )
    .await;
    log.line(format!(
        "CONNECT without a maximum age: {} {}",
        answer.status,
        answer.body_text()
    ));
    log.check(
        answer.status == 200,
        "CONNECT naming the reloaded eight-day-old session is answered 200",
    );
    let served = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(&base_url, PUBLIC_NAME, Some(&auth), &[]),
    )
    .await;
    log.check(
        served.status == 200,
        "a request under the reloaded session is served",
    );
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the reloaded session's request carries the injected key",
    );
    wait_for_log_lines(&mut log, &requests, 2).await;
    drop(proxy);

    // 2. --capture-session-max-age 604800 (seven days): the same session,
    //    still used a minute ago, is refused for its age.
    age_capture_session(&mut log, &setup.state_dir, &id);
    setup.extra_args = vec!["--capture-session-max-age".into(), SEVEN_DAYS_SECS.into()];
    let proxy = setup.start(&mut log, "seven-day-max-age").await;
    let ca_pem = setup.ca_pem();
    let answer = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        &auth,
    )
    .await;
    log.line(format!(
        "CONNECT with a seven-day maximum age: {} {}",
        answer.status,
        answer.body_text()
    ));
    log.check(
        answer.status == 403 && error_code(&answer) == "remote_proxy_capture_session_expired",
        "with a seven-day maximum age the reloaded session is refused with \
         remote_proxy_capture_session_expired",
    );
    let dir = setup.state_dir.join("capture-sessions").join(&id);
    log.check(
        !dir.join("session.json").exists() && dir.join("session.closed.json").exists(),
        "the session expired for its age is closed on disk",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.drain().is_empty(),
        "the refused session reached no provider",
    );
}

/// Decision Q111 (`specs/Remote-LLM-Proxy-Held-Logins.md` § Decisions): a
/// refusal the proxy decides from the proxy host's own registry and
/// configuration is final and answered `403 Forbidden`, on a capture-session
/// request, a `CONNECT` and a base-URL request alike, with the JSON body
/// naming the code. Before Q111 these were `502`, which OpenCode retried
/// silently for two minutes. Each policy kind reachable through a running
/// proxy is driven here; the complete mapping of every `InjectionError`,
/// including the `503` kept for the transient kinds and the `502` kept for a
/// provider's verdict, is pinned by the unit test
/// `policy_refusals_are_final_403_and_provider_verdicts_stay_502`.
#[tokio::test]
async fn remote_policy_refusals_are_final_4xx() {
    let mut log = TestLog::new("remote_policy_refusals_are_final_4xx");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    // A rotating login this host does not hold, an inactive account and an
    // encrypted (locked) account, beside the host's Claude and Codex keys.
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            "oauth-login",
            serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": ROTATING_ACCESS,
                    "refreshToken": ROTATING_REFRESH,
                    "expiresAt": 4_102_444_800_000_u64,
                }
            }),
        )
        .await;
    for name in ["inactive", "locked"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": ALPHA_KEY }),
            )
            .await;
    }
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    };
    let mut stored = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for entry in &mut stored.accounts {
        match entry.name.as_str() {
            "inactive" => entry.status = ah_credentials::AccountStatus::Inactive,
            "locked" => entry.encrypted = true,
            _ => {}
        }
    }
    ah_credentials::storage::save_registry(&config, &stored)
        .await
        .expect("save registry");
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // Capture-session refusals: the proxy host's registry decides each one.
    for (body, code) in [
        (
            serde_json::json!({"ah_session_id": "s", "agent": "gemini"}),
            "remote_proxy_no_account",
        ),
        (
            serde_json::json!({"ah_session_id": "s", "agent": "claude", "account": "gamma"}),
            "remote_proxy_account_not_found",
        ),
        (
            serde_json::json!({"ah_session_id": "s", "agent": "claude", "account": "oauth-login"}),
            "remote_proxy_rotating_credential_unsupported",
        ),
        (
            serde_json::json!({"ah_session_id": "s", "agent": "claude", "account": "inactive"}),
            "remote_proxy_account_inactive",
        ),
        (
            serde_json::json!({"ah_session_id": "s", "agent": "claude", "account": "locked"}),
            "remote_proxy_account_locked",
        ),
    ] {
        let response = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &body).await;
        log.line(format!(
            "{code}: {} {} {}",
            response.status,
            response.head.lines().next().unwrap_or_default(),
            response.body_text()
        ));
        log.check(
            response.status == 403 && error_code(&response) == code,
            format!("a capture session refused with {code} is a final 403"),
        );
        log.check(
            response.head.starts_with("HTTP/1.1 403 Forbidden"),
            format!("{code}: the status line reads Forbidden"),
        );
    }

    // The same refusals on a CONNECT and on a base-URL request: an account
    // that does not serve the requested host, and an account that turned
    // rotating after its session was issued.
    let codex = proxy.session_auth_for(&ca_pem, "codex").await;
    let connect = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        &codex,
    )
    .await;
    log.line(format!(
        "codex CONNECT {PROVIDER_HOST}: {} {}",
        connect.status,
        connect.body_text()
    ));
    log.check(
        connect.status == 403
            && error_code(&connect) == "remote_proxy_host_not_served_by_account"
            && connect.head.starts_with("HTTP/1.1 403 Forbidden"),
        "a CONNECT to a host the account does not serve is a final 403",
    );
    let base = fetch(
        proxy.addr(),
        &ca_pem,
        &post_with(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            PUBLIC_NAME,
            Some(&codex),
            &[],
        ),
    )
    .await;
    log.check(
        base.status == 403 && error_code(&base) == "remote_proxy_host_not_served_by_account",
        "a base-URL request to a host the account does not serve is a final 403",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 0 && provider.drain().is_empty(),
        "no refused request opened a provider connection",
    );
    assert_absent(
        &mut log,
        "proxy output",
        &proxy.output(),
        &[ROTATING_ACCESS, ROTATING_REFRESH, ALPHA_KEY],
    );
}

/// NI-AREQ3 (`specs/Session-Activity-States.md` § An expired login,
/// `specs/LLM-Traffic-Sources.md` § "Proxy capture records"): a provider
/// `401` the remote proxy passes on to the agent is logged with
/// `login_rejected`; the organization refusal's `401` form and an answer are
/// not. The session is named to one account, so no detour or switch can take
/// the `401` away from the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_capture_log_marks_a_provider_login_refusal() {
    let mut log = TestLog::new("remote_capture_log_marks_a_login_refusal");
    let work = tempfile::tempdir().expect("tempdir");
    let refusal = format!(
        r#"{{"type":"error","error":{{"type":"authentication_error","message":"{}"}}}}"#,
        ah_credentials::account_health::ORGANIZATION_REFUSAL_PHRASE
    );
    let responder: Responder = std::sync::Arc::new(move |request: &ObservedRequest| {
        let json = |status: u16, body: String| SimResponse {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.into_bytes(),
        };
        // The case is in the query, which the proxy forwards and never logs.
        let line = request.request_line();
        if line.contains("case=refusal") {
            json(401, refusal.clone())
        } else if line.contains("case=expired") {
            json(
                401,
                r#"{"type":"error","error":{"type":"authentication_error","message":"OAuth token has expired."}}"#
                    .to_string(),
            )
        } else {
            SimResponse::ok()
        }
    });
    let mut provider = ProviderSim::start_with(work.path(), responder).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            "alpha",
            serde_json::json!({ "ANTHROPIC_API_KEY": ALPHA_KEY }),
        )
        .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let response = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({"ah_session_id": "ahr-session-login", "agent": "claude", "account": "alpha"}),
    )
    .await;
    log.check(response.status == 201, "the session is issued");
    let id = capture_session_id(&response);
    let auth = basic(&id, VALID_TOKEN);
    let agent_headers: &[(&str, &str)] = &[("x-api-key", AGENT_KEY)];
    for (path, expected) in [
        (format!("/p/{PROVIDER_HOST}/v1/messages?case=expired"), 401),
        (format!("/p/{PROVIDER_HOST}/v1/messages?case=refusal"), 401),
        (format!("/p/{PROVIDER_HOST}/v1/messages?case=ok"), 200),
    ] {
        let response = fetch(
            proxy.addr(),
            &ca_pem,
            &post_with(&path, PUBLIC_NAME, Some(&auth), agent_headers),
        )
        .await;
        log.check(
            response.status == expected,
            format!(
                "{path} reached the agent as {} (expected {expected})",
                response.status
            ),
        );
    }
    let _ = provider.drain();
    let lines = wait_for_log_lines(
        &mut log,
        &setup.state_dir.join("capture-sessions").join(&id).join("requests.jsonl"),
        3,
    )
    .await;
    let marked: Vec<(u64, bool)> = lines
        .iter()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).expect("a log line");
            (
                entry["status"].as_u64().unwrap_or_default(),
                entry["login_rejected"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    log.check(
        marked == vec![(401, true), (401, false), (200, false)],
        format!("the refusals marked: {marked:?}"),
    );
}
