// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp sessions on the remote proxy (`specs/Remote-LLM-Proxy-Coverage.md` G6).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with a real temporary `ah-credentials`
//! registry, as `remote_opencode.rs` does. Devices are test clients: TLS to
//! the listener, a capture session for `amp`, then `CONNECT` tunnels carrying
//! the requests Amp sends on `ampcode.com` with the remote-mode placeholder
//! in `AMP_API_KEY`.
//!
//! - An Amp API key (`sgamp_…`) is presented on `ampcode.com` as `Bearer`;
//!   the placeholder never reaches Amp's API, and `authapi.ampcode.com` has
//!   nothing to refresh for it.
//! - A held Amp OAuth (WorkOS) login serves two devices concurrently over
//!   several refresh cycles: the proxy refreshes it with WorkOS's
//!   form-encoded grant, once per cycle, without reuse; a placeholder refresh
//!   on `authapi.ampcode.com` is answered by the proxy and never forwarded.
//! - Selection spreads unnamed Amp sessions over the Amp accounts by live
//!   load, and a session can name its account (Q33-Q38).
//!
//! # Mocks
//!
//! - **Rotating provider simulator** (`support/rotating_provider.rs`, Amp
//!   style): `ampcode.com`'s HTTP API and `authapi.ampcode.com`'s WorkOS
//!   token grant, with refresh-token rotation and reuse detection.
//!   Justification: no test may present a token to Amp or WorkOS, and the
//!   real token endpoint cannot be driven to rotate every two seconds.
//!
//! Every token, key and account here is a fake test value.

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
const AMP_KEY: &str = "sgamp_user_fake_proxy_host_key_0001";
const AMP_KEY_2: &str = "sgamp_user_fake_proxy_host_key_0002";
/// A request Amp sends before every thread (`POST /api/internal?getUserInfo`)
/// with the placeholder as its bearer.
const USER_INFO: &str = "/api/internal?getUserInfo";
/// The WorkOS refresh grant a device's Amp would send for a placeholder.
const PLACEHOLDER_REFRESH: &str =
    "grant_type=refresh_token&refresh_token=ah-proxy-managed&client_id=client_sim_amp_test";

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

/// A proxy setup routed to `sim`'s Amp hosts, on a host that holds logins.
async fn amp_setup(work: &Path, sim: &RotatingProviderSim) -> ProxySetup {
    let mut setup = ProxySetup::new(work).await;
    setup.routes.extend(sim.amp_route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    setup.add_device_token(SECOND_TOKEN, SECOND_DEVICE_ID);
    mark_this_device(&setup);
    setup
}

/// Store an Amp API key as account `name`.
async fn add_key(setup: &ProxySetup, name: &str, key: &str) {
    setup
        .add_account(
            ah_credentials::AgentSoftware::Amp,
            name,
            serde_json::json!({
                "auth_mode": "api-key",
                "server_url": "https://ampcode.com/",
                "api_key": key,
            }),
        )
        .await;
}

/// Store `login` as Amp account `name`, held by this host.
async fn add_held(setup: &ProxySetup, name: &str, login: serde_json::Value) {
    let agent = ah_credentials::AgentSoftware::Amp;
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

/// Open an `amp` capture session with `token`; the parsed `201` body and
/// its `Proxy-Authorization`.
async fn open(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    token: &str,
    account: Option<&str>,
    ah_session_id: &str,
) -> (serde_json::Value, String) {
    let mut request = serde_json::json!({ "ah_session_id": ah_session_id, "agent": "amp" });
    if let Some(account) = account {
        request["account"] = serde_json::Value::String(account.to_string());
    }
    let response = open_capture_session(proxy.addr(), ca_pem, token, &request).await;
    if response.status != 201 {
        log.fail(format!(
            "amp capture session {account:?}: {} {}",
            response.status,
            response.body_text()
        ));
    }
    let issued: serde_json::Value = serde_json::from_slice(&response.body).expect("201 JSON");
    log.line(format!("amp capture session: {issued}"));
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

/// Amp's `POST {target}` on `ampcode.com` with the placeholder as `Bearer`.
fn amp_request(target: &str) -> String {
    let body = "{}";
    format!(
        "POST {target} HTTP/1.1\r\nHost: ampcode.com\r\ncontent-type: application/json\r\n\
         authorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A form-encoded `POST` of `body` to `target` on `host`.
fn form_post(host: &str, target: &str, body: &str) -> String {
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: \
         application/x-www-form-urlencoded\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// G6: an Amp API key account. The capture session carries the `amp`
/// descriptor (no OAuth), Amp's requests on `ampcode.com` are presented with
/// the proxy host's key as `Bearer` (the placeholder is dropped), and a
/// placeholder refresh on `authapi.ampcode.com` is refused: an API key has
/// nothing to refresh, and nothing is forwarded there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_amp_api_key_is_presented_on_ampcode_com() {
    let mut log = TestLog::new("an_amp_api_key_is_presented_on_ampcode_com");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    sim.add_amp_key(AMP_KEY);
    let setup = amp_setup(work.path(), &sim).await;
    add_key(&setup, "amp-key", AMP_KEY).await;
    let proxy = setup.start(&mut log, "amp-key").await;
    let ca_pem = setup.ca_pem();

    let (issued, auth) = open(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-amp").await;
    log.check(
        issued["account"] == "amp-key" && issued["selection_reason"] == "only_account",
        "the unnamed Amp session is bound to the Amp key",
    );
    log.check(
        issued["placeholder"] == serde_json::json!({ "shape": "amp", "oauth": false }),
        format!(
            "the session carries the amp descriptor: {}",
            issued["placeholder"]
        ),
    );
    for target in [USER_INFO, "/api/thread-actors"] {
        let served = tunnel(&proxy, &ca_pem, "ampcode.com", &auth, &amp_request(target)).await;
        log.check(
            served.status == 200,
            format!(
                "{target} is served ({} {})",
                served.status,
                served.body_text()
            ),
        );
    }
    let inferences = sim.inferences();
    log.check(
        inferences.len() == 2
            && inferences
                .iter()
                .all(|record| record.authorization == format!("Bearer {AMP_KEY}")),
        format!(
            "Amp's API saw the proxy host's key on every request ({})",
            inferences.len()
        ),
    );
    log.check(
        !inferences.iter().any(|record| record.authorization.contains(PLACEHOLDER)),
        "the placeholder never reached Amp's API",
    );

    let refused = tunnel(
        &proxy,
        &ca_pem,
        "authapi.ampcode.com",
        &auth,
        &form_post(
            "authapi.ampcode.com",
            "/user_management/authenticate",
            PLACEHOLDER_REFRESH,
        ),
    )
    .await;
    log.check(
        refused.status == 403,
        format!(
            "an API key account has nothing to refresh on authapi.ampcode.com ({} {})",
            refused.status,
            refused.body_text()
        ),
    );
    log.check(sim.grants().is_empty(), "nothing reached WorkOS");
    log.check(
        !proxy.output().contains(AMP_KEY),
        "the proxy log holds no key",
    );
}

/// G6: a held Amp OAuth login serves two devices at once. Both send Amp API
/// requests concurrently over six two-second refresh cycles; the proxy
/// refreshes the one login with WorkOS's form-encoded grant once per cycle,
/// without reuse, and every request is presented with the current access
/// token. A device's placeholder refresh on `authapi.ampcode.com` is
/// answered by the proxy and never reaches WorkOS; no issued token reaches
/// a device or the proxy's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_amp_login_is_refreshed_on_the_proxy_for_two_devices_without_reuse() {
    let mut log = TestLog::new("a_held_amp_login_is_refreshed_on_the_proxy");
    let work = tempfile::tempdir().expect("tempdir");
    let cycle = Duration::from_secs(2);
    let sim = RotatingProviderSim::start(work.path(), cycle).await;
    let setup = amp_setup(work.path(), &sim).await;
    let login = sim.new_login(Style::Amp);
    add_held(&setup, "amp-oauth", login.amp_stored_login()).await;
    let proxy = setup.start(&mut log, "amp-held").await;
    let ca_pem = setup.ca_pem();

    let (first, first_auth) = open(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-amp-1").await;
    let (second, second_auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        SECOND_TOKEN,
        Some("amp-oauth"),
        "ses-amp-2",
    )
    .await;
    let descriptor = serde_json::json!({ "shape": "amp", "oauth": true });
    log.check(
        first["account"] == "amp-oauth"
            && first["placeholder"] == descriptor
            && second["placeholder"] == descriptor,
        "both devices' sessions carry the held login's amp descriptor",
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
                    let response = tunnel(
                        &proxy,
                        &ca_pem,
                        "ampcode.com",
                        &auth,
                        &amp_request(USER_INFO),
                    )
                    .await;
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
            .all(|grant| grant.style == Style::Amp && grant.outcome == "rotated"),
        "every WorkOS grant presented the current refresh token (no reuse)",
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
    let inferences = sim.inferences();
    log.check(
        inferences.len() == total && inferences.iter().all(|request| request.status == 200),
        format!("Amp's API served every request once ({})", inferences.len()),
    );
    log.check(
        inferences
            .iter()
            .all(|request| request.generation.is_some_and(|(used, newest)| used + 1 >= newest)),
        "every request carried the current access token",
    );
    log.check(
        !inferences.iter().any(|request| request.authorization.contains(PLACEHOLDER)),
        "the placeholder never reached Amp's API",
    );

    // A device-side refresh (not expected: the device's Amp runs with an
    // API-key placeholder) is answered here and never forwarded.
    let refreshed = tunnel(
        &proxy,
        &ca_pem,
        "authapi.ampcode.com",
        &first_auth,
        &form_post(
            "authapi.ampcode.com",
            "/user_management/authenticate",
            PLACEHOLDER_REFRESH,
        ),
    )
    .await;
    let answer: serde_json::Value = serde_json::from_slice(&refreshed.body).unwrap_or_default();
    log.check(
        refreshed.status == 200 && answer["refresh_token"] == PLACEHOLDER,
        format!(
            "the placeholder refresh is answered with a placeholder pair ({})",
            refreshed.status
        ),
    );
    received.lock().expect("received").push_str(&refreshed.body_text());
    log.check(
        !sim.grants().iter().any(|grant| grant.presented == PLACEHOLDER),
        "no grant at WorkOS ever carried the placeholder",
    );
    let received = received.lock().expect("received").clone();
    let leaked = sim.issued_tokens().into_iter().filter(|token| received.contains(token)).count();
    log.check(leaked == 0, "no issued token reached either device");
    let output = proxy.output();
    log.check(
        !sim.issued_tokens().iter().any(|token| output.contains(token.as_str())),
        "the proxy log holds no issued token",
    );
}

/// Q33-Q38 for Amp: with two Amp accounts, an unnamed session avoids the
/// account another device's live session is using, and a named session gets
/// the account it names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unnamed_amp_sessions_are_spread_over_the_amp_accounts() {
    let mut log = TestLog::new("unnamed_amp_sessions_are_spread_over_the_amp_accounts");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    sim.add_amp_key(AMP_KEY);
    sim.add_amp_key(AMP_KEY_2);
    let setup = amp_setup(work.path(), &sim).await;
    add_key(&setup, "amp-a", AMP_KEY).await;
    add_key(&setup, "amp-b", AMP_KEY_2).await;
    let proxy = setup.start(&mut log, "amp-select").await;
    let ca_pem = setup.ca_pem();

    let (first, first_auth) = open(&proxy, &ca_pem, &mut log, VALID_TOKEN, None, "ses-amp-a").await;
    let used = tunnel(
        &proxy,
        &ca_pem,
        "ampcode.com",
        &first_auth,
        &amp_request(USER_INFO),
    )
    .await;
    log.check(used.status == 200, "the first session is served");
    let (second, _) = open(&proxy, &ca_pem, &mut log, SECOND_TOKEN, None, "ses-amp-b").await;
    log.check(
        first["account"] != second["account"],
        format!(
            "the second unnamed session avoids the account in use ({} / {})",
            first["account"], second["account"]
        ),
    );
    let named_account = first["account"].as_str().expect("account").to_string();
    let (named, _) = open(
        &proxy,
        &ca_pem,
        &mut log,
        SECOND_TOKEN,
        Some(&named_account),
        "ses-amp-named",
    )
    .await;
    log.check(
        named["account"] == named_account.as_str() && named["selection_reason"] == "named",
        "a named session gets the Amp account it names",
    );
}
