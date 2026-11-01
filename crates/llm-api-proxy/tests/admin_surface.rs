// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The admin surface of `serve-remote` and `proxy`: inner-state inspection
//! (`/status`), Prometheus scraping (`/metrics`) and public liveness
//! (`/health`), behind an authentication that is disjoint from the session
//! credentials (`specs/Remote-LLM-Proxy.md` § Observability: the admin
//! surface, decision Q110).
//!
//! Every test runs the real `llm-api-proxy` binary as a separate process on
//! `127.0.0.1` ports and talks to it over real sockets: TLS for the
//! `serve-remote` listener (a rustls client trusting only the proxy's CA),
//! plain HTTP for `proxy` and every `--admin-listen` socket.
//!
//! # Mocks
//!
//! - **Simulated provider** (`tests/support/remote_proxy.rs`): a loopback
//!   HTTPS server standing in for `api.anthropic.com`, reached through
//!   `--route`. Justification: external determinism, no metered or
//!   credentialed call to a real provider. It answers with Anthropic's
//!   unified limit headers so the proxy's limit book has a window to report,
//!   and counts accepted connections, which proves a refused request was
//!   never forwarded.
//! - The device tokens, admin tokens, session API keys and provider keys are
//!   throwaway test values; nothing here touches a real credential.

#[path = "support/remote_proxy.rs"]
mod support;

use support::*;

/// A throwaway admin token (listed by digest in the hashes file).
const ADMIN_TOKEN: &str = "ahadm_test_admin_token_0001";

fn sha256_hex(value: &str) -> String {
    DeviceToken::new(value).sha256_hex()
}

/// Write the admin token hashes file listing [`ADMIN_TOKEN`].
fn write_admin_hashes(work: &Path) -> PathBuf {
    let path = work.join("admin-token-hashes");
    std::fs::write(
        &path,
        format!("# throwaway admin token\n{} ops\n", sha256_hex(ADMIN_TOKEN)),
    )
    .expect("write admin hashes");
    path
}

/// A `GET` with arbitrary extra header lines.
fn get_with(path: &str, headers: &[(&str, &str)]) -> String {
    let extra: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!("GET {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n{extra}\r\n")
}

/// One plain-HTTP request to `addr` (an `--admin-listen` socket).
async fn plain_fetch(addr: SocketAddr, request: &str) -> HttpResponse {
    let mut tcp = TcpStream::connect(addr).await.expect("connect to the admin socket");
    exchange(&mut tcp, request.as_bytes()).await
}

/// The `content-type` of a response head.
fn content_type(response: &HttpResponse) -> String {
    response
        .head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-type")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default()
}

/// The address an `--admin-listen` socket announced on stdout.
fn announced_admin_addr(output: &str, marker: &str) -> Option<SocketAddr> {
    output.lines().find_map(|line| {
        let rest = &line[line.find(marker)? + marker.len()..];
        rest.split_whitespace().next()?.parse().ok()
    })
}

/// No secret of the test reaches an admin document.
fn assert_secret_free(log: &mut TestLog, label: &str, text: &str) {
    for secret in [ADMIN_TOKEN, VALID_TOKEN, HOST_CLAUDE_KEY, HOST_CODEX_KEY] {
        log.check(!text.contains(secret), format!("{label} carries no secret"));
    }
    log.check(
        !text.contains(&sha256_hex(VALID_TOKEN)) && !text.contains(&sha256_hex(ADMIN_TOKEN)),
        format!("{label} carries no token digest"),
    );
}

/// A simulated provider answering 200 with Anthropic's unified 5h window
/// (utilization 0.42, reset in an hour).
async fn provider_with_limit_headers(dir: &Path) -> (ProviderSim, i64) {
    let reset = chrono::Utc::now().timestamp() + 3_600;
    let provider = ProviderSim::start_with(
        dir,
        Arc::new(move |_: &ObservedRequest| {
            let mut response = SimResponse::ok();
            response.headers.extend([
                (
                    "anthropic-ratelimit-unified-5h-utilization".to_string(),
                    "0.42".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-reset".to_string(),
                    reset.to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-status".to_string(),
                    "allowed".to_string(),
                ),
            ]);
            response
        }),
    )
    .await;
    (provider, reset)
}

// ---------------------------------------------------------------------------
// serve-remote
// ---------------------------------------------------------------------------

#[tokio::test]
async fn serve_remote_admin_surface_fails_closed_by_default_and_health_is_public() {
    let mut log = TestLog::new("serve_remote_admin_surface_fails_closed_by_default");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    for path in [
        "/.well-known/agent-harbor/status",
        "/.well-known/agent-harbor/metrics",
    ] {
        for headers in [
            vec![],
            vec![("Proxy-Authorization", format!("Bearer {VALID_TOKEN}"))],
            vec![("Authorization", format!("Bearer {VALID_TOKEN}"))],
        ] {
            let headers: Vec<(&str, &str)> =
                headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
            let response = fetch(proxy.addr(), &ca_pem, &get_with(path, &headers)).await;
            log.line(format!(
                "{path} {headers:?}: {} {}",
                response.status,
                response.body_text()
            ));
            log.check(
                response.status == 404 && error_code(&response) == "admin_surface_disabled",
                format!(
                    "{path} is 404 admin_surface_disabled with {} header(s)",
                    headers.len()
                ),
            );
        }
    }

    let health = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with("/.well-known/agent-harbor/health", &[]),
    )
    .await;
    log.line(format!("health: {} {}", health.status, health.body_text()));
    log.check(health.status == 200, "health answers 200 without a token");
    let json: serde_json::Value = serde_json::from_slice(&health.body).expect("health JSON");
    log.check(json["status"] == "ok", "health reports ok");
    log.check(
        json["ca"]["sha256"].as_str() == Some(proxy.ca_sha256.as_str()),
        "health carries the CA fingerprint the proxy announced",
    );
    log.check(
        json["ca"]["not_after"].is_string(),
        "health carries the CA expiry",
    );
    assert_secret_free(&mut log, "health", &health.body_text());
}

#[tokio::test]
async fn serve_remote_admin_listen_without_admin_auth_refuses_to_start() {
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    let output = Command::new(proxy_binary())
        .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
        .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
        .args(["serve-remote", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&setup.state_dir)
        .args(["--public-name", PUBLIC_NAME, "--device-tokens"])
        .arg(&setup.tokens_file)
        .args(["--admin-listen", "127.0.0.1:0"])
        .output()
        .expect("run serve-remote");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "serve-remote started: {stderr}");
    assert!(
        stderr.contains("--admin-listen needs --admin-auth"),
        "the refusal names the missing flag: {stderr}"
    );
}

#[tokio::test]
async fn serve_remote_device_tokens_never_open_the_admin_surface_and_admin_tokens_never_launch_sessions()
 {
    let mut log = TestLog::new("serve_remote_admin_and_device_tokens_are_disjoint");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let hashes = write_admin_hashes(work.path());
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    // The strictest case: an operator listed the admin token as a device
    // token too. It still launches nothing.
    setup.add_device_token(ADMIN_TOKEN, "misconfigured-device");
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let device_session = proxy.session_auth(&ca_pem).await;

    // Device credentials, in every form a device sends them, are refused on
    // the admin routes.
    let device_bearer = bearer(VALID_TOKEN);
    for path in [
        "/.well-known/agent-harbor/status",
        "/.well-known/agent-harbor/metrics",
    ] {
        for headers in [
            vec![],
            vec![("Proxy-Authorization", device_bearer.as_str())],
            vec![("Authorization", device_bearer.as_str())],
            vec![("Proxy-Authorization", device_session.as_str())],
        ] {
            let response = fetch(proxy.addr(), &ca_pem, &get_with(path, &headers)).await;
            log.line(format!(
                "{path} {headers:?}: {} {}",
                response.status,
                response.body_text()
            ));
            log.check(
                response.status == 401,
                format!("{path} refuses {headers:?} with 401"),
            );
            log.check(
                response.head.to_ascii_lowercase().contains("agent-harbor-llm-proxy-admin"),
                "the challenge names the admin realm",
            );
        }
        let admin = fetch(
            proxy.addr(),
            &ca_pem,
            &get_with(path, &[("Authorization", &bearer(ADMIN_TOKEN))]),
        )
        .await;
        log.check(
            admin.status == 200,
            format!("{path} serves the admin token"),
        );
        // The proxy-port spelling.
        let admin = fetch(
            proxy.addr(),
            &ca_pem,
            &get_with(path, &[("Proxy-Authorization", &bearer(ADMIN_TOKEN))]),
        )
        .await;
        log.check(
            admin.status == 200,
            format!("{path} serves the admin token in Proxy-Authorization"),
        );
    }

    // The admin token never opens a capture session or a tunnel, even though
    // the device token file lists it too.
    let accepted_before = provider.accepted();
    let capture = open_capture_session(
        proxy.addr(),
        &ca_pem,
        ADMIN_TOKEN,
        &serde_json::json!({ "ah_session_id": "admin-attempt", "agent": "claude" }),
    )
    .await;
    log.line(format!(
        "capture-sessions: {} {}",
        capture.status,
        capture.body_text()
    ));
    log.check(
        capture.status == 403 && error_code(&capture) == "admin_token_not_a_session_credential",
        "an admin token is refused on /capture-sessions with 403",
    );
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&bearer(ADMIN_TOKEN)),
    )
    .await;
    log.line(format!("CONNECT: {status} {head}"));
    log.check(
        status == 403 && tunnel.is_none(),
        "an admin token is refused on CONNECT with 403",
    );
    let base_url = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&basic("any-session", ADMIN_TOKEN)),
            r#"{"model":"m","messages":[]}"#,
        ),
    )
    .await;
    log.check(
        base_url.status == 403,
        "an admin token is refused on a base-URL request with 403",
    );
    log.check(
        provider.accepted() == accepted_before,
        "nothing reached the provider for an admin token",
    );
    log.check(
        !proxy.output().contains(ADMIN_TOKEN),
        "the proxy never logged the admin token",
    );
}

#[tokio::test]
async fn serve_remote_status_and_metrics_report_the_inner_state() {
    let mut log = TestLog::new("serve_remote_status_and_metrics_report_the_inner_state");
    let work = tempfile::tempdir().expect("tempdir");
    let (provider, reset) = provider_with_limit_headers(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let hashes = write_admin_hashes(work.path());
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let admin = bearer(ADMIN_TOKEN);
    let admin_headers = [("Authorization", admin.as_str())];

    // Before any session.
    let status = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with("/.well-known/agent-harbor/status", &admin_headers),
    )
    .await;
    log.line(format!("status before: {}", status.body_text()));
    log.check(status.status == 200, "status answers 200");
    log.check(
        content_type(&status).starts_with("application/json"),
        "status is JSON",
    );
    let json: serde_json::Value = serde_json::from_slice(&status.body).expect("status JSON");
    log.check(
        json["service"] == "serve-remote",
        "the document names the service",
    );
    log.check(
        json["ca"]["sha256"].as_str() == Some(proxy.ca_sha256.as_str()),
        "the CA fingerprint is the one in use",
    );
    log.check(
        json["ca"]["key_source"] == "file",
        "the key source is reported",
    );
    log.check(
        json["sessions"]["capture_sessions_active"] == 0,
        "no capture session yet",
    );

    // One session, one request through it.
    let session = proxy.session_auth(&ca_pem).await;
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&session),
            r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await;
    log.check(response.status == 200, "the proxied request succeeded");

    let status = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with("/.well-known/agent-harbor/status", &admin_headers),
    )
    .await;
    let text = status.body_text();
    log.line(format!("status after: {text}"));
    let json: serde_json::Value = serde_json::from_slice(&status.body).expect("status JSON");
    log.check(
        json["sessions"]["capture_sessions_active"] == 1,
        "one capture session is active",
    );
    let live_load = json["sessions"]["live_load"].as_array().cloned().unwrap_or_default();
    log.check(
        live_load.iter().any(|load| {
            load["agent"] == "claude"
                && load["account"] == HOST_CLAUDE_ACCOUNT
                && load["sessions"] == 1
        }),
        "the live load counts the session on the host's Claude account",
    );
    log.check(
        json["traffic"]["requests_total"].as_u64() == Some(1)
            && json["traffic"]["requests_succeeded"].as_u64() == Some(1),
        "one completed exchange is counted",
    );
    // The admin request being answered holds no device token.
    log.check(
        json["sessions"]["live_tokens"] == 0,
        "no device connection is open now",
    );
    let accounts = json["accounts"].as_array().cloned().unwrap_or_default();
    let claude = accounts
        .iter()
        .find(|account| account["agent"] == "claude" && account["account"] == HOST_CLAUDE_ACCOUNT)
        .cloned()
        .unwrap_or_else(|| log.fail(format!("no status for the Claude account in {text}")));
    log.check(claude["state"] == "healthy", "the account is healthy");
    log.check(
        claude["live_sessions"] == 1,
        "the account's live sessions are counted",
    );
    log.check(
        claude["limited_until_ms"].is_null(),
        "the account is not limited",
    );
    let window = claude["windows"]
        .as_array()
        .and_then(|windows| windows.iter().find(|window| window["window_kind"] == "rolling_5h"))
        .cloned()
        .unwrap_or_else(|| log.fail(format!("no rolling_5h window in {claude}")));
    log.check(
        window["utilization"].as_f64().is_some_and(|value| (value - 0.42).abs() < 1e-9),
        "the window's utilization is the provider's",
    );
    log.check(
        window["reset_at_ms"].as_i64() == Some(reset * 1_000),
        "the window's reset is the provider's",
    );
    log.check(
        json["switching"]["attached_shims"] == 0
            && json["switching"]["not_adopted"] == serde_json::json!([]),
        "no shim and no demoted version",
    );
    log.check(
        json["ingest"].is_null(),
        "no limit reporter without a server",
    );
    assert_secret_free(&mut log, "status", &text);

    let metrics = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with("/.well-known/agent-harbor/metrics", &admin_headers),
    )
    .await;
    let text = metrics.body_text();
    log.line(format!("metrics:\n{text}"));
    log.check(metrics.status == 200, "metrics answers 200");
    log.check(
        content_type(&metrics) == "text/plain; version=0.0.4; charset=utf-8",
        "metrics uses the Prometheus text content type",
    );
    let account = format!("agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\"");
    for line in [
        "ah_llm_proxy_requests_total{outcome=\"success\"} 1".to_string(),
        "ah_llm_proxy_requests_total{outcome=\"failure\"} 0".to_string(),
        "ah_llm_proxy_capture_sessions_active 1".to_string(),
        format!("ah_llm_proxy_account_live_sessions{{{account}}} 1"),
        format!("ah_llm_proxy_account_healthy{{{account}}} 1"),
        format!("ah_llm_proxy_account_limited{{{account}}} 0"),
        format!(
            "ah_llm_proxy_account_window_utilization_ratio{{{account},window=\"rolling_5h\",scope=\"\"}} 0.42"
        ),
        format!(
            "ah_llm_proxy_account_window_reset_timestamp_seconds{{{account},window=\"rolling_5h\",scope=\"\"}} {reset}"
        ),
        "ah_llm_proxy_live_tokens_active 0".to_string(),
        "ah_llm_proxy_attached_shims 0".to_string(),
    ] {
        log.check(
            text.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }
    for family in [
        "ah_llm_proxy_active_requests",
        "ah_llm_proxy_request_duration_milliseconds_total",
        "ah_llm_proxy_credential_wait_milliseconds_total",
        "ah_llm_proxy_rate_limit_wait_milliseconds_total",
        "ah_llm_proxy_ingest_buffer_entries",
        "ah_llm_proxy_ingest_dropped_total",
        "ah_llm_proxy_ingest_rejected_total",
    ] {
        log.check(
            text.contains(&format!("# TYPE {family} ")),
            format!("metrics describes {family}"),
        );
    }
    let not_after = json["ca"]["not_after"].as_str().expect("not_after");
    let not_after = chrono::DateTime::parse_from_rfc3339(not_after).expect("rfc3339").timestamp();
    log.check(
        text.lines()
            .any(|line| line == format!("ah_llm_proxy_ca_not_after_timestamp_seconds {not_after}")),
        "metrics reports the CA expiry",
    );
    assert_secret_free(&mut log, "metrics", &text);
}

#[tokio::test]
async fn serve_remote_admin_listen_with_explicit_none_serves_only_the_admin_surface() {
    let mut log = TestLog::new("serve_remote_admin_listen_with_explicit_none");
    let work = tempfile::tempdir().expect("tempdir");
    let mut setup = ProxySetup::new(work.path()).await;
    setup
        .extra_args
        .extend(["--admin-auth", "none", "--admin-listen", "127.0.0.1:0"].map(str::to_string));
    let proxy = setup.start(&mut log, "only").await;
    let admin_addr = announced_admin_addr(&proxy.output(), "serve-remote admin listening on ")
        .unwrap_or_else(|| log.fail("the admin socket was not announced"));

    for path in [
        "/status",
        "/.well-known/agent-harbor/status",
        "/metrics",
        "/.well-known/agent-harbor/metrics",
        "/health",
    ] {
        let response = plain_fetch(admin_addr, &get_with(path, &[])).await;
        log.line(format!(
            "{path}: {} {}",
            response.status,
            response.body_text()
        ));
        log.check(
            response.status == 200,
            format!("{path} is served without a token"),
        );
    }
    let metrics = plain_fetch(admin_addr, &get_with("/metrics?ignored=1", &[])).await;
    log.check(
        metrics
            .body_text()
            .contains("# TYPE ah_llm_proxy_capture_sessions_active gauge"),
        "the admin socket's metrics are the exposition",
    );
    for path in [
        format!("/p/{PROVIDER_HOST}/v1/messages"),
        "/.well-known/agent-harbor/proxy-ca.pem".to_string(),
        "/.well-known/agent-harbor/capture-sessions".to_string(),
    ] {
        let response = plain_fetch(admin_addr, &get_with(&path, &[])).await;
        log.check(
            response.status == 404,
            format!("the admin socket does not serve {path}"),
        );
    }
    let post = plain_fetch(
        admin_addr,
        "POST /status HTTP/1.1\r\nHost: x\r\ncontent-length: 0\r\n\r\n",
    )
    .await;
    log.check(post.status == 405, "the admin surface answers GET only");
    // `none` was asked for by name, so the main listener serves it too.
    let main = fetch(
        proxy.addr(),
        &setup.ca_pem(),
        &get_with("/.well-known/agent-harbor/status", &[]),
    )
    .await;
    log.check(
        main.status == 200,
        "the main listener serves the explicit none mode too",
    );
}

#[cfg(unix)]
#[tokio::test]
async fn serve_remote_admin_token_file_must_be_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::new("serve_remote_admin_token_file_must_be_owner_only");
    let work = tempfile::tempdir().expect("tempdir");
    let token_file = work.path().join("admin-token");
    std::fs::write(&token_file, format!("{ADMIN_TOKEN}\n")).expect("write admin token");
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let mut setup = ProxySetup::new(work.path()).await;

    let output = Command::new(proxy_binary())
        .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
        .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
        .args(["serve-remote", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&setup.state_dir)
        .args(["--public-name", PUBLIC_NAME, "--device-tokens"])
        .arg(&setup.tokens_file)
        .arg("--admin-token-file")
        .arg(&token_file)
        .output()
        .expect("run serve-remote");
    let stderr = String::from_utf8_lossy(&output.stderr);
    log.line(format!(
        "group-readable token file: {} {stderr}",
        output.status
    ));
    log.check(
        !output.status.success(),
        "a group-readable admin token file is refused",
    );
    log.check(
        stderr.contains("chmod 600"),
        "the refusal says how to fix the mode",
    );
    log.check(
        !stderr.contains(ADMIN_TOKEN),
        "the refusal does not echo the token",
    );

    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    setup.extra_args.extend([
        "--admin-token-file".to_string(),
        token_file.display().to_string(),
    ]);
    let proxy = setup.start(&mut log, "owner-only").await;
    let ca_pem = setup.ca_pem();
    let granted = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with(
            "/.well-known/agent-harbor/metrics",
            &[("Authorization", &bearer(ADMIN_TOKEN))],
        ),
    )
    .await;
    log.check(
        granted.status == 200,
        "the token of an owner-only file opens the surface",
    );
    let wrong = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with(
            "/.well-known/agent-harbor/metrics",
            &[("Authorization", &bearer(UNKNOWN_TOKEN))],
        ),
    )
    .await;
    log.check(wrong.status == 401, "another token is refused");
}

// ---------------------------------------------------------------------------
// proxy
// ---------------------------------------------------------------------------

/// The real `llm-api-proxy proxy` process.
struct ForwardingProxy {
    child: Child,
    stdout: PathBuf,
    port: u16,
}

impl Drop for ForwardingProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ForwardingProxy {
    async fn start(log: &mut TestLog, dir: &Path, extra: &[String]) -> Self {
        let stdout = dir.join("proxy.stdout");
        let mut command = Command::new(proxy_binary());
        // Not the ambient configuration of whoever runs the test.
        for (name, _) in std::env::vars_os() {
            let ambient = name.to_str().is_some_and(|name| {
                ["AH_", "ANTHROPIC_", "OPENAI_", "OPENROUTER_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            });
            if ambient {
                command.env_remove(name);
            }
        }
        command
            .args([
                "proxy",
                "--port",
                "0",
                "--provider",
                "anthropic",
                "--api-key",
                "invented-unused-default-provider-key",
            ])
            .args(extra)
            .env("RUST_LOG", "info,llm_api_proxy=debug")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout).expect("stdout file"))
            .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("stderr file"));
        let child = command.spawn().expect("spawn llm-api-proxy proxy");
        let mut proxy = Self {
            child,
            stdout,
            port: 0,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let text = proxy.output();
            if let Some(port) = text.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                proxy.port = port;
                return proxy;
            }
            if let Ok(Some(status)) = proxy.child.try_wait() {
                let stderr = std::fs::read_to_string(dir.join("proxy.stderr")).unwrap_or_default();
                log.fail(format!(
                    "proxy exited before it was ready: {status} {stderr}"
                ));
            }
            if tokio::time::Instant::now() > deadline {
                log.fail("proxy did not announce its port within 60s");
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    fn output(&self) -> String {
        std::fs::read_to_string(&self.stdout).unwrap_or_default()
    }

    fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }
}

/// A `/prepare-session` body for `api_key`, routed to an unreachable
/// provider (nothing here sends a turn through it).
fn prepare_body(api_key: &str) -> String {
    serde_json::json!({
        "api_key": api_key,
        "providers": [{
            "name": "anthropic",
            "base_url": "http://127.0.0.1:9",
            "headers": {"authorization": "Bearer invented-provider-credential"},
            "auth_mode": "api_key",
        }],
        "model_mappings": [],
        "default_provider": "anthropic",
    })
    .to_string()
}

fn plain_post(path: &str, headers: &[(&str, &str)], body: &str) -> String {
    let extra: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nconnection: close\r\ncontent-type: \
         application/json\r\n{extra}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// `connection: close`, so [`exchange`] reads to the end of axum's answer.
fn plain_get(path: &str, headers: &[(&str, &str)]) -> String {
    let extra: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nconnection: close\r\n{extra}\r\n")
}

#[tokio::test]
async fn proxy_admin_surface_fails_closed_by_default_and_health_is_public() {
    let mut log = TestLog::new("proxy_admin_surface_fails_closed_by_default");
    let work = tempfile::tempdir().expect("tempdir");
    let proxy = ForwardingProxy::start(&mut log, work.path(), &[]).await;
    for path in ["/status", "/metrics", "/.well-known/agent-harbor/status"] {
        let response = plain_fetch(proxy.addr(), &plain_get(path, &[])).await;
        log.line(format!(
            "{path}: {} {}",
            response.status,
            response.body_text()
        ));
        log.check(
            response.status == 404 && error_code(&response) == "admin_surface_disabled",
            format!("{path} is 404 admin_surface_disabled"),
        );
    }
    let health = plain_fetch(proxy.addr(), &plain_get("/health", &[])).await;
    log.check(health.status == 200, "health answers 200");
    let json: serde_json::Value = serde_json::from_slice(&health.body).expect("health JSON");
    log.check(json["status"] == "ok", "health reports ok");
    let prepared = plain_fetch(
        proxy.addr(),
        &plain_post("/prepare-session", &[], &prepare_body("sk-session-1")),
    )
    .await;
    log.check(
        prepared.status == 200 && !prepared.body_text().contains("\"error\""),
        "a session prepares as before with the surface disabled",
    );
}

#[tokio::test]
async fn proxy_session_keys_never_open_the_admin_surface_and_admin_tokens_never_prepare_sessions() {
    let mut log = TestLog::new("proxy_session_keys_and_admin_tokens_are_disjoint");
    let work = tempfile::tempdir().expect("tempdir");
    let hashes = write_admin_hashes(work.path());
    let proxy = ForwardingProxy::start(
        &mut log,
        work.path(),
        &[
            "--admin-auth".to_string(),
            format!("token-hashes:{}", hashes.display()),
            "--backends".to_string(),
            "http://127.0.0.1:9".to_string(),
        ],
    )
    .await;
    const SESSION_KEY: &str = "sk-test-session-key-0001";
    let prepared = plain_fetch(
        proxy.addr(),
        &plain_post("/prepare-session", &[], &prepare_body(SESSION_KEY)),
    )
    .await;
    log.check(
        prepared.status == 200 && !prepared.body_text().contains("\"error\""),
        format!("the session prepares: {}", prepared.body_text()),
    );

    let session_bearer = bearer(SESSION_KEY);
    for path in ["/status", "/metrics"] {
        for headers in [
            vec![],
            vec![("Authorization", session_bearer.as_str())],
            vec![("Proxy-Authorization", session_bearer.as_str())],
            vec![("x-api-key", SESSION_KEY)],
        ] {
            let response = plain_fetch(proxy.addr(), &plain_get(path, &headers)).await;
            log.line(format!(
                "{path} {headers:?}: {} {}",
                response.status,
                response.body_text()
            ));
            log.check(
                response.status == 401,
                format!("{path} refuses {headers:?} with 401"),
            );
        }
    }

    let admin = bearer(ADMIN_TOKEN);
    let status = plain_fetch(
        proxy.addr(),
        &plain_get("/status", &[("Authorization", &admin)]),
    )
    .await;
    let text = status.body_text();
    log.line(format!("status: {text}"));
    log.check(status.status == 200, "the admin token opens /status");
    let json: serde_json::Value = serde_json::from_slice(&status.body).expect("status JSON");
    log.check(json["service"] == "proxy", "the document names the service");
    log.check(json["sessions"]["prepared"] == 1, "one prepared session");
    log.check(
        json["metrics"]["total_requests"] == 0,
        "no request served yet",
    );
    let backends = json["backends"].as_array().cloned().unwrap_or_default();
    log.check(
        backends.len() == 1
            && backends[0]["name"] == "backend-1"
            && backends[0]["url"] == "http://127.0.0.1:9"
            && backends[0]["healthy"] == false
            && backends[0]["circuit_state"] == "closed",
        "the configured backend is reported, unhealthy before its first probe",
    );
    log.check(
        !text.contains(SESSION_KEY),
        "status does not carry the session key",
    );
    log.check(
        !text.contains(ADMIN_TOKEN),
        "status does not carry the admin token",
    );

    let metrics = plain_fetch(
        proxy.addr(),
        &plain_get(
            "/.well-known/agent-harbor/metrics",
            &[("Authorization", &admin)],
        ),
    )
    .await;
    let text = metrics.body_text();
    log.line(format!("metrics:\n{text}"));
    log.check(metrics.status == 200, "the admin token opens /metrics");
    log.check(
        content_type(&metrics) == "text/plain; version=0.0.4; charset=utf-8",
        "metrics uses the Prometheus text content type",
    );
    for line in [
        "ah_llm_proxy_requests_total{outcome=\"success\"} 0",
        "ah_llm_proxy_active_requests 0",
        "ah_llm_proxy_request_duration_milliseconds_total 0",
        "ah_llm_proxy_credential_wait_milliseconds_total 0",
        "ah_llm_proxy_rate_limit_wait_milliseconds_total 0",
        "ah_llm_proxy_prepared_sessions 1",
        "ah_llm_proxy_backend_healthy{backend=\"backend-1\"} 0",
        "ah_llm_proxy_backend_circuit_open{backend=\"backend-1\"} 0",
        "ah_llm_proxy_backend_active_requests{backend=\"backend-1\"} 0",
    ] {
        log.check(
            text.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }

    // The admin token never prepares or carries a session.
    let refused = plain_fetch(
        proxy.addr(),
        &plain_post("/prepare-session", &[], &prepare_body(ADMIN_TOKEN)),
    )
    .await;
    log.line(format!(
        "prepare with the admin token: {} {}",
        refused.status,
        refused.body_text()
    ));
    log.check(
        refused.status == 403 && error_code(&refused) == "admin_token_not_a_session_credential",
        "/prepare-session refuses the admin token as its api_key with 403",
    );
    let turn =
        r#"{"model":"claude-fixture","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#;
    for headers in [
        vec![("x-api-key", ADMIN_TOKEN)],
        vec![("Authorization", admin.as_str())],
    ] {
        let refused = plain_fetch(proxy.addr(), &plain_post("/v1/messages", &headers, turn)).await;
        log.check(
            refused.status == 403 && error_code(&refused) == "admin_token_not_a_session_credential",
            format!("/v1/messages refuses the admin token in {headers:?} with 403"),
        );
    }
    let status = plain_fetch(
        proxy.addr(),
        &plain_get("/status", &[("Authorization", &admin)]),
    )
    .await;
    let json: serde_json::Value = serde_json::from_slice(&status.body).expect("status JSON");
    log.check(
        json["sessions"]["prepared"] == 1 && json["metrics"]["total_requests"] == 0,
        "the refused requests prepared and served nothing",
    );
}

#[tokio::test]
async fn proxy_admin_listen_with_explicit_none_serves_only_the_admin_surface() {
    let mut log = TestLog::new("proxy_admin_listen_with_explicit_none");
    let work = tempfile::tempdir().expect("tempdir");
    let proxy = ForwardingProxy::start(
        &mut log,
        work.path(),
        &["--admin-auth", "none", "--admin-listen", "127.0.0.1:0"].map(str::to_string),
    )
    .await;
    let admin_addr = announced_admin_addr(&proxy.output(), "[llm-api-proxy] Admin listening on ")
        .unwrap_or_else(|| log.fail("the admin socket was not announced"));
    for path in [
        "/status",
        "/metrics",
        "/health",
        "/.well-known/agent-harbor/metrics",
    ] {
        let response = plain_fetch(admin_addr, &plain_get(path, &[])).await;
        log.check(
            response.status == 200,
            format!("the admin socket serves {path}"),
        );
    }
    let metrics = plain_fetch(admin_addr, &plain_get("/metrics", &[])).await;
    log.check(
        content_type(&metrics) == "text/plain; version=0.0.4; charset=utf-8",
        "the admin socket's metrics are the exposition",
    );
    for path in ["/v1/models", "/prepare-session"] {
        let response = plain_fetch(admin_addr, &plain_get(path, &[])).await;
        log.check(
            response.status == 404 || response.status == 405,
            format!(
                "the admin socket does not serve {path} ({})",
                response.status
            ),
        );
    }
}

#[tokio::test]
async fn proxy_admin_listen_without_admin_auth_refuses_to_start() {
    let output = Command::new(proxy_binary())
        .args([
            "proxy",
            "--port",
            "0",
            "--provider",
            "anthropic",
            "--api-key",
            "invented",
            "--admin-listen",
            "127.0.0.1:0",
        ])
        .output()
        .expect("run proxy");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "proxy started: {stderr}");
    assert!(
        stderr.contains("--admin-listen needs --admin-auth"),
        "the refusal names the missing flag: {stderr}"
    );
}
