// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude sessions on the remote proxy with Claude Code's claude.ai login
//! held by the proxy host (`specs/Remote-LLM-Proxy-Coverage.md` G2, decision
//! Q40), and with the static Claude credentials served without custody.
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with a real temporary `ah-credentials`
//! registry, as `remote_amp.rs` does. Devices are test clients: TLS to the
//! listener, a capture session for `claude`, then `CONNECT` tunnels carrying
//! the requests Claude Code sends with its placeholder login (a placeholder
//! bearer on `api.anthropic.com`, the placeholder refresh grant on
//! `platform.claude.com`).
//!
//! - A held Claude login serves two devices concurrently over several
//!   refresh cycles: the proxy refreshes it with Claude Code's JSON grant
//!   (its client id and the login's scopes), once per cycle, without reuse;
//!   a placeholder refresh on `platform.claude.com` is answered by the proxy
//!   with the login's scopes and never forwarded.
//! - Refresh failures are diagnosed with the held-login codes (Q23), a real
//!   refresh token presented by a device is refused and not forwarded, and
//!   every other request to `platform.claude.com` is refused.
//! - An API key and a minted setup token are presented without custody and
//!   carry no placeholder descriptor.
//! - A CA from before `platform.claude.com` joined the auth hosts refuses a
//!   held Claude session with `remote_proxy_ca_rotation_required` (Q26).
//!
//! # Mocks
//!
//! - **Rotating provider simulator** (`support/rotating_provider.rs`, Claude
//!   style): Anthropic's API and `platform.claude.com`'s token grant, with
//!   refresh-token rotation and reuse detection. Justification: no test may
//!   present a token to Anthropic, and the real token endpoint cannot be
//!   driven to rotate every two seconds or to fail on demand.
//!
//! Every token, key and account here is a fake test value.

#[path = "support/content_encoding.rs"]
mod content_encoding;
#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use rotating_provider::*;
use support::*;

/// The vault device id of the simulated proxy host.
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
const PLACEHOLDER: &str = "ah-proxy-managed";
const SECOND_TOKEN: &str = "ahpx_test_second_device_token_0003";
const SECOND_DEVICE_ID: &str = "test-device-2";
const ANTHROPIC_HOST: &str = "api.anthropic.com";
const CLAUDE_AUTH_HOST: &str = "platform.claude.com";
/// A fake Anthropic API key and a fake minted setup token.
const CLAUDE_API_KEY: &str = "sk-ant-api03-fake-proxy-host-key-0001";
const CLAUDE_SETUP_TOKEN: &str = "sk-ant-oat01-fake-proxy-host-setup-token-0001";

fn credentials_config(setup: &ProxySetup) -> ah_credentials::CredentialsConfig {
    ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    }
}

/// Mark this host as vault device [`THIS_DEVICE`].
fn mark_this_device(setup: &ProxySetup) {
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        serde_json::json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");
}

/// A proxy setup with no default account, routed to `sim`'s Claude hosts,
/// on a host that holds logins.
async fn claude_setup(work: &Path, sim: &RotatingProviderSim) -> ProxySetup {
    let mut setup = ProxySetup::bare(work);
    setup.routes.extend(sim.claude_route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    setup.add_device_token(SECOND_TOKEN, SECOND_DEVICE_ID);
    mark_this_device(&setup);
    setup
}

/// Store `login` as Claude account `name`, held by this host (as `ah
/// credentials import claude` leaves it on the proxy's store).
async fn add_held(setup: &ProxySetup, name: &str, login: serde_json::Value) {
    let agent = ah_credentials::AgentSoftware::Claude;
    setup.add_account(agent, name, login).await;
    let config = credentials_config(setup);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let entry = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name && account.agent == agent)
        .expect("entry");
    entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
}

/// The registry entry of Claude account `name`.
async fn entry(setup: &ProxySetup, name: &str) -> ah_credentials::Account {
    let config = credentials_config(setup);
    ah_credentials::storage::load_registry(&config)
        .await
        .expect("registry")
        .accounts
        .into_iter()
        .find(|account| account.name == name)
        .expect("entry")
}

/// Open a `claude` capture session with `token`; the answer.
async fn open_raw(
    proxy: &ProxyProcess,
    ca_pem: &str,
    token: &str,
    account: Option<&str>,
    ah_session_id: &str,
) -> HttpResponse {
    let mut request = serde_json::json!({ "ah_session_id": ah_session_id, "agent": "claude" });
    if let Some(account) = account {
        request["account"] = serde_json::Value::String(account.to_string());
    }
    open_capture_session(proxy.addr(), ca_pem, token, &request).await
}

/// Open a `claude` capture session with `token`; the parsed `201` body and
/// its `Proxy-Authorization`.
async fn open(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    token: &str,
    account: Option<&str>,
    ah_session_id: &str,
) -> (serde_json::Value, String) {
    let response = open_raw(proxy, ca_pem, token, account, ah_session_id).await;
    if response.status != 201 {
        log.fail(format!(
            "claude capture session {account:?}: {} {}",
            response.status,
            response.body_text()
        ));
    }
    let issued: serde_json::Value = serde_json::from_slice(&response.body).expect("201 JSON");
    log.line(format!("claude capture session: {issued}"));
    let auth = basic(&capture_session_id(&response), token);
    (issued, auth)
}

/// `request` (a complete HTTP/1.1 request) through a new tunnel to `host`.
async fn tunnel(
    proxy: &ProxyProcess,
    ca_pem: &str,
    host: &str,
    auth: &str,
    request: &str,
) -> HttpResponse {
    let (status, head, tunnel) =
        connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
    assert_eq!(status, 200, "CONNECT {host}: {head}");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), ca_pem, host).await.expect("tunnel TLS");
    exchange(&mut inner, request.as_bytes()).await
}

/// Claude Code's `POST /v1/messages` with its placeholder access token as
/// the bearer (subscription mode: the OAuth beta header).
fn messages_request() -> String {
    messages_request_offering(None)
}

/// [`messages_request`], with the agent's `Accept-Encoding` when given.
fn messages_request_offering(accept_encoding: Option<&str>) -> String {
    let access = ah_credentials::held_placeholder::placeholder_access_token(chrono::Utc::now());
    let body =
        r#"{"model":"claude-sim","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    let accept = accept_encoding
        .map(|value| format!("accept-encoding: {value}\r\n"))
        .unwrap_or_default();
    format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {ANTHROPIC_HOST}\r\ncontent-type: application/json\r\n\
         anthropic-version: 2023-06-01\r\nanthropic-beta: oauth-2025-04-20\r\n\
         authorization: Bearer {access}\r\n{accept}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Claude Code's own refresh grant on `platform.claude.com` presenting
/// `refresh_token` (2.1.300: JSON, its client id and its scopes).
fn refresh_request(refresh_token: &str) -> String {
    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_CLIENT_ID,
        "scope": CLAUDE_SCOPES,
    })
    .to_string();
    format!(
        "POST /v1/oauth/token HTTP/1.1\r\nHost: {CLAUDE_AUTH_HOST}\r\ncontent-type: \
         application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Fail if a token the simulator issued is in `haystack`.
fn assert_no_issued_token(
    log: &mut TestLog,
    what: &str,
    haystack: &str,
    sim: &RotatingProviderSim,
) {
    let leaked = sim.issued_tokens().into_iter().filter(|token| haystack.contains(token)).count();
    log.check(leaked == 0, format!("no issued token in the {what}"));
}

/// G2: a held Claude login serves two devices at once. Both send Claude
/// Code's model requests concurrently over six two-second refresh cycles;
/// the proxy refreshes the one login with Claude Code's JSON grant once per
/// cycle, without reuse, and every request is presented with the current
/// access token. The capture sessions carry the login's non-secret shape
/// (scopes, plan), and a device's placeholder refresh on
/// `platform.claude.com` is answered by the proxy with the login's scopes
/// and never reaches the provider; no issued token reaches a device or the
/// proxy's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_claude_login_is_refreshed_on_the_proxy_for_two_devices_without_reuse() {
    let mut log = TestLog::new("a_held_claude_login_is_refreshed_on_the_proxy");
    let work = tempfile::tempdir().expect("tempdir");
    let cycle = Duration::from_secs(2);
    let sim = RotatingProviderSim::start(work.path(), cycle).await;
    let setup = claude_setup(work.path(), &sim).await;
    let login = sim.new_login(Style::Claude);
    add_held(&setup, "claude-max", login.claude_credentials_json()).await;
    let proxy = setup.start(&mut log, "claude-held").await;
    let ca_pem = setup.ca_pem();

    let (first, first_auth) =
        open(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-claude-1").await;
    let (second, second_auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        SECOND_TOKEN,
        Some("claude-max"),
        "ses-claude-2",
    )
    .await;
    let descriptor = serde_json::json!({
        "shape": "claude-ai-oauth",
        "scopes": CLAUDE_SCOPES.split(' ').collect::<Vec<_>>(),
        "subscription_type": "max",
        "rate_limit_tier": "default_claude_max_20x",
    });
    log.check(
        first["account"] == "claude-max"
            && first["placeholder"] == descriptor
            && second["placeholder"] == descriptor,
        format!(
            "both sessions carry the held login's descriptor: {}",
            first["placeholder"]
        ),
    );

    let started = std::time::Instant::now();
    let run_for = cycle * 6 + Duration::from_millis(1500);
    let failures = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let received = Arc::new(std::sync::Mutex::new(String::new()));
    let proxy = Arc::new(proxy);
    let mut tasks = Vec::new();
    for auth in [first_auth.clone(), second_auth.clone()] {
        for _ in 0..2 {
            let (proxy, ca_pem, auth, failures, received) = (
                proxy.clone(),
                ca_pem.clone(),
                auth.clone(),
                failures.clone(),
                received.clone(),
            );
            tasks.push(tokio::spawn(async move {
                let mut sent = 0;
                while started.elapsed() < run_for {
                    let response =
                        tunnel(&proxy, &ca_pem, ANTHROPIC_HOST, &auth, &messages_request()).await;
                    sent += 1;
                    received.lock().expect("received").push_str(&format!(
                        "{}{}",
                        response.head,
                        response.body_text()
                    ));
                    if response.status != 200 {
                        failures.lock().expect("failures").push(format!(
                            "{} {}",
                            response.status,
                            response.body_text()
                        ));
                    }
                    sleep(Duration::from_millis(150)).await;
                }
                sent
            }));
        }
    }
    let mut total = 0;
    for task in tasks {
        total += task.await.expect("device task");
    }
    let elapsed = started.elapsed();
    log.line(format!("{total} requests in {elapsed:?}"));
    let failures = failures.lock().expect("failures").clone();
    log.check(
        failures.is_empty(),
        format!("no request failed: {failures:?}"),
    );

    let grants = sim.grants();
    log.line(format!(
        "grants: {:?}",
        grants.iter().map(|grant| grant.outcome).collect::<Vec<_>>()
    ));
    log.check(
        grants
            .iter()
            .all(|grant| grant.style == Style::Claude && grant.outcome == "rotated"),
        "every grant presented the current refresh token (no reuse)",
    );
    log.check(
        !sim.revoked(login.family),
        "the token family was never revoked",
    );
    log.check(
        grants.len() >= 5,
        format!("at least five refresh cycles ({})", grants.len()),
    );
    let max_cycles = (elapsed.as_secs_f64() / cycle.as_secs_f64()).ceil() as usize + 1;
    log.check(
        grants.len() <= max_cycles,
        format!(
            "one refresh per cycle for both devices ({} <= {max_cycles})",
            grants.len()
        ),
    );
    log.check(
        sim.claude_grant_scopes().iter().all(|scope| scope == CLAUDE_SCOPES),
        "every grant requested the login's own scopes",
    );
    let inferences = sim.inferences();
    log.check(
        inferences.len() == total
            && inferences
                .iter()
                .all(|request| request.status == 200 && request.style == Style::Claude),
        format!(
            "Anthropic's API served every request once ({})",
            inferences.len()
        ),
    );
    log.check(
        inferences
            .iter()
            .all(|request| request.generation.is_some_and(|(used, newest)| used + 1 >= newest)),
        "every request carried the current access token",
    );
    log.check(
        !inferences.iter().any(|request| {
            request.authorization.contains(PLACEHOLDER)
                || ah_credentials::held_placeholder::is_placeholder_token(
                    request.authorization.trim_start_matches("Bearer "),
                )
        }),
        "the placeholder never reached Anthropic's API",
    );
    let stored = ah_credentials::storage::read_account_credentials(
        &credentials_config(&setup),
        &entry(&setup, "claude-max").await,
        None,
    )
    .await
    .expect("stored login");
    log.check(
        stored["claudeAiOauth"]["refreshToken"] == sim.current_refresh(login.family).as_str()
            && stored["claudeAiOauth"]["subscriptionType"] == "max"
            && stored["claudeAiOauth"]["scopes"]
                == serde_json::json!(CLAUDE_SCOPES.split(' ').collect::<Vec<_>>()),
        "the stored login carries the newest refresh token and keeps its plan and scopes",
    );

    // Claude Code's own refresh with the placeholder (at `expiresAt` minus
    // five minutes, or after a 401) is answered here and never forwarded.
    let grants_before = sim.grants().len();
    let refreshed = tunnel(
        &proxy,
        &ca_pem,
        CLAUDE_AUTH_HOST,
        &first_auth,
        &refresh_request(PLACEHOLDER),
    )
    .await;
    let answer: serde_json::Value = serde_json::from_slice(&refreshed.body).unwrap_or_default();
    log.check(
        refreshed.status == 200
            && answer["refresh_token"] == PLACEHOLDER
            && answer["scope"] == CLAUDE_SCOPES
            && answer["expires_in"].as_u64().is_some_and(|seconds| seconds > 300 * 24 * 3600)
            && ah_credentials::held_placeholder::is_placeholder_token(
                answer["access_token"].as_str().unwrap_or_default(),
            ),
        format!(
            "the placeholder refresh is answered with a placeholder pair and the login's scopes \
             ({} {})",
            refreshed.status,
            refreshed.body_text()
        ),
    );
    received.lock().expect("received").push_str(&refreshed.body_text());
    log.check(
        sim.grants().len() == grants_before
            && !sim.grants().iter().any(|grant| grant.presented == PLACEHOLDER),
        "no grant at the provider ever carried the placeholder",
    );
    log.check(
        proxy.output().contains("answered a device agent's placeholder refresh"),
        "the proxy log records the placeholder refresh it answered",
    );
    let received = received.lock().expect("received").clone();
    assert_no_issued_token(&mut log, "devices' answers", &received, &sim);
    assert_no_issued_token(&mut log, "proxy log", &proxy.output(), &sim);
}

/// G2, Q23: a held Claude login's refresh failures are diagnosed like the
/// other held logins'. A rejected refresh (`invalid_grant`) fails the
/// capture session with `needs_login` naming `ah credentials reauth`, and is
/// recorded in the holder record; a provider `5xx` answers `503
/// refresh_unavailable` with `Retry-After` and recovers. A device that
/// presents a real refresh token on `platform.claude.com` is refused and
/// nothing is forwarded; every other request there (the OAuth authorization
/// pages of `claude /login`) is refused too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_claude_refresh_failures_are_diagnosed() {
    let mut log = TestLog::new("held_claude_refresh_failures_are_diagnosed");
    let work = tempfile::tempdir().expect("tempdir");
    // Due at once: every first use refreshes.
    let sim = RotatingProviderSim::start(work.path(), Duration::ZERO).await;
    let setup = claude_setup(work.path(), &sim).await;
    let rejected = sim.new_login(Style::Claude);
    let transient = sim.new_login(Style::Claude);
    sim.set_lifetime(Duration::from_secs(600));
    add_held(
        &setup,
        "claude-rejected",
        rejected.claude_credentials_json(),
    )
    .await;
    add_held(
        &setup,
        "claude-transient",
        transient.claude_credentials_json(),
    )
    .await;
    let proxy = setup.start(&mut log, "claude-failures").await;
    let ca_pem = setup.ca_pem();

    sim.inject(Style::Claude, Inject::InvalidGrant);
    let refused = open_raw(
        &proxy,
        &ca_pem,
        VALID_TOKEN,
        Some("claude-rejected"),
        "ses-r",
    )
    .await;
    log.line(format!(
        "claude-rejected: {} {}",
        refused.status,
        refused.body_text()
    ));
    log.check(
        refused.status == 502 && error_code(&refused) == ah_credentials::held::NEEDS_LOGIN,
        "a launch selecting the rejected login fails at the capture session with needs_login",
    );
    log.check(
        refused.body_text().contains("ah credentials reauth claude-rejected"),
        "the message names the fix",
    );
    let account = entry(&setup, "claude-rejected").await;
    let holder = account.holder.clone().expect("holder");
    log.check(
        account.status == ah_credentials::AccountStatus::Expired
            && holder.last_refresh_error == ah_credentials::held::NEEDS_LOGIN
            && holder.last_refresh_error_reason == "invalid_grant",
        format!("the holder record shows the rejection: {holder:?}"),
    );
    log.check(
        ah_credentials::held::custody_label(&account).as_deref()
            == Some("held: needs login (invalid grant)"),
        "the listing shows `held: needs login (invalid grant)`",
    );

    sim.inject(Style::Claude, Inject::ServerError);
    let unavailable = open_raw(
        &proxy,
        &ca_pem,
        VALID_TOKEN,
        Some("claude-transient"),
        "ses-t",
    )
    .await;
    let retry_after: u64 = unavailable
        .head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("retry-after")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0);
    log.line(format!(
        "claude-transient: {} retry-after={retry_after} {}",
        unavailable.status,
        unavailable.body_text()
    ));
    log.check(
        unavailable.status == 503
            && error_code(&unavailable) == ah_credentials::held::REFRESH_UNAVAILABLE
            && (1..=30).contains(&retry_after),
        "a 5xx answers 503 refresh_unavailable with Retry-After",
    );
    sleep(Duration::from_secs(retry_after) + Duration::from_millis(500)).await;
    let (_, auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        VALID_TOKEN,
        Some("claude-transient"),
        "ses-t2",
    )
    .await;
    let served = tunnel(&proxy, &ca_pem, ANTHROPIC_HOST, &auth, &messages_request()).await;
    log.check(
        served.status == 200,
        format!(
            "after Retry-After the next request succeeds ({})",
            served.status
        ),
    );

    // A real refresh token on a device is a copy that should have been
    // retired: refused, never forwarded.
    let grants_before = sim.grants().len();
    let stray = tunnel(
        &proxy,
        &ca_pem,
        CLAUDE_AUTH_HOST,
        &auth,
        &refresh_request(&transient.refresh_token),
    )
    .await;
    log.check(
        stray.status == 403
            && error_code(&stray) == llm_api_proxy::remote::auth_host::DEVICE_REFRESH_TOKEN_REFUSED,
        format!(
            "a device's real refresh token is refused ({} {})",
            stray.status,
            error_code(&stray)
        ),
    );
    let login_page = tunnel(
        &proxy,
        &ca_pem,
        CLAUDE_AUTH_HOST,
        &auth,
        &format!(
            "GET /oauth/authorize?client_id={CLAUDE_CLIENT_ID} HTTP/1.1\r\nHost: \
             {CLAUDE_AUTH_HOST}\r\n\r\n"
        ),
    )
    .await;
    log.check(
        login_page.status == 403
            && error_code(&login_page) == llm_api_proxy::remote::auth_host::AUTH_HOST_REFUSED,
        "a login request on platform.claude.com is refused: logins happen on the proxy host",
    );
    log.check(
        sim.grants().len() == grants_before,
        "nothing a device sent to platform.claude.com reached the provider",
    );
    let output = proxy.output();
    for code in [
        ah_credentials::held::NEEDS_LOGIN,
        ah_credentials::held::REFRESH_UNAVAILABLE,
    ] {
        log.check(
            output
                .lines()
                .any(|line| line.contains("held credential refresh") && line.contains(code)),
            format!("the proxy log has a refresh event with {code}"),
        );
    }
    assert_no_issued_token(&mut log, "proxy log", &output, &sim);
}

/// G2: an Anthropic API key and a minted setup token are static: they are
/// presented without custody (the key in `x-api-key`, the setup token as a
/// bearer). An API key's session carries no placeholder descriptor (the
/// device's Claude Code runs with the placeholder API key). A setup token's
/// session is described as `claude-oauth-token` (decision Q99,
/// `specs/Remote-LLM-Proxy-Placeholder-Logins.md`): the device's Claude Code
/// runs with the placeholder as `CLAUDE_CODE_OAUTH_TOKEN`, so it sends the
/// placeholder as a bearer. A placeholder refresh on `platform.claude.com`
/// has nothing to refresh for either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_api_keys_and_setup_tokens_are_presented_without_custody() {
    let mut log = TestLog::new("claude_api_keys_and_setup_tokens_without_custody");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    sim.add_claude_key(CLAUDE_API_KEY);
    sim.add_claude_key(CLAUDE_SETUP_TOKEN);
    let setup = claude_setup(work.path(), &sim).await;
    let agent = ah_credentials::AgentSoftware::Claude;
    setup
        .add_account(
            agent,
            "claude-key",
            serde_json::json!({ "ANTHROPIC_API_KEY": CLAUDE_API_KEY }),
        )
        .await;
    // As `ah credentials mint claude` stores a setup token.
    setup
        .add_account(
            agent,
            "claude-setup",
            serde_json::json!({ "CLAUDE_CODE_OAUTH_TOKEN": CLAUDE_SETUP_TOKEN }),
        )
        .await;
    let proxy = setup.start(&mut log, "claude-static").await;
    let ca_pem = setup.ca_pem();
    let placeholder_key = "ah-proxy-managed";
    for (account, expected_header, expected) in [
        ("claude-key", "x-api-key", CLAUDE_API_KEY.to_string()),
        (
            "claude-setup",
            "authorization",
            format!("Bearer {CLAUDE_SETUP_TOKEN}"),
        ),
    ] {
        let (issued, auth) = open(
            &proxy,
            &ca_pem,
            &mut log,
            VALID_TOKEN,
            Some(account),
            &format!("ses-{account}"),
        )
        .await;
        // Q99: a setup token is described as a subscription token; an API key
        // is not described at all.
        let expected_descriptor = if account == "claude-setup" {
            serde_json::json!({ "shape": "claude-oauth-token" })
        } else {
            serde_json::Value::Null
        };
        let descriptor = issued.get("placeholder").cloned().unwrap_or(serde_json::Value::Null);
        log.check(
            descriptor == expected_descriptor,
            format!(
                "{account}: placeholder descriptor is {expected_descriptor} (got {descriptor})"
            ),
        );
        // The device's Claude Code: the placeholder API key in `x-api-key` for an
        // API key (API-key mode), and the placeholder as the subscription bearer
        // for a setup token (`CLAUDE_CODE_OAUTH_TOKEN`, Q99).
        let placeholder_header = if account == "claude-setup" {
            format!("authorization: Bearer {placeholder_key}")
        } else {
            format!("x-api-key: {placeholder_key}")
        };
        let body = r#"{"model":"claude-sim","max_tokens":16,"messages":[]}"#;
        let request = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: {ANTHROPIC_HOST}\r\ncontent-type: \
             application/json\r\nanthropic-version: 2023-06-01\r\n{placeholder_header}\r\n\
             content-length: {}\r\n\r\n{body}",
            body.len()
        );
        let before = sim.inferences().len();
        let served = tunnel(&proxy, &ca_pem, ANTHROPIC_HOST, &auth, &request).await;
        let record = sim.inferences().into_iter().nth(before);
        log.check(
            served.status == 200,
            format!(
                "{account}: served ({} {})",
                served.status,
                served.body_text()
            ),
        );
        log.check(
            record.as_ref().is_some_and(|record| {
                record.status == 200
                    && (expected_header != "authorization" || record.authorization == expected)
                    && !record.authorization.contains(placeholder_key)
            }),
            format!(
                "{account}: presented in {expected_header}: {:?}",
                record.map(|record| record.authorization.len())
            ),
        );
        let refused = tunnel(
            &proxy,
            &ca_pem,
            CLAUDE_AUTH_HOST,
            &auth,
            &refresh_request(PLACEHOLDER),
        )
        .await;
        log.check(
            refused.status == 403,
            format!(
                "{account}: nothing to refresh on platform.claude.com ({})",
                refused.status
            ),
        );
    }
    log.check(sim.grants().is_empty(), "no grant reached the provider");
    let output = proxy.output();
    log.check(
        !output.contains(CLAUDE_API_KEY) && !output.contains(CLAUDE_SETUP_TOKEN),
        "the proxy log holds no key",
    );
}

/// Write a CA into `state_dir` whose name constraints predate G2: every
/// intercepted host but `platform.claude.com` (Q26, per host since Q32).
fn write_pre_g2_ca(state_dir: &Path) -> String {
    use llm_api_proxy::remote::ca;
    let public: ca::PublicName = PUBLIC_NAME.parse().expect("public name");
    let mut constraints = ca::name_constraints_for(std::slice::from_ref(&public));
    constraints
        .permitted_dns
        .retain(|host| host != ah_domain_types::REMOTE_PROXY_CLAUDE_AUTH_HOST);
    let generated = ca::generate_with_constraints("pre-g2-remote-proxy-ca", &constraints, 3650)
        .expect("generate CA");
    let inspected = ca::inspect(&generated.cert_pem).expect("inspect CA");
    let metadata = llm_api_proxy::remote::CaMetadata {
        sha256: inspected.sha256.clone(),
        not_after: inspected.not_after,
        rotated_at: chrono::Utc::now() - chrono::Duration::days(30),
        name_constraints: inspected.name_constraints.expect("constraints").constraints,
    };
    std::fs::create_dir_all(state_dir).expect("state dir");
    let key = state_dir.join("ca-key.pem");
    std::fs::write(&key, &generated.key_pem).expect("key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod key");
    }
    std::fs::write(state_dir.join("ca.pem"), &generated.cert_pem).expect("cert");
    std::fs::write(
        state_dir.join("ca.json"),
        serde_json::to_vec_pretty(&metadata).expect("metadata"),
    )
    .expect("metadata");
    inspected.sha256
}

/// G2, Q26: a proxy whose CA predates `platform.claude.com` in its name
/// constraints keeps serving a Claude API key, and refuses a capture session
/// for a held Claude login with `remote_proxy_ca_rotation_required` naming
/// `rotate-ca`, before the device's Claude Code would start with a
/// placeholder whose refresh the proxy could not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_claude_login_needs_a_ca_that_permits_its_token_host() {
    let mut log = TestLog::new("a_held_claude_login_needs_a_ca_that_permits_its_token_host");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    sim.add_claude_key(CLAUDE_API_KEY);
    let setup = claude_setup(work.path(), &sim).await;
    add_held(
        &setup,
        "claude-max",
        sim.new_login(Style::Claude).claude_credentials_json(),
    )
    .await;
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            "claude-key",
            serde_json::json!({ "ANTHROPIC_API_KEY": CLAUDE_API_KEY }),
        )
        .await;
    let legacy_sha = write_pre_g2_ca(&setup.state_dir);
    let proxy = setup.start(&mut log, "pre-g2").await;
    log.check(
        proxy.ca_sha256 == legacy_sha,
        "the proxy starts on the existing CA",
    );
    let ca_pem = setup.ca_pem();
    let (_, auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        VALID_TOKEN,
        Some("claude-key"),
        "ses-key",
    )
    .await;
    let (status, _, _) =
        connect_tunnel(proxy.addr(), &ca_pem, "api.anthropic.com:443", Some(&auth)).await;
    log.check(status == 200, "the API-key account is still served");
    let refused = open_raw(&proxy, &ca_pem, VALID_TOKEN, Some("claude-max"), "ses-held").await;
    log.check(
        refused.status == 502 && error_code(&refused) == "remote_proxy_ca_rotation_required",
        format!(
            "the held Claude login is refused ({} {})",
            refused.status,
            refused.body_text()
        ),
    );
    log.check(
        refused.body_text().contains("rotate-ca"),
        "the refusal names the fix",
    );
    log.check(sim.grants().is_empty(), "nothing was refreshed");
}

/// Spec § The organization refusal (`Remote-LLM-Proxy-Account-Selection.md`),
/// with the fleet's kind of account: held Claude logins, which the proxy
/// refreshes, so a `401` would otherwise be passed on for the agent to retry
/// (Q21). The default login's organization refuses its subscription access,
/// as a `401` and, in a second proxy, as a `403`; on the first refusal:
///
/// 1. the agent gets the spare login's answer to the same request, not the
///    refusal Claude Code cannot get past ("Your organization has disabled
///    Claude subscription access for Claude Code");
/// 2. the session is switched (`account_switched`, `account_unhealthy`) and
///    the refused login marked unhealthy at once (`organization_refused`);
/// 3. its next request and a new session's go to the spare login, though
///    the refused one is the host's default.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_login_its_organization_refuses_is_marked_and_the_session_moves() {
    // Decision Q116: also compressed, as Anthropic answers Claude Code
    // (which offers `gzip, deflate, br, zstd`) with `br`.
    for (status, coding) in [
        (401_u16, None),
        (403, None),
        (401, Some("br")),
        (403, Some("br")),
        (403, Some("zstd")),
    ] {
        let label =
            coding.map_or_else(|| status.to_string(), |coding| format!("{status}-{coding}"));
        let accept_encoding = coding.map(|_| "gzip, deflate, br, zstd");
        let name = format!("held_login_organization_refusal_{label}");
        let mut log = TestLog::new(&name);
        let work = tempfile::tempdir().expect("tempdir");
        let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
        let mut setup = claude_setup(work.path(), &sim).await;
        let refused = sim.new_login(Style::Claude);
        let spare = sim.new_login(Style::Claude);
        add_held(&setup, "org-refused", refused.claude_credentials_json()).await;
        add_held(&setup, "spare", spare.claude_credentials_json()).await;
        setup.set_default_account("claude", "org-refused");
        sim.refuse_family_organization(refused.family, status);
        if let Some(coding) = coding {
            let encode: rotating_provider::BodyEncoder = match coding {
                "br" => |body| content_encoding::encode_content("br", body),
                "zstd" => |body| content_encoding::encode_content("zstd", body),
                other => panic!("no encoder for {other}"),
            };
            sim.compress_errors(coding, encode);
        }
        let proxy = setup.start(&mut log, &name).await;
        let ca_pem = setup.ca_pem();

        let (first, auth) = open(
            &proxy,
            &ca_pem,
            &mut log,
            VALID_TOKEN,
            None,
            &format!("org-{label}-1"),
        )
        .await;
        log.check(
            first["account"] == "org-refused",
            format!("{label}: bound to the default: {first}"),
        );
        let response = tunnel(
            &proxy,
            &ca_pem,
            ANTHROPIC_HOST,
            &auth,
            &messages_request_offering(accept_encoding),
        )
        .await;
        log.check(
            response.status == 200 && !response.body_text().contains(ORGANIZATION_REFUSAL_MESSAGE),
            format!(
                "{label}: the agent gets the spare's answer, not the refusal: {} {}",
                response.status,
                response.body_text()
            ),
        );
        let statuses: Vec<u16> = sim
            .inferences()
            .iter()
            .filter(|request| request.path.starts_with("/v1/messages"))
            .map(|request| request.status)
            .collect();
        log.check(
            statuses == [status, 200],
            format!("{label}: one refused attempt, then the replay on the spare: {statuses:?}"),
        );
        let session_id = first["capture_session_id"].as_str().expect("capture_session_id");
        let events = std::fs::read_to_string(
            setup.state_dir.join("capture-sessions").join(session_id).join("events.jsonl"),
        )
        .unwrap_or_default();
        log.line(format!("events: {events}"));
        log.check(
            events.contains("\"account_switched\"") && events.contains("\"account_unhealthy\""),
            format!("{label}: the session switched because the login is unhealthy"),
        );
        let health_path =
            setup.credentials_dir.join(ah_credentials::account_health::ACCOUNT_HEALTH_FILE);
        let deadline = std::time::Instant::now() + STEP_TIMEOUT;
        let record = loop {
            let record = std::fs::read(&health_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|file| {
                    file["accounts"]
                        .as_array()?
                        .iter()
                        .find(|record| {
                            record["account_id"] == "claude:org-refused"
                                && record["state"] == "unhealthy"
                        })
                        .cloned()
                });
            if let Some(record) = record {
                break record;
            }
            if std::time::Instant::now() > deadline {
                log.fail(format!(
                    "{label}: the refused login is never marked unhealthy"
                ));
            }
            sleep(Duration::from_millis(50)).await;
        };
        log.line(format!("health: {record}"));
        log.check(
            record["cause"] == "organization_refused"
                && record["failure_class"] == "oauth_org_not_allowed",
            format!("{label}: marked at its first refusal, needing an operator: {record}"),
        );
        let next = tunnel(
            &proxy,
            &ca_pem,
            ANTHROPIC_HOST,
            &auth,
            &messages_request_offering(accept_encoding),
        )
        .await;
        let (fresh, _) = open(
            &proxy,
            &ca_pem,
            &mut log,
            VALID_TOKEN,
            None,
            &format!("org-{label}-2"),
        )
        .await;
        log.check(
            next.status == 200
                && sim.inferences().iter().filter(|request| request.status == status).count() == 1,
            format!("{label}: the session's next request costs the refused login nothing"),
        );
        log.check(
            fresh["account"] == "spare",
            format!("{label}: a new session is not given the refused default: {fresh}"),
        );
        log.check(
            sim.compressed_errors() == usize::from(coding.is_some()),
            format!("{label}: the refusal was sent compressed when a coding was offered"),
        );
        assert_no_issued_token(&mut log, "device", &response.body_text(), &sim);
    }
}
