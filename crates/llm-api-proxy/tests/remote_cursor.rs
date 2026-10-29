// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor sessions on the remote proxy (`specs/Remote-LLM-Proxy-Cursor.md`,
//! decisions Q45 and Q46; `specs/Remote-LLM-Proxy-Coverage.md` G7).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with a real temporary `ah-credentials`
//! registry, as `remote_amp.rs` does. Devices are test clients: TLS to the
//! listener, a capture session for `cursor-cli`, then `CONNECT` tunnels to
//! `api2.cursor.sh` carrying the requests `cursor-agent` sends when it runs
//! with the remote-mode placeholder as its API key: the exchange of that
//! placeholder, then Connect RPC calls with the token the exchange answered.
//!
//! - A Cursor API key is exchanged **on the proxy host**: the device's
//!   exchange of the placeholder is answered by the proxy with a placeholder
//!   token and never forwarded; every API request reaches Cursor with the
//!   access token the proxy obtained, which is exchanged again, once per
//!   expiry, for two devices at once; an upstream `401` exchanges again.
//! - A Cursor login is presented as stored, without custody; its refresh
//!   token never leaves the proxy host.
//! - Refusals: another key exchanged by a device, a minting path, a key
//!   Cursor refuses, an exchange Cursor cannot answer, an expired login.
//! - Selection spreads unnamed Cursor sessions over the Cursor accounts
//!   (Q33-Q38).
//!
//! # Mocks
//!
//! - **Cursor simulator** (`support/cursor_provider.rs`): `api2.cursor.sh`'s
//!   API-key exchange and its API. Justification: no test may present a key
//!   or token to Cursor, and the real API cannot expire tokens in seconds or
//!   refuse a key on demand.
//!
//! Every key, token and account here is a fake test value.

#[path = "support/cursor_provider.rs"]
mod cursor_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use cursor_provider::*;
use support::*;

const PLACEHOLDER: &str = "ah-proxy-managed";
const SECOND_TOKEN: &str = "ahpx_test_second_device_token_0003";
const SECOND_DEVICE_ID: &str = "test-device-2";
const CURSOR_KEY: &str = "key_fake_proxy_host_cursor_key_0001";
const CURSOR_KEY_2: &str = "key_fake_proxy_host_cursor_key_0002";
const LOGIN_REFRESH: &str = "fake-cursor-login-refresh-token";
/// The Connect RPC `cursor-agent` sends before its first turn.
const GET_ME: &str = "/aiserver.v1.DashboardService/GetMe";

/// A proxy setup routed to `sim`, with a second device token.
fn cursor_setup(work: &Path, sim: &CursorSim) -> ProxySetup {
    let mut setup = ProxySetup::bare(work);
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    setup.add_device_token(SECOND_TOKEN, SECOND_DEVICE_ID);
    setup
}

/// Store a Cursor API key as `cursor-cli` account `name`, as
/// `CURSOR_API_KEY=… ah credentials add cursor` stores it.
async fn add_key(setup: &ProxySetup, name: &str, key: &str) {
    setup
        .add_account(
            ah_credentials::AgentSoftware::CursorCli,
            name,
            serde_json::json!({ "CURSOR_API_KEY": key, "token_kind": "issued-token" }),
        )
        .await;
}

/// Store a Cursor login as `cursor-cli` account `name`, as `ah credentials
/// import cursor` stores the GUI's login, recorded as rotating.
async fn add_login(setup: &ProxySetup, name: &str, access_token: &str) {
    let agent = ah_credentials::AgentSoftware::CursorCli;
    setup
        .add_account(
            agent,
            name,
            serde_json::json!({
                "cursorAuth/accessToken": access_token,
                "cursorAuth/refreshToken": LOGIN_REFRESH,
                "cursorAuth/cachedEmail": "fake-cached-email-for-tests",
            }),
        )
        .await;
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let entry = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name && account.agent == agent)
        .expect("entry");
    entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
}

/// A login access token expiring `in_secs` from now.
fn login_token(in_secs: i64, tag: &str) -> String {
    unsigned_jwt(serde_json::json!({
        "sub": format!("sim-cursor-login-{tag}"),
        "exp": chrono::Utc::now().timestamp() + in_secs,
    }))
}

/// Open a `cursor-cli` capture session with `token`: the response and, on
/// `201`, its parsed body and `Proxy-Authorization`.
async fn open(
    proxy: &ProxyProcess,
    ca_pem: &str,
    token: &str,
    account: Option<&str>,
    ah_session_id: &str,
) -> (HttpResponse, Option<(serde_json::Value, String)>) {
    let mut request = serde_json::json!({ "ah_session_id": ah_session_id, "agent": "cursor-cli" });
    if let Some(account) = account {
        request["account"] = serde_json::Value::String(account.to_string());
    }
    let response = open_capture_session(proxy.addr(), ca_pem, token, &request).await;
    let issued = (response.status == 201).then(|| {
        let issued: serde_json::Value = serde_json::from_slice(&response.body).expect("201 JSON");
        let auth = basic(&capture_session_id(&response), token);
        (issued, auth)
    });
    (response, issued)
}

/// Like [`open`], failing the test unless the session is issued.
async fn open_ok(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    token: &str,
    account: Option<&str>,
    ah_session_id: &str,
) -> (serde_json::Value, String) {
    let (response, issued) = open(proxy, ca_pem, token, account, ah_session_id).await;
    let Some((issued, auth)) = issued else {
        log.fail(format!(
            "cursor-cli capture session {account:?}: {} {}",
            response.status,
            response.body_text()
        ));
    };
    log.line(format!("cursor-cli capture session: {issued}"));
    (issued, auth)
}

/// `request` (a complete HTTP/1.1 request) through a new tunnel to
/// `api2.cursor.sh`.
async fn tunnel(proxy: &ProxyProcess, ca_pem: &str, auth: &str, request: &str) -> HttpResponse {
    let host = "api2.cursor.sh";
    let (status, head, tunnel) =
        connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
    assert_eq!(status, 200, "CONNECT {host}: {head}");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), ca_pem, host).await.expect("tunnel TLS");
    exchange(&mut inner, request.as_bytes()).await
}

/// `cursor-agent`'s API-key exchange with `key` as its bearer.
fn exchange_request(key: &str) -> String {
    format!(
        "POST /auth/exchange_user_api_key HTTP/1.1\r\nHost: api2.cursor.sh\r\n\
         content-type: application/json\r\nauthorization: Bearer {key}\r\n\
         connection: close\r\ncontent-length: 2\r\n\r\n{{}}"
    )
}

/// A Connect unary call to `path` with `token` as its bearer.
fn connect_request(path: &str, token: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: api2.cursor.sh\r\ncontent-type: application/proto\r\n\
         connect-protocol-version: 1\r\nauthorization: Bearer {token}\r\n\
         connection: close\r\ncontent-length: 0\r\n\r\n"
    )
}

/// The device's exchange of the placeholder: answered `200` by the proxy
/// with a placeholder token pair. Returns the placeholder access token.
async fn device_exchange(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    auth: &str,
) -> String {
    let answer = tunnel(proxy, ca_pem, auth, &exchange_request(PLACEHOLDER)).await;
    let body: serde_json::Value = serde_json::from_slice(&answer.body).unwrap_or_default();
    let access = body["accessToken"].as_str().unwrap_or_default().to_string();
    log.check(
        answer.status == 200
            && ah_credentials::held_placeholder::is_placeholder_token(&access)
            && body["refreshToken"] == PLACEHOLDER,
        format!(
            "the device's exchange of the placeholder is answered with a placeholder pair ({} {})",
            answer.status,
            answer.body_text()
        ),
    );
    let exp = ah_credentials::cursor_login::jwt_expiry(&access);
    log.check(
        exp.is_some_and(|exp| exp - chrono::Utc::now() > chrono::Duration::days(300)),
        "the placeholder access token's exp is far ahead, so cursor-agent does not exchange again",
    );
    access
}

/// Q45: one Cursor API key serves two devices at once. Each device's
/// `cursor-agent` exchanges the placeholder (answered by the proxy, never
/// forwarded) and then sends Connect calls with the placeholder token,
/// concurrently over several expiry cycles of the access token Cursor
/// issues. The proxy exchanges the real key itself, once per cycle (the
/// exchanges are at least a cycle apart: one in flight per key), and every
/// call reaches Cursor with the current exchanged token. No placeholder,
/// key or exchanged token reaches a device or the proxy's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cursor_api_key_is_exchanged_on_the_proxy_for_two_devices() {
    let mut log = TestLog::new("a_cursor_api_key_is_exchanged_on_the_proxy_for_two_devices");
    let work = tempfile::tempdir().expect("tempdir");
    // Cursor's tokens live 302 seconds; the proxy stops presenting one 300
    // seconds before its `exp`, so it exchanges every one to two seconds.
    let sim = CursorSim::start(work.path(), Duration::from_secs(302)).await;
    sim.add_api_key(CURSOR_KEY);
    let setup = cursor_setup(work.path(), &sim);
    add_key(&setup, "cursor-key", CURSOR_KEY).await;
    let proxy = setup.start(&mut log, "cursor-key").await;
    let ca_pem = setup.ca_pem();

    let (first, first_auth) =
        open_ok(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-cursor-1").await;
    let (second, second_auth) = open_ok(
        &proxy,
        &ca_pem,
        &mut log,
        SECOND_TOKEN,
        Some("cursor-key"),
        "ses-cursor-2",
    )
    .await;
    log.check(
        first["account"] == "cursor-key"
            && second["account"] == "cursor-key"
            && first.get("placeholder").is_none_or(serde_json::Value::is_null),
        "both sessions are bound to the key, with no placeholder login to write",
    );
    let exchanged_at_open = sim.exchanges().len();
    log.check(
        exchanged_at_open >= 1,
        "opening the session exchanged the key on the proxy host, so a refused key fails the launch",
    );

    let first_token = device_exchange(&proxy, &ca_pem, &mut log, &first_auth).await;
    let second_token = device_exchange(&proxy, &ca_pem, &mut log, &second_auth).await;
    log.check(
        sim.exchanges().iter().all(|record| record.bearer == CURSOR_KEY),
        "no device exchange reached Cursor: every exchange Cursor saw carried the proxy host's key",
    );

    let started = std::time::Instant::now();
    let run_for = Duration::from_millis(6500);
    let failures = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let received = Arc::new(std::sync::Mutex::new(String::new()));
    let proxy = Arc::new(proxy);
    let mut tasks = Vec::new();
    for (auth, token) in [(first_auth, first_token), (second_auth, second_token)] {
        for _ in 0..2 {
            let (proxy, ca_pem, auth, token, failures, received) = (
                proxy.clone(),
                ca_pem.clone(),
                auth.clone(),
                token.clone(),
                failures.clone(),
                received.clone(),
            );
            tasks.push(tokio::spawn(async move {
                while started.elapsed() < run_for {
                    let response =
                        tunnel(&proxy, &ca_pem, &auth, &connect_request(GET_ME, &token)).await;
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
            }));
        }
    }
    for task in tasks {
        task.await.expect("device task");
    }
    let failures = failures.lock().expect("failures").clone();
    log.check(
        failures.is_empty(),
        format!("every call was served: {failures:?}"),
    );

    let exchanges = sim.exchanges();
    let requests = sim.requests();
    log.line(format!(
        "{} exchanges, {} API requests over {:?}",
        exchanges.len(),
        requests.len(),
        started.elapsed()
    ));
    log.check(
        exchanges.len() >= exchanged_at_open + 2,
        format!(
            "the proxy exchanged the key again as its tokens expired ({} exchanges)",
            exchanges.len()
        ),
    );
    log.check(
        exchanges
            .iter()
            .all(|record| record.bearer == CURSOR_KEY && record.status == 200),
        "every exchange carried the proxy host's key and succeeded",
    );
    let gaps_ok = exchanges
        .windows(2)
        .all(|pair| pair[1].at.duration_since(pair[0].at) >= Duration::from_millis(900));
    log.check(
        gaps_ok,
        "one exchange in flight per key: no two exchanges inside one token's life",
    );
    let issued = sim.issued_tokens();
    log.check(
        requests.len() >= 8
            && requests
                .iter()
                .all(|record| record.status == 200 && issued.contains(&record.bearer)),
        "every Connect call reached Cursor with an access token the exchange issued",
    );
    let used: std::collections::HashSet<&str> =
        requests.iter().map(|record| record.bearer.as_str()).collect();
    log.check(
        used.len() >= 3,
        format!(
            "the calls followed the exchanged token across cycles ({} tokens)",
            used.len()
        ),
    );
    log.check(
        !requests.iter().any(|record| {
            record.bearer == PLACEHOLDER
                || ah_credentials::held_placeholder::is_placeholder_token(&record.bearer)
        }),
        "no placeholder reached Cursor",
    );
    let received = received.lock().expect("received").clone();
    let output = proxy.output();
    for secret in std::iter::once(CURSOR_KEY.to_string()).chain(issued) {
        log.check(
            !received.contains(&secret),
            "no key or exchanged token reached a device",
        );
        log.check(
            !output.contains(&secret),
            "the proxy log holds no key or exchanged token",
        );
    }

    // Q21's rule for an exchanged token: an upstream 401 answered to the
    // current token is passed on, and the proxy exchanges again first.
    let before = sim.exchanges().len();
    sim.force_401(1);
    let auth = proxy.session_auth_for(&ca_pem, "cursor-cli").await;
    let token = device_exchange(&proxy, &ca_pem, &mut log, &auth).await;
    let rejected = tunnel(&proxy, &ca_pem, &auth, &connect_request(GET_ME, &token)).await;
    log.check(
        rejected.status == 401,
        format!("the upstream 401 is passed on ({})", rejected.status),
    );
    let served = tunnel(&proxy, &ca_pem, &auth, &connect_request(GET_ME, &token)).await;
    log.check(
        served.status == 200 && sim.exchanges().len() > before,
        format!(
            "after a 401 the proxy exchanged the key again and the retry was served ({})",
            served.status
        ),
    );
}

/// Q46: a Cursor login is served without custody. Its stored access token
/// reaches Cursor on every call (the device's exchange of the placeholder is
/// answered by the proxy), the registry entry gains no holder record, the
/// key file is unchanged, and the login's refresh token is never presented.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cursor_login_is_presented_without_custody() {
    let mut log = TestLog::new("a_cursor_login_is_presented_without_custody");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = CursorSim::start(work.path(), Duration::from_secs(3600)).await;
    let token = login_token(3600, "served");
    sim.add_login_token(&token);
    let setup = cursor_setup(work.path(), &sim);
    add_login(&setup, "cursor-login", &token).await;
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    };
    let read_payload = || async {
        let registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
        let account = registry
            .accounts
            .into_iter()
            .find(|account| account.name == "cursor-login")
            .expect("account");
        let payload = ah_credentials::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("key file");
        (account, payload)
    };
    let (_, stored_before) = read_payload().await;
    let proxy = setup.start(&mut log, "cursor-login").await;
    let ca_pem = setup.ca_pem();

    let (issued, auth) = open_ok(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-login").await;
    log.check(
        issued["account"] == "cursor-login",
        "a Cursor login carrying a refresh token is served, not refused as rotating",
    );
    let placeholder_token = device_exchange(&proxy, &ca_pem, &mut log, &auth).await;
    for _ in 0..3 {
        let served = tunnel(
            &proxy,
            &ca_pem,
            &auth,
            &connect_request(GET_ME, &placeholder_token),
        )
        .await;
        log.check(
            served.status == 200,
            format!("the call is served ({})", served.status),
        );
    }
    let requests = sim.requests();
    log.check(
        requests.len() == 3 && requests.iter().all(|record| record.bearer == token),
        "every call reached Cursor with the login's stored access token",
    );
    log.check(
        sim.exchanges().is_empty(),
        "nothing was exchanged at Cursor",
    );
    let output = proxy.output();
    log.check(
        !requests.iter().any(|record| record.bearer.contains(LOGIN_REFRESH))
            && !output.contains(LOGIN_REFRESH)
            && !output.contains(&token),
        "the login's refresh token never left the proxy host, and its log holds no token",
    );
    let (account, stored_after) = read_payload().await;
    log.check(
        account.holder.is_none() && stored_after == stored_before,
        "no custody: no holder record, and the key file is unchanged",
    );
}

/// Refusals, each answered before anything reaches Cursor: a device that
/// exchanges a key other than the placeholder; a minting path; a key Cursor
/// refuses (`remote_proxy_cursor_api_key_rejected`, at the capture session);
/// an exchange Cursor cannot answer (`..._exchange_unavailable`, `503` with
/// `Retry-After`); an expired login (`remote_proxy_cursor_login_expired`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cursor_refusals_are_diagnosed_and_nothing_is_forwarded() {
    let mut log = TestLog::new("cursor_refusals_are_diagnosed_and_nothing_is_forwarded");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = CursorSim::start(work.path(), Duration::from_secs(3600)).await;
    sim.add_api_key(CURSOR_KEY);
    sim.add_api_key(CURSOR_KEY_2);
    let setup = cursor_setup(work.path(), &sim);
    add_key(&setup, "cursor-key", CURSOR_KEY).await;
    add_key(&setup, "cursor-revoked", "key_fake_revoked_cursor_key_0009").await;
    add_key(&setup, "cursor-down", CURSOR_KEY_2).await;
    add_login(&setup, "cursor-expired", &login_token(-60, "expired")).await;
    let proxy = setup.start(&mut log, "cursor-refusals").await;
    let ca_pem = setup.ca_pem();

    let (_, auth) = open_ok(
        &proxy,
        &ca_pem,
        &mut log,
        VALID_TOKEN,
        Some("cursor-key"),
        "ses-refusals",
    )
    .await;
    let exchanges = sim.exchanges().len();
    let device_key = tunnel(
        &proxy,
        &ca_pem,
        &auth,
        &exchange_request("key_fake_device_exported_cursor_key"),
    )
    .await;
    log.check(
        device_key.status == 403
            && error_code(&device_key) == "remote_proxy_device_api_key_refused"
            && sim.exchanges().len() == exchanges,
        format!(
            "a device's own key is refused and not exchanged ({} {})",
            device_key.status,
            device_key.body_text()
        ),
    );
    let minting = tunnel(
        &proxy,
        &ca_pem,
        &auth,
        &connect_request(
            "/aiserver.v1.DashboardService/CreateUserApiKey",
            &login_token(3600, "any"),
        ),
    )
    .await;
    log.check(
        minting.status == 403
            && error_code(&minting) == "remote_proxy_path_refused"
            && sim.requests().is_empty(),
        format!(
            "a minting path is refused and not forwarded ({} {})",
            minting.status,
            minting.body_text()
        ),
    );

    let (revoked, _) = open(
        &proxy,
        &ca_pem,
        VALID_TOKEN,
        Some("cursor-revoked"),
        "ses-r",
    )
    .await;
    log.check(
        revoked.status == 502 && error_code(&revoked) == "remote_proxy_cursor_api_key_rejected",
        format!(
            "a key Cursor refuses fails the capture session ({} {})",
            revoked.status,
            revoked.body_text()
        ),
    );
    let refused_once = sim.exchanges().len();
    let (again, _) = open(
        &proxy,
        &ca_pem,
        VALID_TOKEN,
        Some("cursor-revoked"),
        "ses-r2",
    )
    .await;
    log.check(
        error_code(&again) == "remote_proxy_cursor_api_key_rejected"
            && sim.exchanges().len() == refused_once,
        "a refused key is not presented to Cursor again until it changes",
    );

    sim.fail_exchanges(Some(503));
    let (down, _) = open(&proxy, &ca_pem, VALID_TOKEN, Some("cursor-down"), "ses-d").await;
    log.check(
        down.status == 503
            && error_code(&down) == "remote_proxy_cursor_exchange_unavailable"
            && down.head.to_ascii_lowercase().contains("retry-after:"),
        format!(
            "an exchange Cursor cannot answer is unavailable with Retry-After ({} {})",
            down.status,
            down.body_text()
        ),
    );
    sim.fail_exchanges(None);

    let (expired, _) = open(
        &proxy,
        &ca_pem,
        VALID_TOKEN,
        Some("cursor-expired"),
        "ses-e",
    )
    .await;
    log.check(
        expired.status == 502 && error_code(&expired) == "remote_proxy_cursor_login_expired",
        format!(
            "an expired Cursor login is refused ({} {})",
            expired.status,
            expired.body_text()
        ),
    );
    log.check(
        sim.requests().is_empty(),
        "no refused request reached Cursor's API",
    );
}

/// Q33-Q38 for Cursor: unnamed `cursor-cli` sessions are spread over the
/// proxy host's Cursor accounts by live load, and each session's calls carry
/// its own account's exchanged token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unnamed_cursor_sessions_are_spread_over_the_cursor_accounts() {
    let mut log = TestLog::new("unnamed_cursor_sessions_are_spread_over_the_cursor_accounts");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = CursorSim::start(work.path(), Duration::from_secs(3600)).await;
    sim.add_api_key(CURSOR_KEY);
    sim.add_api_key(CURSOR_KEY_2);
    let setup = cursor_setup(work.path(), &sim);
    add_key(&setup, "cursor-a", CURSOR_KEY).await;
    add_key(&setup, "cursor-b", CURSOR_KEY_2).await;
    let proxy = setup.start(&mut log, "cursor-spread").await;
    let ca_pem = setup.ca_pem();

    let (first, first_auth) =
        open_ok(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-spread-1").await;
    let (second, second_auth) = open_ok(
        &proxy,
        &ca_pem,
        &mut log,
        SECOND_TOKEN,
        None,
        "ses-spread-2",
    )
    .await;
    let accounts = [
        first["account"].as_str().unwrap_or_default().to_string(),
        second["account"].as_str().unwrap_or_default().to_string(),
    ];
    log.check(
        accounts.contains(&"cursor-a".to_string()) && accounts.contains(&"cursor-b".to_string()),
        format!("the two sessions are bound to different accounts: {accounts:?}"),
    );
    for auth in [&first_auth, &second_auth] {
        let token = device_exchange(&proxy, &ca_pem, &mut log, auth).await;
        let served = tunnel(&proxy, &ca_pem, auth, &connect_request(GET_ME, &token)).await;
        log.check(served.status == 200, "the call is served");
    }
    let by_key: std::collections::HashMap<String, String> = sim
        .exchanges()
        .iter()
        .zip(sim.issued_tokens())
        .map(|(record, token)| (token, record.bearer.clone()))
        .collect();
    let keys: Vec<String> = sim
        .requests()
        .iter()
        .filter_map(|record| by_key.get(&record.bearer).cloned())
        .collect();
    log.check(
        keys.len() == 2
            && keys.contains(&CURSOR_KEY.to_string())
            && keys.contains(&CURSOR_KEY_2.to_string()),
        "each session's call carried its own account's exchanged token",
    );
}

/// The outbound guard (`ah_credentials::outbound_guard`, set by every test
/// harness that starts `serve-remote`): a proxy whose `api2.cursor.sh` is not
/// routed to the simulator refuses its own API-key exchange before any
/// connection is made, so a fake key never reaches the real Cursor. This is
/// the failure an exchange that ignored `--route` produced before the route
/// was applied to the proxy's own calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unrouted_exchange_is_refused_by_the_outbound_guard() {
    let mut log = TestLog::new("an_unrouted_exchange_is_refused_by_the_outbound_guard");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = CursorSim::start(work.path(), Duration::from_secs(3600)).await;
    sim.add_api_key(CURSOR_KEY);
    let mut setup = cursor_setup(work.path(), &sim);
    setup.routes.retain(|route| !route.starts_with("api2.cursor.sh="));
    add_key(&setup, "cursor-key", CURSOR_KEY).await;
    let proxy = setup.start(&mut log, "cursor-unrouted").await;
    let ca_pem = setup.ca_pem();

    let (refused, _) = open(&proxy, &ca_pem, VALID_TOKEN, Some("cursor-key"), "ses-u").await;
    log.check(
        refused.status == 503 && error_code(&refused) == "remote_proxy_cursor_exchange_unavailable",
        format!(
            "the unrouted exchange fails closed ({} {})",
            refused.status,
            refused.body_text()
        ),
    );
    let output = proxy.output();
    log.check(
        output.contains(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV)
            && output.contains("api2.cursor.sh"),
        "the proxy log names the guard and the host it refused",
    );
    log.check(
        sim.exchanges().is_empty() && !output.contains(CURSOR_KEY),
        "nothing reached the simulator either, and the key is not logged",
    );
}
