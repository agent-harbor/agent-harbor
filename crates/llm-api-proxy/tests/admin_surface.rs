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
//! - **Rotating provider** (`tests/support/rotating_provider.rs`, through
//!   `tests/support/shim_host.rs`): ChatGPT's backend for two held logins,
//!   answering a model request of a limited login family with OpenAI's
//!   `usage_limit_reached`. Justification: the switching counters count real
//!   switches, and a switch needs an account to hit its usage limit on
//!   demand, which a real provider cannot be made to do (and a test must
//!   never present a token to one). Everything between the provider and the
//!   agent is real: the `serve-remote` binary, the device relay's shim link
//!   and the shim writing Goose's login store. Goose's requests are written
//!   by the test in the shape Goose 1.50.1 sends them, as in
//!   `credential_shim_link.rs` (Goose is not installed on the test hosts).
//! - The device tokens, admin tokens, session API keys and provider keys are
//!   throwaway test values; nothing here touches a real credential.

use ah_process_output::ReliableOutput;
#[cfg(unix)]
#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[cfg(unix)]
#[path = "support/shim_host.rs"]
mod shim_host;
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

/// Whether `name` is a metric or label name of the text format
/// (`[a-zA-Z_:][a-zA-Z0-9_:]*`; label names exclude `:`).
fn is_metric_name(name: &str, colon: bool) -> bool {
    let mut chars = name.chars();
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || (colon && c == ':');
    chars.next().is_some_and(|first| allowed(first) && !first.is_ascii_digit())
        && chars.all(allowed)
}

/// Parse `{name="value",...}` (after the metric name) of a sample line:
/// `Some(rest after the closing brace)` when every label is well formed.
fn parse_labels(text: &str) -> Option<&str> {
    let mut rest = text.strip_prefix('{')?;
    loop {
        if let Some(after) = rest.strip_prefix('}') {
            return Some(after);
        }
        let eq = rest.find('=')?;
        if !is_metric_name(&rest[..eq], false) {
            return None;
        }
        let mut chars = rest[eq + 1..].char_indices();
        if chars.next()?.1 != '"' {
            return None;
        }
        // The value: `\\`, `\"` and `\n` are its only escapes.
        let mut end = None;
        while let Some((index, c)) = chars.next() {
            match c {
                '\\' => match chars.next()?.1 {
                    '\\' | '"' | 'n' => {}
                    _ => return None,
                },
                '"' => {
                    end = Some(eq + 1 + index + 1);
                    break;
                }
                '\n' => return None,
                _ => {}
            }
        }
        rest = &rest[end?..];
        // Labels are separated by `,`; anything else must close the set.
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else if !rest.starts_with('}') {
            return None;
        }
    }
}

/// The exposition parses as the text format 0.0.4
/// (<https://prometheus.io/docs/instrumenting/exposition_formats/#text-format-details>):
/// every family has one `# HELP` and one `# TYPE` line before its samples,
/// every sample line is `name[{labels}] value` with a sample name of the
/// family most recently typed (a summary's `_sum` and `_count`, a
/// histogram's `_bucket`, `_sum` and `_count`), a float
/// value and no timestamp, and no family is described twice. Returns the
/// family names.
fn assert_exposition_parses(log: &mut TestLog, label: &str, text: &str) -> Vec<String> {
    let mut families: Vec<String> = Vec::new();
    let mut helped: Vec<String> = Vec::new();
    let mut current: Option<(String, String)> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# HELP ") {
            let name = rest.split(' ').next().unwrap_or_default();
            log.check(
                is_metric_name(name, true) && !helped.iter().any(|seen| seen == name),
                format!("{label}: one well-formed HELP for {name}"),
            );
            helped.push(name.to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (name, kind) = rest.split_once(' ').unwrap_or((rest, ""));
            log.check(
                ["counter", "gauge", "summary", "histogram", "untyped"].contains(&kind),
                format!("{label}: {name} has a known type ({kind:?})"),
            );
            log.check(
                helped.last().map(String::as_str) == Some(name)
                    && !families.iter().any(|seen| seen == name),
                format!("{label}: {name} is typed once, right after its HELP"),
            );
            families.push(name.to_string());
            current = Some((name.to_string(), kind.to_string()));
            continue;
        }
        log.check(
            !line.is_empty() && !line.starts_with('#'),
            format!("{label}: no blank or stray comment line ({line:?})"),
        );
        let name_end = line.find(['{', ' ']).unwrap_or(line.len());
        let name = &line[..name_end];
        let rest = if line[name_end..].starts_with('{') {
            parse_labels(&line[name_end..])
        } else {
            Some(&line[name_end..])
        };
        let value = rest.and_then(|rest| rest.strip_prefix(' '));
        let parsed = value.is_some_and(|value| {
            !value.contains(' ')
                && (value.parse::<f64>().is_ok() || ["NaN", "+Inf", "-Inf"].contains(&value))
        });
        log.check(
            parsed,
            format!("{label}: sample line is well formed: {line:?}"),
        );
        let of_family = current.as_ref().is_some_and(|(family, kind)| {
            name == family
                || ((kind == "summary" || kind == "histogram")
                    && (name == format!("{family}_sum") || name == format!("{family}_count")))
                || (kind == "histogram" && name == format!("{family}_bucket"))
        });
        log.check(
            of_family,
            format!("{label}: sample {name} follows its family's HELP and TYPE"),
        );
    }
    log.check(
        helped.len() == families.len(),
        format!("{label}: every HELP has its TYPE"),
    );
    families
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

/// Every family `serve-remote` exports (`specs/Remote-LLM-Proxy.md`
/// § Metrics), without the prefix.
const SERVE_REMOTE_FAMILIES: [&str; 61] = [
    "requests_total",
    // OBS-AREQ19 (OBS-M16): every request the listener answers, in the hub's
    // `ah_hub_http_*` shape.
    "http_requests_total",
    "http_request_duration_seconds",
    "http_requests_in_flight",
    // The cold-cache classifier's class counter (LOSS-AREQ4, LSM8): written
    // from the first scrape, unlike the three loss families.
    "cold_cache_classified_turns_total",
    "active_requests",
    "request_duration_seconds",
    "credential_wait_seconds_total",
    "rate_limit_wait_seconds_total",
    "account_healthy",
    "account_health_state",
    // OBS-AREQ17 (EWS11): the selection and admission counters.
    "account_reset_order_bindings_total",
    "admission_decisions_total",
    "account_max_concurrent_sessions",
    "account_over_cap_bindings_total",
    "account_limit_events_total",
    "account_weekly_limit_interrupted_sessions_total",
    // RUM-AREQ1, RUM-AREQ2 (EWS12 S1): the usage tokens and coverage.
    "usage_tokens_total",
    "usage_reasoning_tokens_total",
    "usage_exchanges_total",
    // RUM-AREQ3 (EWS12 S2): the list-price dollars and the unpriced exchanges.
    "usage_list_price_cost_usd_total",
    "usage_unpriced_exchanges_total",
    // M6c: the served requests' tokens per account and kind, which the window
    // meter's weight fit reads (every configured account's four series from
    // the first scrape).
    "account_tokens_total",
    // RUM-AREQ4 (EWS12 S3): the API-key rate-limit headroom.
    "account_ratelimit_limit",
    "account_ratelimit_remaining",
    "account_ratelimit_reset_timestamp_seconds",
    // MAS-AREQ7 (EWS5): new bindings by decision reason and days to the weekly reset.
    "account_bindings_total",
    // RLP-AREQ7: an account its organization refuses and the re-checks of it.
    "account_health_cause",
    "account_refused_since_timestamp_seconds",
    "account_refusal_last_recheck_timestamp_seconds",
    "account_refusal_rechecks_total",
    "account_refusal_resolved_timestamp_seconds",
    "account_limited",
    "account_window_utilization_ratio",
    "account_window_reset_timestamp_seconds",
    "capture_sessions_active",
    "account_live_sessions",
    // EWS14 D4: the live sessions by the time since their last inference.
    "account_live_sessions_by_idle",
    "live_tokens_active",
    "live_connections",
    "attached_shims",
    "switch_not_adopted_versions",
    "account_switches_total",
    "switch_shim_outcomes_total",
    "limits_passed_on_total",
    "ingest_buffer_entries",
    "ingest_dropped_total",
    "ingest_rejected_total",
    // LRC-AREQ1 "Record numbers", LSM8-D16: the usage feed's drops by reason.
    "usage_feed_dropped_total",
    "token_verifier_last_good_tokens",
    "token_verifier_stale_acceptances_total",
    // LOSS-AREQ1: the unspent limits of the windows that ended.
    "account_unspent_limit_loss_ratio_total",
    "account_windows_ended_total",
    // LOSS-AREQ3: the cold-cache loss of every served account, at 0 for each
    // cause from the first scrape (LOSS-AREQ7).
    "cold_cache_turns_total",
    "cold_cache_write_tokens_total",
    "cold_cache_loss_input_token_equivalents_total",
    // LOSS-AREQ6: the refresh behind them, which a scrape never waits on.
    "loss_last_refresh_timestamp_seconds",
    "loss_history_reads_total",
    // LOSS-AREQ2: the at-risk gauges of the windows that still run.
    "account_unspent_ratio",
    "account_hours_to_reset",
    "ca_not_after_timestamp_seconds",
];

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
        .reliable_output()
        .expect("run serve-remote");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "serve-remote started: {stderr}");
    assert!(
        stderr.contains("--admin-listen needs --admin-auth"),
        "the refusal names the missing flag: {stderr}"
    );
}

/// `serve-remote` with `extra` admin flags does not start, and its error
/// contains `expected`.
async fn serve_remote_refuses_to_start(extra: &[&str], expected: &str) {
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    let hashes = write_admin_hashes(work.path());
    let output = Command::new(proxy_binary())
        .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
        .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
        .args(["serve-remote", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&setup.state_dir)
        .args(["--public-name", PUBLIC_NAME, "--device-tokens"])
        .arg(&setup.tokens_file)
        .args(extra.iter().map(|arg| arg.replace("HASHES", &hashes.display().to_string())))
        .reliable_output()
        .expect("run serve-remote");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "serve-remote started with {extra:?}: {stderr}"
    );
    assert!(
        stderr.contains(expected),
        "the refusal for {extra:?} says {expected:?}: {stderr}"
    );
}

#[tokio::test]
async fn serve_remote_none_needs_a_loopback_admin_socket() {
    serve_remote_refuses_to_start(&["--admin-auth", "none"], "loopback").await;
    serve_remote_refuses_to_start(
        &["--admin-auth", "none", "--admin-listen", "0.0.0.0:0"],
        "loopback",
    )
    .await;
}

#[tokio::test]
async fn serve_remote_a_token_never_crosses_a_non_loopback_admin_socket() {
    serve_remote_refuses_to_start(
        &[
            "--admin-auth",
            "token-hashes:HASHES",
            "--admin-listen",
            "0.0.0.0:0",
        ],
        "would carry the admin token in clear",
    )
    .await;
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
        json["build"]["version"] == env!("CARGO_PKG_VERSION")
            && json["build"]["commit"].as_str().is_some_and(|commit| !commit.is_empty()),
        format!("the document names the build: {}", json["build"]),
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
    // MAS-AREQ7 (EWS5): the binding counts are metrics only; the status document
    // gains no field.
    log.check(
        json.get("bindings").is_none(),
        "the status document carries no binding counts",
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
            && json["switching"]["not_adopted"] == serde_json::json!([])
            && json["switching"]["switches"] == serde_json::json!([])
            && json["switching"]["shim_outcomes"] == serde_json::json!([])
            && json["switching"]["passed_on"] == serde_json::json!([]),
        "no shim, no demoted version, no switch, no limit passed on",
    );
    log.check(
        json["ingest"].is_null(),
        "no limit reporter without a server",
    );
    log.check(
        json["verifier"].is_null(),
        "no last good answers with a file verifier (decision Q117)",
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
        // EWS14 D4: the session answered an inference just now.
        format!("ah_llm_proxy_account_live_sessions_by_idle{{{account},idle=\"lt_5m\"}} 1"),
        format!("ah_llm_proxy_account_live_sessions_by_idle{{{account},idle=\"lt_30m\"}} 1"),
        format!("ah_llm_proxy_account_live_sessions_by_idle{{{account},idle=\"lt_3h\"}} 1"),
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
        "ah_llm_proxy_request_duration_seconds_count 1".to_string(),
    ] {
        log.check(
            text.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }
    let families = assert_exposition_parses(&mut log, "serve-remote metrics", &text);
    for family in SERVE_REMOTE_FAMILIES {
        log.check(
            families.iter().any(|name| name == &format!("ah_llm_proxy_{family}")),
            format!("metrics describes {family}"),
        );
    }
    // The build family every Agent Harbor component reports
    // (specs/Versioning-Strategy.md § Build info metric), outside the prefix.
    log.check(
        families.iter().filter(|name| *name == "ah_build_info").count() == 1,
        format!("metrics describes ah_build_info once: {families:?}"),
    );
    log.check(
        text.lines().any(|line| {
            line == format!(
                "ah_build_info{{component=\"llm-proxy\",version=\"{}\"}} 1",
                ah_domain_types::build_info_version()
            )
        }),
        "metrics carries the proxy's build sample",
    );
    log.check(
        families.len() == SERVE_REMOTE_FAMILIES.len() + 1,
        format!("metrics describes only the specified families: {families:?}"),
    );
    let not_after = json["ca"]["not_after"].as_str().expect("not_after");
    let not_after = chrono::DateTime::parse_from_rfc3339(not_after).expect("rfc3339").timestamp();
    log.check(
        text.lines()
            .any(|line| line == format!("ah_llm_proxy_ca_not_after_timestamp_seconds {not_after}")),
        "metrics reports the CA expiry",
    );
    assert_secret_free(&mut log, "metrics", &text);
}

/// A request with any method, target and extra header lines.
fn request_with(method: &str, target: &str, headers: &[(&str, &str)]) -> String {
    let extra: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!("{method} {target} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n{extra}content-length: 0\r\n\r\n")
}

/// The `status_class` the hub and the proxy give a status.
fn expected_status_class(status: u16) -> &'static str {
    match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        404 => "404",
        409 => "409",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

/// OBS-M16 `t_request_accounting_counts_every_request` (OBS-AREQ19): a
/// replay of requests of every shape the listener answers (public, refused,
/// unrouted, unknown, proxied, admin) is counted exactly, by route
/// template, method, status class and credential kind, 404s and 5xx
/// included, and the series carry no device, token, session or host.
#[tokio::test]
async fn t_request_accounting_counts_every_request() {
    let mut log = TestLog::new("t_request_accounting_counts_every_request");
    let work = tempfile::tempdir().expect("tempdir");
    let (provider, _reset) = provider_with_limit_headers(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let hashes = write_admin_hashes(work.path());
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let admin = bearer(ADMIN_TOKEN);
    let device = bearer(VALID_TOKEN);
    let unknown = bearer(UNKNOWN_TOKEN);

    // Opening the capture session is itself a request:
    // POST capture-sessions, a device token in Bearer form.
    let session = proxy.session_auth(&ca_pem).await;
    let messages = format!("/p/{PROVIDER_HOST}/v1/messages");
    let message_body = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;

    // (request, method label, route label, credential label)
    let replay: Vec<(String, &str, &str, &str)> = vec![
        (
            request_with("GET", "/.well-known/agent-harbor/proxy-ca.pem", &[]),
            "GET",
            "/.well-known/agent-harbor/proxy-ca.pem",
            "none",
        ),
        (
            request_with("GET", "/.well-known/agent-harbor/proxy-ca.json", &[]),
            "GET",
            "/.well-known/agent-harbor/proxy-ca.json",
            "none",
        ),
        (
            post(&messages, Some(&session), message_body),
            "POST",
            "/p/{host}/{path}",
            "bearer",
        ),
        (
            post(&messages, Some(&session), message_body),
            "POST",
            "/p/{host}/{path}",
            "bearer",
        ),
        (
            post(&messages, None, message_body),
            "POST",
            "/p/{host}/{path}",
            "none",
        ),
        (
            post(&messages, Some(&unknown), message_body),
            "POST",
            "/p/{host}/{path}",
            "bearer",
        ),
        (
            post(&messages, Some("Digest nonsense"), message_body),
            "POST",
            "/p/{host}/{path}",
            "other",
        ),
        (
            request_with(
                "GET",
                "/p/unrouted.example/v1/models",
                &[("Proxy-Authorization", &device)],
            ),
            "GET",
            "/p/{host}/{path}",
            "bearer",
        ),
        (
            request_with("GET", "/nothing-here", &[("Proxy-Authorization", &device)]),
            "GET",
            "unmatched",
            "bearer",
        ),
        (
            request_with("BREW", "/teapot", &[("Proxy-Authorization", &device)]),
            "other",
            "unmatched",
            "bearer",
        ),
        (
            request_with(
                "GET",
                "/.well-known/agent-harbor/capture-sessions/no-such-session/requests",
                &[("Proxy-Authorization", &device)],
            ),
            "GET",
            "/.well-known/agent-harbor/capture-sessions/{id}/requests",
            "bearer",
        ),
        (
            request_with(
                "CONNECT",
                "unrouted.example:443",
                &[("Proxy-Authorization", &device)],
            ),
            "CONNECT",
            "{authority}",
            "bearer",
        ),
        (
            request_with("CONNECT", "unrouted.example:443", &[]),
            "CONNECT",
            "{authority}",
            "none",
        ),
        // An admin token on a device endpoint is refused (403), and counted
        // under the endpoint: as presented in Proxy-Authorization it is a
        // bearer; in Authorization (the provider's header on a device
        // route) no proxy credential was presented.
        (
            post(&messages, Some(&admin), message_body),
            "POST",
            "/p/{host}/{path}",
            "bearer",
        ),
        (
            request_with("POST", &messages, &[("Authorization", &admin)]),
            "POST",
            "/p/{host}/{path}",
            "none",
        ),
        (
            request_with("GET", "/.well-known/agent-harbor/health", &[]),
            "GET",
            "/.well-known/agent-harbor/health",
            "none",
        ),
        (
            request_with(
                "GET",
                "/.well-known/agent-harbor/status",
                &[("Authorization", &admin)],
            ),
            "GET",
            "/.well-known/agent-harbor/status",
            "bearer",
        ),
        (
            request_with("GET", "/.well-known/agent-harbor/status", &[]),
            "GET",
            "/.well-known/agent-harbor/status",
            "none",
        ),
    ];

    let mut expected: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    *expected
        .entry(
            "method=\"POST\",route=\"/.well-known/agent-harbor/capture-sessions\",status_class=\"2xx\",credential_kind=\"bearer\""
                .to_string(),
        )
        .or_default() += 1;
    let mut classes = std::collections::BTreeSet::new();
    for (request, method, route, credential) in &replay {
        let response = fetch(proxy.addr(), &ca_pem, request).await;
        let class = expected_status_class(response.status);
        classes.insert(class);
        log.line(format!(
            "{} {route} {credential} -> {}",
            request.lines().next().unwrap_or_default(),
            response.status
        ));
        *expected
            .entry(format!(
                "method=\"{method}\",route=\"{route}\",status_class=\"{class}\",credential_kind=\"{credential}\""
            ))
            .or_default() += 1;
    }
    log.check(
        classes.contains("2xx") && classes.contains("4xx") && classes.contains("404"),
        format!("the replay covers answers, refusals and a 404: {classes:?}"),
    );

    let metrics = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with(
            "/.well-known/agent-harbor/metrics",
            &[("Authorization", admin.as_str())],
        ),
    )
    .await;
    let text = metrics.body_text();
    log.line(format!("metrics:\n{text}"));
    log.check(metrics.status == 200, "metrics answers 200");
    assert_exposition_parses(&mut log, "serve-remote metrics", &text);

    let prefix = "ah_llm_proxy_http_requests_total{";
    let mut counted: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(prefix) else {
            continue;
        };
        let (labels, value) = rest.split_once("} ").expect("a counter sample");
        counted.insert(
            labels.to_string(),
            value.parse::<f64>().expect("a count") as u64,
        );
    }
    log.check(
        counted == expected,
        format!(
            "every request is counted exactly once:\nexpected {expected:#?}\ncounted {counted:#?}"
        ),
    );
    let sent = replay.len() as u64 + 1;
    log.check(
        counted.values().sum::<u64>() == sent,
        format!("the counts add up to the {sent} requests sent"),
    );
    // Every answered request was timed, under the same labels less the status.
    let timed: u64 = text
        .lines()
        .filter_map(|line| line.strip_prefix("ah_llm_proxy_http_request_duration_seconds_count{"))
        .filter_map(|rest| rest.split_once("} ")?.1.parse::<f64>().ok())
        .map(|value| value as u64)
        .sum();
    log.check(timed == sent, format!("{timed} of {sent} requests timed"));
    // Only the scrape being answered is in flight.
    for line in text
        .lines()
        .filter(|line| line.starts_with("ah_llm_proxy_http_requests_in_flight{"))
    {
        let in_flight_now = line.starts_with(
            "ah_llm_proxy_http_requests_in_flight{route=\"/.well-known/agent-harbor/metrics\",credential_kind=\"bearer\"}",
        );
        log.check(
            line.ends_with(if in_flight_now { " 1" } else { " 0" }),
            format!("in flight: {line}"),
        );
    }
    // Bounded: no device, token, digest, session, or host the requests named.
    for identifier in [
        DEVICE_ID,
        VALID_TOKEN,
        UNKNOWN_TOKEN,
        ADMIN_TOKEN,
        "unrouted.example",
        "no-such-session",
        "/v1/messages",
        "/nothing-here",
        "/teapot",
    ] {
        log.check(
            !text
                .lines()
                .filter(|line| line.starts_with("ah_llm_proxy_http_"))
                .any(|line| line.contains(identifier)),
            format!("no request series names {identifier}"),
        );
    }
    assert_secret_free(&mut log, "metrics", &text);
}

/// A conversation the way an agent resends it (system block, `exchanges`
/// finished user/assistant exchanges, one new user message): each turn
/// extends the previous one, so its second-to-last block differs.
fn conversation_body(exchanges: usize) -> String {
    let mut messages = Vec::new();
    for index in 0..exchanges {
        messages.push(serde_json::json!({"role": "user", "content": [
            {"type": "text", "text": format!("question number {index}")}]}));
        messages.push(serde_json::json!({"role": "assistant", "content": [
            {"type": "text", "text": format!("answer number {index}")}]}));
    }
    messages.push(serde_json::json!({"role": "user", "content": [
        {"type": "text", "text": format!("question number {exchanges}")}]}));
    serde_json::json!({
        "model": "test-model",
        "system": [{"type": "text", "text": "You are a careful coding agent."}],
        "messages": messages,
    })
    .to_string()
}

/// The three cold-cache loss families (LOSS-AREQ3), with their prefix.
const COLD_CACHE_FAMILIES: [&str; 3] = [
    "ah_llm_proxy_cold_cache_turns_total",
    "ah_llm_proxy_cold_cache_write_tokens_total",
    "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total",
];

/// LOSS-T-16: a real `serve-remote` that completes turns exports the
/// cold-cache loss series, none before any turn, and after a restart on the
/// same state directory the restored series at 0 (LOSS-INV2, LOSS-AREQ7: the
/// ledger keeps the lifetime counters, each process exports what it counted,
/// so `increase()` never meets a series born at its lifetime value).
///
/// Mocks: the simulated provider (see the module documentation), which here
/// answers every request with a usage block that writes 10,000 tokens to the
/// 5-minute cache and reads none; a real provider cannot be made to forget
/// its cache on demand, and a test must not call one. Everything else (the
/// binary, its ledger file, the classifier, the exposition) is real.
#[tokio::test]
async fn serve_remote_exports_cold_cache_loss_after_a_turn_and_after_a_restart() {
    let mut log =
        TestLog::new("serve_remote_exports_cold_cache_loss_after_a_turn_and_after_a_restart");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start_with(
        work.path(),
        Arc::new(|_: &ObservedRequest| {
            let mut response = SimResponse::ok();
            response.body = serde_json::json!({
                "type": "message",
                "usage": {
                    "input_tokens": 40,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 10_000,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 10_000,
                        "ephemeral_1h_input_tokens": 0,
                    },
                    "output_tokens": 50,
                },
            })
            .to_string()
            .into_bytes();
            response
        }),
    )
    .await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let hashes = write_admin_hashes(work.path());
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let metrics_of = |proxy_addr, ca_pem: String| async move {
        fetch(
            proxy_addr,
            &ca_pem,
            &get_with(
                "/.well-known/agent-harbor/metrics",
                &[("Authorization", bearer(ADMIN_TOKEN).as_str())],
            ),
        )
        .await
        .body_text()
    };

    let proxy = setup.start(&mut log, "first").await;
    // The CA is generated by the first start.
    let ca_pem = setup.ca_pem();
    let before = metrics_of(proxy.addr(), ca_pem.clone()).await;
    // Before any turn the served account's series exist at 0, every family and
    // cause (LOSS-AREQ3, LOSS-AREQ7), so the first cold turn is a rise from 0
    // that increase() sees.
    for family in COLD_CACHE_FAMILIES {
        for cause in ["gap", "account_switch", "unknown"] {
            let line = format!(
                "{family}{{agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\",cause=\"{cause}\"}} 0"
            );
            log.check(
                before.lines().any(|candidate| candidate == line),
                format!("before any turn metrics has {line:?}"),
            );
        }
    }
    // The class counter (LOSS-AREQ4) is there from the first scrape, at 0.
    log.check(
        before
            .lines()
            .any(|line| line == "ah_llm_proxy_cold_cache_classified_turns_total{class=\"cold\"} 0"),
        "the class counter is zero-born",
    );

    // Two turns of one conversation: the second extends the first, reads
    // nothing and writes the cache again.
    let session = proxy.session_auth(&ca_pem).await;
    for exchanges in [0, 1] {
        let response = fetch(
            proxy.addr(),
            &ca_pem,
            &post(
                &format!("/p/{PROVIDER_HOST}/v1/messages"),
                Some(&session),
                &conversation_body(exchanges),
            ),
        )
        .await;
        log.check(response.status == 200, "the proxied turn succeeded");
    }
    let after = metrics_of(proxy.addr(), ca_pem.clone()).await;
    log.line(format!("metrics after two turns:\n{after}"));
    for family in COLD_CACHE_FAMILIES {
        log.check(
            after.contains(&format!("# TYPE {family} counter")),
            format!("{family} has its TYPE line"),
        );
    }
    // Inside the cache lifetime and still cold: the cause is `unknown`.
    let labels = format!("agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\",cause=\"unknown\"");
    let expected = [
        format!("ah_llm_proxy_cold_cache_turns_total{{{labels}}} 1"),
        format!("ah_llm_proxy_cold_cache_write_tokens_total{{{labels}}} 10000"),
        format!("ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{{{labels}}} 11500"),
    ];
    for line in &expected {
        log.check(
            after.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }
    assert_secret_free(&mut log, "metrics", &after);
    drop(proxy);

    // A restart on the same state directory: the series come back from the
    // ledger before any new turn, at 0 (the restored value is the process'
    // baseline), and so does the class counter.
    let restarted = setup.start(&mut log, "second").await;
    let rebuilt = metrics_of(restarted.addr(), ca_pem.clone()).await;
    log.line(format!("metrics after the restart:\n{rebuilt}"));
    let restored = [
        format!("ah_llm_proxy_cold_cache_turns_total{{{labels}}} 0"),
        format!("ah_llm_proxy_cold_cache_write_tokens_total{{{labels}}} 0"),
        format!("ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{{{labels}}} 0"),
        "ah_llm_proxy_cold_cache_classified_turns_total{class=\"cold\"} 0".to_string(),
    ];
    for line in &restored {
        log.check(
            rebuilt.lines().any(|candidate| candidate == line),
            format!("after a restart metrics has {line:?}"),
        );
    }
}

/// The unreadable-ledger fallback of `serve-remote` (LSM4, accepted by the
/// manager 2026-11-17; `specs/Loss-Metrics.md` Design, "Production wiring"):
/// a cold-cache ledger that cannot be replayed must not stop the proxy, must
/// not be rewritten, and must be reported once as an error, while the
/// counters keep counting in memory.
///
/// The ledger here is a real file in the real state directory whose second
/// line is not JSON (the damage the replay refuses; a torn last line would be
/// cut off instead). It is given `0640` so that a rewrite that recreates the
/// file with the proxy's `0600` shows in the mode as well as in the bytes,
/// the inode and the modification time. No permission trick is used to make
/// it unreadable, so the test means the same for root as for any user.
///
/// Mocks: the simulated provider, as in the LOSS-T-16 test above.
#[cfg(unix)]
#[tokio::test]
async fn serve_remote_with_an_unreadable_cold_cache_ledger_counts_in_memory_and_leaves_the_file() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let mut log = TestLog::new(
        "serve_remote_with_an_unreadable_cold_cache_ledger_counts_in_memory_and_leaves_the_file",
    );
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start_with(
        work.path(),
        Arc::new(|_: &ObservedRequest| {
            let mut response = SimResponse::ok();
            response.body = serde_json::json!({
                "type": "message",
                "usage": {
                    "input_tokens": 40,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 10_000,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 10_000,
                        "ephemeral_1h_input_tokens": 0,
                    },
                    "output_tokens": 50,
                },
            })
            .to_string()
            .into_bytes();
            response
        }),
    )
    .await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let hashes = write_admin_hashes(work.path());
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);

    // The damaged ledger, in place before the proxy starts.
    std::fs::create_dir_all(&setup.state_dir).expect("state dir");
    std::fs::set_permissions(&setup.state_dir, std::fs::Permissions::from_mode(0o700))
        .expect("state dir mode");
    let ledger = setup.state_dir.join("cold-cache-ledger.jsonl");
    let damaged = b"{\"seq\":1}\nthis line is not json\n{\"seq\":3}\n";
    std::fs::write(&ledger, damaged).expect("write the damaged ledger");
    std::fs::set_permissions(&ledger, std::fs::Permissions::from_mode(0o640)).expect("ledger mode");
    let before = std::fs::metadata(&ledger).expect("ledger metadata");

    let proxy = setup.start(&mut log, "damaged").await;
    let ca_pem = setup.ca_pem();
    let session = proxy.session_auth(&ca_pem).await;
    for exchanges in [0, 1] {
        let response = fetch(
            proxy.addr(),
            &ca_pem,
            &post(
                &format!("/p/{PROVIDER_HOST}/v1/messages"),
                Some(&session),
                &conversation_body(exchanges),
            ),
        )
        .await;
        log.check(
            response.status == 200,
            "a turn is served although the ledger cannot be read",
        );
    }

    // The counters count in memory.
    let metrics = fetch(
        proxy.addr(),
        &ca_pem,
        &get_with(
            "/.well-known/agent-harbor/metrics",
            &[("Authorization", bearer(ADMIN_TOKEN).as_str())],
        ),
    )
    .await
    .body_text();
    let labels = format!("agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\",cause=\"unknown\"");
    for line in [
        format!("ah_llm_proxy_cold_cache_turns_total{{{labels}}} 1"),
        format!("ah_llm_proxy_cold_cache_write_tokens_total{{{labels}}} 10000"),
        format!("ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{{{labels}}} 11500"),
    ] {
        log.check(
            metrics.lines().any(|candidate| candidate == line),
            format!("the in-memory feed counted the turns: {line:?}"),
        );
    }

    // One error log, and nothing that looks like a panic.
    let output = proxy.output();
    let failures = output
        .lines()
        .filter(|line| line.contains("cannot open the cold-cache account ledger"))
        .count();
    log.check(
        failures == 1,
        format!("exactly one error log for the unreadable ledger, saw {failures}"),
    );
    log.check(
        output
            .lines()
            .any(|line| line.contains("ERROR") && line.contains("cold-cache account ledger")),
        "the failure is logged at error level",
    );
    log.check(!output.contains("panicked"), "the proxy did not panic");

    // Stop the proxy and compare the file with what it was: the turns above
    // were counted in memory, so none of them may have reached the file.
    drop(proxy);
    let after = std::fs::metadata(&ledger).expect("ledger metadata after");
    log.check(
        std::fs::read(&ledger).expect("read the ledger") == damaged,
        "the ledger's bytes are unchanged",
    );
    log.check(
        (
            before.ino(),
            before.mtime(),
            before.mtime_nsec(),
            before.mode(),
        ) == (after.ino(), after.mtime(), after.mtime_nsec(), after.mode()),
        format!("the ledger's inode, modification time and mode are unchanged: {after:?}"),
    );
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
    // `none` is for the loopback admin socket: the listener devices connect
    // to answers the admin routes as a disabled surface, to anyone.
    for path in [
        "/.well-known/agent-harbor/status",
        "/.well-known/agent-harbor/metrics",
    ] {
        let main = fetch(proxy.addr(), &setup.ca_pem(), &get_with(path, &[])).await;
        log.check(
            main.status == 404 && error_code(&main) == "admin_surface_disabled",
            format!(
                "the main listener does not serve {path} under none: {} {}",
                main.status,
                main.body_text()
            ),
        );
    }
    let health = fetch(
        proxy.addr(),
        &setup.ca_pem(),
        &get_with("/.well-known/agent-harbor/health", &[]),
    )
    .await;
    log.check(
        health.status == 200,
        "liveness stays public on the main listener",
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
        .reliable_output()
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
// serve-remote: the switching counters
// ---------------------------------------------------------------------------

/// A throwaway credential-shim key (the shim's half of the link's secret).
#[cfg(unix)]
const SHIM_KEY: &str = "5e1f0e5e1f0e5e1f0e5e1f0e5e1f0e5e1f0e5e1f0e5e1f0e5e1f0e5e1f0e5e1f";

/// A shim host ([`shim_host::Host`]: two held ChatGPT logins on the rotating
/// provider) whose admin surface opens to [`ADMIN_TOKEN`]. The returned
/// directory holds the hashes file and must outlive the host.
#[cfg(unix)]
async fn admin_shim_host(log: &mut TestLog, run: &str) -> (shim_host::Host, tempfile::TempDir) {
    let admin_dir = tempfile::tempdir().expect("tempdir");
    let hashes = write_admin_hashes(admin_dir.path());
    let host = shim_host::Host::start_with(log, run, |setup| {
        setup.extra_args.extend([
            "--admin-auth".to_string(),
            format!("token-hashes:{}", hashes.display()),
        ]);
    })
    .await;
    (host, admin_dir)
}

/// The host's status (parsed and as text) and its exposition, read with the
/// admin token; the exposition must parse.
#[cfg(unix)]
async fn switching_documents(
    log: &mut TestLog,
    host: &shim_host::Host,
    label: &str,
) -> (serde_json::Value, String, String) {
    let admin = bearer(ADMIN_TOKEN);
    let headers = [("Authorization", admin.as_str())];
    let status = fetch(
        host.proxy.addr(),
        &host.ca_pem,
        &get_with("/.well-known/agent-harbor/status", &headers),
    )
    .await;
    let status_text = status.body_text();
    log.line(format!("{label} status: {status_text}"));
    log.check(status.status == 200, format!("{label}: status answers 200"));
    let json: serde_json::Value = serde_json::from_slice(&status.body).expect("status JSON");
    let metrics = fetch(
        host.proxy.addr(),
        &host.ca_pem,
        &get_with("/.well-known/agent-harbor/metrics", &headers),
    )
    .await;
    let metrics_text = metrics.body_text();
    log.line(format!("{label} metrics:\n{metrics_text}"));
    log.check(
        metrics.status == 200,
        format!("{label}: metrics answers 200"),
    );
    assert_exposition_parses(log, &format!("{label} metrics"), &metrics_text);
    (json, status_text, metrics_text)
}

/// Neither document carries a token, a token digest, a device id, a capture
/// session id, a provider-issued token, a placeholder login or the shim key
/// of the test (`extra`: the run's own values).
#[cfg(unix)]
fn assert_switching_documents_secret_free(
    log: &mut TestLog,
    host: &shim_host::Host,
    label: &str,
    text: &str,
    extra: &[&str],
) {
    let digests = [VALID_TOKEN, shim_host::OTHER_TOKEN, ADMIN_TOKEN].map(sha256_hex);
    let issued = host.sim.issued_tokens();
    log.check(!issued.is_empty(), "the provider issued tokens to look for");
    let mut secrets: Vec<&str> = vec![
        VALID_TOKEN,
        shim_host::OTHER_TOKEN,
        ADMIN_TOKEN,
        SHIM_KEY,
        DEVICE_ID,
        "test-device-2",
        shim_host::THIS_DEVICE,
    ];
    secrets.extend(digests.iter().map(String::as_str));
    secrets.extend(issued.iter().map(String::as_str));
    secrets.extend(extra.iter().copied().filter(|value| !value.is_empty()));
    for secret in secrets {
        log.check(
            !text.contains(secret),
            format!("{label} carries no {}", &secret[..secret.len().min(12)]),
        );
    }
}

/// The value of the unlabelled sample `name` in an exposition.
#[cfg(unix)]
fn sample_value(text: &str, name: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(&format!("{name} "))?.parse().ok())
}

/// A session switched off a limited account through the real device relay's
/// shim link (M1, Goose 1.50.1) is counted once as a switch for its reason
/// and once each as an acknowledged order and an adoption, in the status
/// document and the exposition, under the session's agent; the counts were
/// zero before the switch. Neither document carries a secret of the run.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_remote_counts_a_switch_its_shim_order_and_its_adoption() {
    use ah_credentials::switch_shim::ShimKey;
    let mut log = TestLog::new("serve_remote_counts_a_switch_its_shim_order_and_its_adoption");
    let (host, _admin_dir) = admin_shim_host(&mut log, "admin-switch").await;
    let (session, account, descriptor) =
        host.open_goose(&mut log, VALID_TOKEN, "ah-admin-switch").await;
    let root = shim_host::goose_root(&descriptor);
    let placeholder = |root: &Path| {
        shim_host::read_tokens(root)["access_token"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let placeholder_before = placeholder(root.path());
    let relay = host.relay(&session, VALID_TOKEN).await;
    let link = relay.credential_shim_link().expect("a device relay has a shim link");
    let shim =
        tokio::spawn(link.serve(shim_host::launch(root.path()), ShimKey::from_text(SHIM_KEY)));
    host.wait_for_event(&mut log, &session, "shim_attached").await;

    let (before, _, metrics) = switching_documents(&mut log, &host, "before").await;
    log.check(
        before["switching"]["switches"] == serde_json::json!([])
            && before["switching"]["shim_outcomes"] == serde_json::json!([])
            && before["switching"]["attached_shims"] == 1,
        "before the switch: the shim is attached and nothing is counted",
    );
    log.check(
        !metrics.lines().any(|line| {
            line.starts_with("ah_llm_proxy_account_switches_total{")
                || line.starts_with("ah_llm_proxy_switch_shim_outcomes_total{")
        }),
        "before the switch: the switching families have no sample",
    );

    // The session's account hits its usage limit (an hour away): M1 answers
    // the pending request with the retryable 503, and the retry, carrying
    // the login the shim wrote, is served on the other account.
    host.sim.limit_family(host.families[&account], 3600);
    let answered = host.goose_request(&session, root.path()).await;
    log.check(
        answered.status == 503,
        format!(
            "M1 answers the faulted request with 503: {}",
            answered.status
        ),
    );
    let retried = host.goose_request(&session, root.path()).await;
    log.check(
        retried.status == 200,
        format!("the retry on the new account is served: {}", retried.status),
    );
    host.wait_for_event(&mut log, &session, "switch_adopted").await;
    let placeholder_after = placeholder(root.path());

    let (after, status_text, metrics) = switching_documents(&mut log, &host, "after").await;
    log.check(
        after["switching"]["switches"]
            == serde_json::json!([{ "agent": "goose", "reason": "rate_limit", "count": 1 }]),
        "the switch is counted once, for its reason, under the session's agent",
    );
    log.check(
        after["switching"]["shim_outcomes"]
            == serde_json::json!([
                { "agent": "goose", "outcome": "ordered", "reason": null, "count": 1 },
                { "agent": "goose", "outcome": "adopted", "reason": null, "count": 1 },
            ]),
        "the acknowledged order and the adoption are counted once each",
    );
    log.check(
        after["sessions"]["live_tokens"] == 1,
        "the shim link holds the one live device token",
    );
    for line in [
        "ah_llm_proxy_account_switches_total{agent=\"goose\",reason=\"rate_limit\"} 1",
        "ah_llm_proxy_switch_shim_outcomes_total{agent=\"goose\",outcome=\"ordered\",reason=\"\"} 1",
        "ah_llm_proxy_switch_shim_outcomes_total{agent=\"goose\",outcome=\"adopted\",reason=\"\"} 1",
        "ah_llm_proxy_attached_shims 1",
        "ah_llm_proxy_live_tokens_active 1",
    ] {
        log.check(
            metrics.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }
    log.check(
        sample_value(&metrics, "ah_llm_proxy_live_connections").is_some_and(|open| open >= 1.0),
        "live_connections counts the shim link",
    );
    let run_values = [
        session.as_str(),
        "ah-admin-switch",
        placeholder_before.as_str(),
        placeholder_after.as_str(),
    ];
    for (label, text) in [("status", &status_text), ("metrics", &metrics)] {
        assert_switching_documents_secret_free(&mut log, &host, label, text, &run_values);
    }
    shim.abort();
    let _ = shim.await;
    drop(relay);
}

/// A switched session without a shim is counted as a switch and as a
/// substitution for `no_shim`, in both documents.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_remote_counts_a_switch_without_a_shim_as_substituted() {
    let mut log = TestLog::new("serve_remote_counts_a_switch_without_a_shim_as_substituted");
    let (host, _admin_dir) = admin_shim_host(&mut log, "admin-noshim").await;
    let (session, account, descriptor) =
        host.open_goose(&mut log, VALID_TOKEN, "ah-admin-noshim").await;
    let root = shim_host::goose_root(&descriptor);
    host.sim.limit_family(host.families[&account], 3600);
    let answered = host.goose_request(&session, root.path()).await;
    log.check(
        answered.status == 200,
        format!(
            "without a shim the request is replayed on the other account: {}",
            answered.status
        ),
    );
    host.wait_for_event(&mut log, &session, "account_switched").await;

    let (json, status_text, metrics) = switching_documents(&mut log, &host, "after").await;
    log.check(
        json["switching"]["switches"]
            == serde_json::json!([{ "agent": "goose", "reason": "rate_limit", "count": 1 }]),
        "the switch is counted",
    );
    log.check(
        json["switching"]["shim_outcomes"]
            == serde_json::json!([
                { "agent": "goose", "outcome": "substituted", "reason": "no_shim", "count": 1 },
            ]),
        "the substitution is counted with its reason",
    );
    for line in [
        "ah_llm_proxy_account_switches_total{agent=\"goose\",reason=\"rate_limit\"} 1",
        "ah_llm_proxy_switch_shim_outcomes_total{agent=\"goose\",outcome=\"substituted\",reason=\"no_shim\"} 1",
        "ah_llm_proxy_attached_shims 0",
    ] {
        log.check(
            metrics.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }
    let tokens = shim_host::read_tokens(root.path());
    let placeholder = tokens["access_token"].as_str().unwrap_or_default();
    let run_values = [session.as_str(), "ah-admin-noshim", placeholder];
    for (label, text) in [("status", &status_text), ("metrics", &metrics)] {
        assert_switching_documents_secret_free(&mut log, &host, label, text, &run_values);
    }
}

// ---------------------------------------------------------------------------
// proxy
// ---------------------------------------------------------------------------

/// Every family `proxy` exports, in order (`specs/Remote-LLM-Proxy.md`
/// § Metrics), without the prefix.
const PROXY_FAMILIES: [&str; 11] = [
    "requests_total",
    "active_requests",
    "request_duration_seconds",
    "credential_wait_seconds_total",
    "rate_limit_wait_seconds_total",
    "prompt_tokens_total",
    "completion_tokens_total",
    "prepared_sessions",
    "backend_healthy",
    "backend_circuit_open",
    "backend_active_requests",
];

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

/// `text` without its ANSI SGR sequences (`ESC [ ... m`): the proxy colours
/// its log even when it writes to a file.
fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

/// specs/Fleet-Observability.md § 3.5: the forwarding proxy logs
/// `llm_proxy_started` with its mode and address. It is never exposed
/// (`llm_proxy_exposed`): beyond loopback it starts only with a client token
/// mode, so its provider key is served to authenticated clients only. Its log
/// is everything the process wrote.
#[tokio::test]
async fn the_proxy_logs_its_start_and_is_never_exposed() {
    let mut log = TestLog::new("proxy_logs_its_start_and_exposure");
    let logged = |dir: &Path| {
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        strip_ansi(&format!(
            "{}\n{}",
            read("proxy.stdout"),
            read("proxy.stderr")
        ))
    };
    let wait_for_start = |dir: &Path| {
        let dir = dir.to_path_buf();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let text = logged(&dir);
                if text.contains("llm_proxy_started") || tokio::time::Instant::now() > deadline {
                    return text;
                }
                sleep(Duration::from_millis(50)).await;
            }
        }
    };

    let loopback = tempfile::tempdir().expect("tempdir");
    let _quiet = ForwardingProxy::start(&mut log, loopback.path(), &[]).await;
    let text = wait_for_start(loopback.path()).await;
    let started: Vec<&str> =
        text.lines().filter(|line| line.contains("llm_proxy_started")).collect();
    log.line(format!("loopback start: {started:?}"));
    log.check(started.len() == 1, "the start is logged once");
    log.check(
        started.iter().all(|line| {
            line.contains("INFO") && line.contains("mode=\"proxy\"") && line.contains("127.0.0.1:")
        }),
        "the start names the mode and the address",
    );
    log.check(
        !text.contains("llm_proxy_exposed"),
        "a loopback proxy is not exposed",
    );

    // Beyond loopback the proxy starts only with a client token mode
    // (`--client-auth none` is loopback-only), so it is not exposed there
    // either.
    let open = tempfile::tempdir().expect("tempdir");
    let client_hashes = open.path().join("client-token-hashes");
    std::fs::write(
        &client_hashes,
        format!("{} ci\n", sha256_hex("ahcl_test_client_token_start_log")),
    )
    .expect("write client hashes");
    let _open = ForwardingProxy::start(
        &mut log,
        open.path(),
        &[
            "--host".into(),
            "0.0.0.0".into(),
            "--client-auth".into(),
            format!("token-hashes:{}", client_hashes.display()),
        ],
    )
    .await;
    let text = wait_for_start(open.path()).await;
    let started: Vec<&str> =
        text.lines().filter(|line| line.contains("llm_proxy_started")).collect();
    log.line(format!("authenticated open start: {started:?}"));
    log.check(
        started.len() == 1 && started[0].contains("0.0.0.0:"),
        "the authenticated start names the non-loopback address",
    );
    log.check(
        !text.contains("llm_proxy_exposed"),
        "a proxy that authenticates its clients is not exposed",
    );
    log.check(
        !text.contains("invented-unused-default-provider-key"),
        "the provider key is not logged",
    );
}

/// A local inference backend serving three models, one per outcome under
/// test: `good-m` answers a chat completion, `down-m` answers `502`, and
/// `garbled-m` answers `200` with a body that is not JSON and quotes a
/// credential.
///
/// # Mock
///
/// Justification: the outcomes are the upstream's, and a real inference
/// server cannot be made to fail on demand; everything between it and the
/// client is the real `llm-api-proxy proxy` process.
async fn three_outcome_backend() -> String {
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .route(
            "/v1/models",
            get(|| async {
                r#"{"data":[{"id":"good-m"},{"id":"down-m"},{"id":"garbled-m"}]}"#
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|body: String| async move {
                let model = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|body| body["model"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                match model.as_str() {
                    "down-m" => (
                        StatusCode::BAD_GATEWAY,
                        r#"{"error":{"message":"the GPU is gone"}}"#.to_string(),
                    ),
                    "garbled-m" => (
                        StatusCode::OK,
                        format!("<html>proxy said {GARBLED_CANARY}</html>"),
                    ),
                    _ => (
                        StatusCode::OK,
                        serde_json::json!({
                            "id": "chatcmpl-1",
                            "object": "chat.completion",
                            "created": 0,
                            "model": model,
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "hi"},
                                "finish_reason": "stop",
                            }],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                        })
                        .to_string(),
                    ),
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
    let addr = listener.local_addr().expect("backend addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// A throwaway credential-shaped value the garbled backend quotes, which the
/// proxy's log must never carry (FOBS-AREQ4).
const GARBLED_CANARY: &str = "ahpx_backendquotedcanary0123456789";

#[tokio::test]
async fn the_proxy_logs_each_request_and_warns_about_a_failed_upstream_with_the_client_status() {
    let mut log = TestLog::new("proxy_logs_each_request_and_failed_upstreams");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = three_outcome_backend().await;
    let proxy =
        ForwardingProxy::start(&mut log, work.path(), &["--backends".into(), backend]).await;
    let logged = || {
        let read = |name: &str| std::fs::read_to_string(work.path().join(name)).unwrap_or_default();
        strip_ansi(&format!(
            "{}\n{}",
            read("proxy.stdout"),
            read("proxy.stderr")
        ))
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !logged().contains("Discovered local backend models") {
        if tokio::time::Instant::now() > deadline {
            log.fail(format!(
                "the backend's models were never indexed:\n{}",
                logged()
            ));
        }
        sleep(Duration::from_millis(50)).await;
    }

    let mut client_status = std::collections::HashMap::new();
    for model in ["good-m", "down-m", "garbled-m"] {
        let body = serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "hello"}],
        })
        .to_string();
        let response = plain_fetch(
            proxy.addr(),
            &plain_post("/v1/chat/completions", &[], &body),
        )
        .await;
        log.line(format!(
            "{model}: {} {}",
            response.status,
            response.body_text()
        ));
        client_status.insert(model, response.status);
    }

    let text = logged();
    let completed: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("llm_proxy_request_completed"))
        .collect();
    let failed: Vec<&str> =
        text.lines().filter(|line| line.contains("llm_proxy_upstream_failed")).collect();
    log.line(format!("completed: {completed:#?}"));
    log.line(format!("failed: {failed:#?}"));
    log.check(completed.len() == 3, "every request is logged once");
    log.check(
        completed
            .iter()
            .all(|line| line.contains("DEBUG") && line.contains("duration_ms=")),
        "the per-request lines are DEBUG and carry their duration",
    );
    let line_for = |lines: &[&str], model: &str| -> String {
        lines
            .iter()
            .find(|line| line.contains(&format!("model=\"{model}\"")))
            .map(|line| line.to_string())
            .unwrap_or_default()
    };
    let good = line_for(&completed, "good-m");
    log.check(
        good.contains("client_status=200") && good.contains("upstream_status=200"),
        "a served request names both statuses",
    );
    log.check(
        failed.len() == 2,
        "the two failed upstreams warn, the good one does not",
    );
    log.check(
        failed.iter().all(|line| line.contains("WARN") && line.contains("provider=")),
        "an upstream failure is a WARN naming the upstream",
    );
    let down = line_for(&completed, "down-m");
    log.check(
        down.contains("upstream_status=502")
            && down.contains(&format!("client_status={}", client_status["down-m"])),
        "a server error names the upstream's status and the client's",
    );
    // The client of a garbled answer is told of it in a 200 error document,
    // which is why the log carries the client's status beside the upstream's.
    let garbled_failure = failed.iter().find(|line| line.contains("upstream_status=200"));
    log.check(
        garbled_failure.is_some_and(|line| {
            line.contains(&format!("client_status={}", client_status["garbled-m"]))
                && line.contains("Failed to parse backend response")
        }),
        "an unreadable answer warns with the status the client got and the reason",
    );
    // The whole log, whichever line quotes the upstream's answer: the
    // `error` field's own scrub is checked by `request_log`'s unit tests,
    // since the log writer scrubs this token shape too.
    log.check(
        !text.contains(GARBLED_CANARY),
        "the credential the upstream quoted is not logged",
    );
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
        "ah_llm_proxy_request_duration_seconds_sum 0",
        "ah_llm_proxy_request_duration_seconds_count 0",
        "ah_llm_proxy_credential_wait_seconds_total 0",
        "ah_llm_proxy_rate_limit_wait_seconds_total 0",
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
    let families = assert_exposition_parses(&mut log, "proxy metrics", &text);
    // The specified families in order, then the build family every Agent
    // Harbor component reports (specs/Versioning-Strategy.md § Build info
    // metric).
    let expected: Vec<String> = PROXY_FAMILIES
        .iter()
        .map(|family| format!("ah_llm_proxy_{family}"))
        .chain(std::iter::once("ah_build_info".to_owned()))
        .collect();
    log.check(
        families == expected,
        format!("metrics describes exactly the specified families: {families:?}"),
    );
    log.check(
        !text.contains(SESSION_KEY) && !text.contains(ADMIN_TOKEN),
        "metrics carries neither the session key nor the admin token",
    );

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
    // The proxy's own port answers the admin routes as a disabled surface
    // under none, and only liveness stays public.
    let main = SocketAddr::from(([127, 0, 0, 1], proxy.port));
    for path in ["/status", "/metrics", "/.well-known/agent-harbor/status"] {
        let response = plain_fetch(main, &plain_get(path, &[])).await;
        log.check(
            response.status == 404,
            format!(
                "the proxy's own port does not serve {path} under none ({})",
                response.status
            ),
        );
    }
    let health = plain_fetch(main, &plain_get("/health", &[])).await;
    log.check(
        health.status == 200,
        "liveness stays public on the proxy's own port",
    );
}

/// The proxy's own listener is plain HTTP: a token mode would carry the
/// admin token in clear on a non-loopback `--host`, so it does not start.
#[tokio::test]
async fn proxy_token_mode_refuses_a_non_loopback_host() {
    let work = tempfile::tempdir().expect("tempdir");
    let hashes = write_admin_hashes(work.path());
    let output = Command::new(proxy_binary())
        .args([
            "proxy",
            "--host",
            "0.0.0.0",
            "--port",
            "0",
            "--provider",
            "anthropic",
            "--api-key",
            "invented",
            "--admin-auth",
        ])
        .arg(format!("token-hashes:{}", hashes.display()))
        .reliable_output()
        .expect("run proxy");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "proxy started on 0.0.0.0 with a token: {stderr}"
    );
    assert!(
        stderr.contains("would carry the admin token in clear"),
        "the refusal says why: {stderr}"
    );
}

#[tokio::test]
async fn proxy_none_needs_a_loopback_admin_socket() {
    for extra in [
        &["--admin-auth", "none"][..],
        &["--admin-auth", "none", "--admin-listen", "0.0.0.0:0"][..],
    ] {
        let output = Command::new(proxy_binary())
            .args([
                "proxy",
                "--port",
                "0",
                "--provider",
                "anthropic",
                "--api-key",
                "invented",
            ])
            .args(extra)
            .reliable_output()
            .expect("run proxy");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "proxy started with {extra:?}: {stderr}"
        );
        assert!(
            stderr.contains("loopback"),
            "the refusal for {extra:?} names it: {stderr}"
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
        .reliable_output()
        .expect("run proxy");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "proxy started: {stderr}");
    assert!(
        stderr.contains("--admin-listen needs --admin-auth"),
        "the refusal names the missing flag: {stderr}"
    );
}
