// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode sessions on the remote proxy (`specs/Remote-LLM-Proxy-Coverage.md`
//! G5, decision Q39 of `specs/Remote-LLM-Proxy-Held-Logins.md`).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with a real temporary `ah-credentials`
//! registry, as `remote_held_logins.rs` does. Devices are test clients: TLS to
//! the listener, a capture session for `opencode` (or `codex`), then
//! `CONNECT` tunnels carrying the requests OpenCode 1.19.0 sends.
//!
//! - A held ChatGPT login (a Codex account with a holder record) serves a
//!   `codex` and an `opencode` session concurrently over several refresh
//!   cycles without refresh-token reuse; OpenCode's own refresh of its
//!   placeholder (form-encoded, `plugin/openai/codex.ts`) is answered by the
//!   proxy and never reaches the provider.
//! - Load counts per account across both agents: an unnamed OpenCode session
//!   avoids the held login a Codex session is using.
//! - A held grok (SuperGrok) login serves an OpenCode session, and
//!   OpenCode's refresh posted straight to `auth.x.ai/oauth2/token`, without
//!   OpenID discovery (`plugin/xai.ts`), is answered by the proxy.
//! - OpenCode's Zen key is presented on `opencode.ai` in whichever header the
//!   request carries (`authorization: Bearer`, `x-api-key`,
//!   `x-goog-api-key`), and the Copilot login on `api.githubcopilot.com`.
//!
//! # Mocks
//!
//! - **Rotating provider simulator** (`support/rotating_provider.rs`): the
//!   token endpoints and `chatgpt.com` / `api.x.ai`, with refresh-token
//!   rotation and reuse detection. Justification: no test may present a
//!   token to a real provider, and the real token endpoints cannot be driven
//!   to rotate every two seconds.
//! - **Recording provider** (`support/remote_proxy.rs`, `ProviderSim`) for
//!   `opencode.ai` and `api.githubcopilot.com`: records every request head so
//!   the injected header can be checked outside the code under test.
//!   Justification: OpenCode's gateway and Copilot's API must never see a
//!   test key.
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
const CODEX_PATH: &str = "/backend-api/codex/responses";
const BODY: &str = r#"{"model":"gpt-5.5","input":"hi"}"#;
/// OpenCode's ChatGPT refresh grant of its placeholder: form-encoded, with
/// the Codex CLI's client id (`plugin/openai/codex.ts`, `refreshAccessToken`).
const OPENCODE_CHATGPT_REFRESH: &str = "grant_type=refresh_token&refresh_token=ah-proxy-managed&client_id=app_EMoamEEZ73f0CkXaXp7hrann";
/// OpenCode's SuperGrok refresh grant: form-encoded, the grok CLI's client
/// id, posted to `https://auth.x.ai/oauth2/token` directly (`plugin/xai.ts`).
const OPENCODE_XAI_REFRESH: &str = "grant_type=refresh_token&refresh_token=ah-proxy-managed&client_id=b1a00492-073a-47ea-816f-4c329264a828";
const FORM: &str = "application/x-www-form-urlencoded";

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

/// Store `login` as `agent` account `name`, held by this host.
async fn add_held(
    setup: &ProxySetup,
    agent: ah_credentials::AgentSoftware,
    name: &str,
    login: serde_json::Value,
) {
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

/// A proxy setup routed to `sim` on a host that holds logins.
async fn held_setup(work: &Path, sim: &RotatingProviderSim) -> ProxySetup {
    let mut setup = ProxySetup::new(work).await;
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    mark_this_device(&setup);
    setup
}

/// Open a capture session; the parsed `201` body and its
/// `Proxy-Authorization`.
async fn open(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    agent: &str,
    account: Option<&str>,
    ah_session_id: &str,
) -> (serde_json::Value, String) {
    let mut request = serde_json::json!({ "ah_session_id": ah_session_id, "agent": agent });
    if let Some(account) = account {
        request["account"] = serde_json::Value::String(account.to_string());
    }
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &request).await;
    if response.status != 201 {
        log.fail(format!(
            "capture session {agent}/{account:?}: {} {}",
            response.status,
            response.body_text()
        ));
    }
    let issued: serde_json::Value = serde_json::from_slice(&response.body).expect("201 JSON");
    log.line(format!("{agent} capture session: {issued}"));
    let auth = basic(&capture_session_id(&response), VALID_TOKEN);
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

/// OpenCode's ChatGPT model request: the Codex backend path, the
/// placeholder as `Bearer` and OpenCode's `ChatGPT-Account-Id` spelling.
fn chatgpt_request() -> String {
    format!(
        "POST {CODEX_PATH} HTTP/1.1\r\nHost: chatgpt.com\r\ncontent-type: application/json\r\n\
         authorization: Bearer {PLACEHOLDER}\r\nChatGPT-Account-Id: {PLACEHOLDER}\r\n\
         originator: opencode\r\ncontent-length: {}\r\n\r\n{BODY}",
        BODY.len()
    )
}

/// A form-encoded `POST` of `body` to `target` on `host`.
fn form_post(host: &str, target: &str, body: &str) -> String {
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: {FORM}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Whether `body` is the proxy's placeholder refresh answer.
fn is_placeholder_answer(body: &[u8]) -> bool {
    let answer: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    answer["refresh_token"] == PLACEHOLDER
        && answer["expires_in"].as_u64().is_some_and(|seconds| seconds > 300 * 24 * 3600)
        && ah_credentials::held_placeholder::is_placeholder_token(
            answer["access_token"].as_str().unwrap_or_default(),
        )
}

/// Decision Q39: one held ChatGPT login serves a `codex` session and an
/// `opencode` session at once. Both send model requests concurrently over
/// six two-second refresh cycles; the proxy refreshes the one login once per
/// cycle, without reuse, and every request is served with its current access
/// token and ChatGPT account id. OpenCode's capture session carries the
/// `codex-chatgpt` placeholder (rendered in OpenCode's layout on the device),
/// and OpenCode's own refresh of it, form-encoded, is answered by the proxy:
/// the simulated token endpoint never sees the placeholder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_held_chatgpt_login_serves_codex_and_opencode_sessions_without_reuse() {
    let mut log = TestLog::new("one_held_chatgpt_login_serves_codex_and_opencode");
    let work = tempfile::tempdir().expect("tempdir");
    let cycle = Duration::from_secs(2);
    let sim = RotatingProviderSim::start(work.path(), cycle).await;
    let setup = held_setup(work.path(), &sim).await;
    let chatgpt = sim.new_login(Style::Codex);
    add_held(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "held-chatgpt",
        chatgpt.codex_auth_json(),
    )
    .await;
    let proxy = setup.start(&mut log, "family").await;
    let ca_pem = setup.ca_pem();

    let (codex, codex_auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        "codex",
        Some("held-chatgpt"),
        "ses-codex",
    )
    .await;
    // Unnamed: the proxy selects the only account that serves OpenCode.
    let (opencode, opencode_auth) =
        open(&proxy, &ca_pem, &mut log, "opencode", None, "ses-opencode").await;
    log.check(
        opencode["account"] == "held-chatgpt" && opencode["selection_reason"] == "only_account",
        "the OpenCode session is bound to the held ChatGPT login of the Codex family",
    );
    let descriptor = serde_json::json!({
        "shape": "codex-chatgpt", "plan_type": "plus", "account_id": CHATGPT_ACCOUNT_ID
    });
    log.check(
        codex["placeholder"] == descriptor && opencode["placeholder"] == descriptor,
        "both sessions carry the codex-chatgpt placeholder descriptor",
    );

    let started = std::time::Instant::now();
    let run_for = cycle * 6 + Duration::from_millis(1500);
    let failures = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let received = Arc::new(std::sync::Mutex::new(String::new()));
    let proxy = Arc::new(proxy);
    let mut tasks = Vec::new();
    for auth in [codex_auth.clone(), opencode_auth.clone()] {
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
                        tunnel(&proxy, &ca_pem, "chatgpt.com", &auth, &chatgpt_request()).await;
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
        grants.iter().all(|grant| grant.outcome == "rotated"),
        "every grant presented the current refresh token (no reuse)",
    );
    log.check(
        !sim.revoked(chatgpt.family),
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
            "one refresh per cycle for both agents ({} <= {max_cycles})",
            grants.len()
        ),
    );
    let inferences = sim.inferences();
    log.check(
        inferences.len() == total && inferences.iter().all(|request| request.status == 200),
        format!(
            "the provider served every request once ({})",
            inferences.len()
        ),
    );
    log.check(
        inferences.iter().all(|request| {
            request.chatgpt_account_id.as_deref() == Some(CHATGPT_ACCOUNT_ID)
                && request.generation.is_some_and(|(used, newest)| used + 1 >= newest)
        }),
        "every request carried the current access token and the held login's account id",
    );
    log.check(
        !inferences.iter().any(|request| request.authorization.contains(PLACEHOLDER)),
        "the placeholder never reached the provider",
    );

    // OpenCode's own refresh of its placeholder (it refreshes when the stored
    // `expires` has passed): answered here, never forwarded.
    let grants_before = sim.grants().len();
    let refreshed = tunnel(
        &proxy,
        &ca_pem,
        "auth.openai.com",
        &opencode_auth,
        &form_post("auth.openai.com", "/oauth/token", OPENCODE_CHATGPT_REFRESH),
    )
    .await;
    log.check(
        refreshed.status == 200 && is_placeholder_answer(&refreshed.body),
        format!(
            "OpenCode's form-encoded placeholder refresh is answered with a placeholder pair ({})",
            refreshed.status
        ),
    );
    received.lock().expect("received").push_str(&refreshed.body_text());
    log.check(
        sim.grants()
            .iter()
            .skip(grants_before)
            .all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder grant never reached the simulated token endpoint",
    );
    log.check(
        !sim.grants().iter().any(|grant| grant.presented == PLACEHOLDER),
        "no grant at the provider ever carried the placeholder",
    );
    let received = received.lock().expect("received").clone();
    let leaked = sim.issued_tokens().into_iter().filter(|token| received.contains(token)).count();
    log.check(leaked == 0, "no issued token reached either device");
    let output = proxy.output();
    log.check(
        output.contains("answered a device agent's placeholder refresh"),
        "the proxy logs the placeholder refresh it answered",
    );
    log.check(
        !sim.issued_tokens().iter().any(|token| output.contains(token.as_str())),
        "the proxy log holds no issued token",
    );
}

/// Selection counts load per account across agents (decision Q39): with two
/// held ChatGPT logins and a live Codex session on the first, an unnamed
/// OpenCode session is bound to the second; a named OpenCode session can
/// still choose the first, and a Codex session never sees an OpenCode-only
/// account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn load_on_a_held_login_counts_across_codex_and_opencode() {
    let mut log = TestLog::new("load_on_a_held_login_counts_across_codex_and_opencode");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let setup = held_setup(work.path(), &sim).await;
    for name in ["chatgpt-a", "chatgpt-b"] {
        add_held(
            &setup,
            ah_credentials::AgentSoftware::Codex,
            name,
            sim.new_login(Style::Codex).codex_auth_json(),
        )
        .await;
    }
    setup
        .add_account(
            ah_credentials::AgentSoftware::Opencode,
            "zen-only",
            serde_json::json!({ "opencode": { "type": "api", "key": "fake-zen-key" } }),
        )
        .await;
    // Only the two held logins compete: the OpenCode key account is
    // inactive (it still exists, so a Codex session naming it is refused for
    // not serving Codex rather than for its status).
    let config = credentials_config(&setup);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for entry in registry.accounts.iter_mut().filter(|entry| entry.name == "zen-only") {
        entry.status = ah_credentials::AccountStatus::Inactive;
    }
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    let proxy = setup.start(&mut log, "load").await;
    let ca_pem = setup.ca_pem();

    let (_, codex_auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        "codex",
        Some("chatgpt-a"),
        "ses-codex-load",
    )
    .await;
    let used = tunnel(
        &proxy,
        &ca_pem,
        "chatgpt.com",
        &codex_auth,
        &chatgpt_request(),
    )
    .await;
    log.check(used.status == 200, "the Codex session uses chatgpt-a");
    let (opencode, _) = open(&proxy, &ca_pem, &mut log, "opencode", None, "ses-oc-load").await;
    log.check(
        opencode["account"] == "chatgpt-b",
        format!(
            "the unnamed OpenCode session avoids the login a Codex session is using: {}",
            opencode["account"]
        ),
    );
    let (named, _) = open(
        &proxy,
        &ca_pem,
        &mut log,
        "opencode",
        Some("chatgpt-a"),
        "ses-oc-named",
    )
    .await;
    log.check(
        named["account"] == "chatgpt-a" && named["selection_reason"] == "named",
        "a named OpenCode session gets the held login it names",
    );
    let refused = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "ses-codex-zen", "agent": "codex", "account": "zen-only" }),
    )
    .await;
    log.check(
        refused.status != 201 && error_code(&refused) == "remote_proxy_account_not_found",
        format!(
            "a Codex session cannot name an OpenCode account ({} {})",
            refused.status,
            error_code(&refused)
        ),
    );
}

/// A held grok login (OpenCode's SuperGrok login, issued to the grok CLI's
/// client, decision Q39) serves an OpenCode session on `api.x.ai`, and
/// OpenCode's refresh, posted to `auth.x.ai/oauth2/token` directly without
/// OpenID discovery, is answered by the proxy and never forwarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn supergrok_refresh_straight_to_the_token_endpoint_is_answered_for_opencode() {
    let mut log = TestLog::new("supergrok_refresh_straight_to_the_token_endpoint");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let setup = held_setup(work.path(), &sim).await;
    let grok = sim.new_login(Style::Grok);
    add_held(
        &setup,
        ah_credentials::AgentSoftware::Grok,
        "held-supergrok",
        grok.grok_auth_json(),
    )
    .await;
    let proxy = setup.start(&mut log, "supergrok").await;
    let ca_pem = setup.ca_pem();

    let (issued, auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        "opencode",
        Some("held-supergrok"),
        "ses-xai",
    )
    .await;
    log.check(
        issued["placeholder"]["shape"] == "grok-oidc"
            && issued["placeholder"]["client_id"] == GROK_CLIENT_ID,
        "the OpenCode session carries the grok-oidc placeholder descriptor",
    );
    let body = r#"{"model":"grok-4","messages":[{"role":"user","content":"hi"}]}"#;
    let model = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: api.x.ai\r\ncontent-type: application/json\r\n\
         authorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let served = tunnel(&proxy, &ca_pem, "api.x.ai", &auth, &model).await;
    log.check(
        served.status == 200
            && sim.inferences().last().is_some_and(|record| {
                record.generation.is_some() && !record.authorization.contains(PLACEHOLDER)
            }),
        format!(
            "OpenCode's request on api.x.ai is served with the held token ({})",
            served.status
        ),
    );

    let refreshed = tunnel(
        &proxy,
        &ca_pem,
        "auth.x.ai",
        &auth,
        &form_post("auth.x.ai", "/oauth2/token", OPENCODE_XAI_REFRESH),
    )
    .await;
    log.check(
        refreshed.status == 200 && is_placeholder_answer(&refreshed.body),
        format!(
            "the direct /oauth2/token placeholder refresh is answered ({} {})",
            refreshed.status,
            refreshed.body_text()
        ),
    );
    log.check(
        !sim.grants().iter().any(|grant| grant.presented == PLACEHOLDER),
        "the placeholder never reached the simulated xAI token endpoint",
    );
    log.check(
        !sim.issued_tokens()
            .iter()
            .any(|token| refreshed.body_text().contains(token.as_str())),
        "the answer carries no issued token",
    );
}

/// OpenCode's gateway serves three protocols on one host, each with its own
/// credential header: the proxy presents the Zen key in the header the
/// request carries (`authorization: Bearer` for `chat/completions` and
/// `responses`, `x-api-key` for `messages`, `x-goog-api-key` for Gemini
/// models), and as `Bearer` when it carried none. A Go key goes to
/// `/zen/go/v1` alike. The Copilot login is presented on
/// `api.githubcopilot.com` as `Bearer`, and never to `opencode.ai`. The
/// capture sessions describe the OpenCode placeholder entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_opencode_gateway_key_is_presented_in_the_header_the_request_carries() {
    let mut log = TestLog::new("the_opencode_gateway_key_is_presented_in_the_header");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::bare(work.path());
    setup.routes.push(provider.route_arg_for("opencode.ai"));
    setup.routes.push(provider.route_arg_for("api.githubcopilot.com"));
    setup.upstream_ca = Some(provider.ca_path.clone());
    for (name, payload) in [
        (
            "zen",
            serde_json::json!({ "opencode": { "type": "api", "key": "fake-zen-key" } }),
        ),
        (
            "go",
            serde_json::json!({ "opencode-go": { "type": "api", "key": "fake-go-key" } }),
        ),
        (
            "copilot",
            serde_json::json!({ "github-copilot": {
                "type": "oauth", "refresh": "gho_fakecopilot", "access": "gho_fakecopilot", "expires": 0
            } }),
        ),
    ] {
        setup.add_account(ah_credentials::AgentSoftware::Opencode, name, payload).await;
    }
    let proxy = setup.start(&mut log, "gateway").await;
    let ca_pem = setup.ca_pem();

    let (zen, zen_auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        "opencode",
        Some("zen"),
        "ses-zen",
    )
    .await;
    log.check(
        zen["placeholder"]
            == serde_json::json!({ "shape": "opencode-key", "provider": "opencode" }),
        "the Zen session describes the `opencode` placeholder entry",
    );
    let body = r#"{"model":"m","messages":[]}"#;
    for (target, header, expected) in [
        (
            "/zen/v1/chat/completions",
            Some(format!("authorization: Bearer {PLACEHOLDER}")),
            ("authorization", "Bearer fake-zen-key"),
        ),
        (
            "/zen/v1/messages",
            Some(format!("x-api-key: {PLACEHOLDER}")),
            ("x-api-key", "fake-zen-key"),
        ),
        (
            "/zen/v1/models/gemini-3-pro:streamGenerateContent",
            Some(format!("x-goog-api-key: {PLACEHOLDER}")),
            ("x-goog-api-key", "fake-zen-key"),
        ),
        (
            "/zen/v1/responses",
            None,
            ("authorization", "Bearer fake-zen-key"),
        ),
    ] {
        let header = header.map(|header| format!("{header}\r\n")).unwrap_or_default();
        let request = format!(
            "POST {target} HTTP/1.1\r\nHost: opencode.ai\r\ncontent-type: application/json\r\n\
             {header}content-length: {}\r\n\r\n{body}",
            body.len()
        );
        let response = tunnel(&proxy, &ca_pem, "opencode.ai", &zen_auth, &request).await;
        log.check(
            response.status == 200,
            format!("{target}: served ({})", response.status),
        );
        let seen = provider.next_request(&mut log).await;
        let presented: Vec<(&str, Vec<String>)> = ["authorization", "x-api-key", "x-goog-api-key"]
            .into_iter()
            .map(|name| (name, seen.header_values(name)))
            .filter(|(_, values)| !values.is_empty())
            .collect();
        log.check(
            presented == vec![(expected.0, vec![expected.1.to_string()])],
            format!(
                "{target}: only {} carries the key ({:?})",
                expected.0,
                presented.iter().map(|(name, _)| *name).collect::<Vec<_>>()
            ),
        );
    }

    let (go, go_auth) = open(&proxy, &ca_pem, &mut log, "opencode", Some("go"), "ses-go").await;
    log.check(
        go["placeholder"]["provider"] == "opencode-go",
        "the Go session describes the `opencode-go` placeholder entry",
    );
    let request = format!(
        "POST /zen/go/v1/chat/completions HTTP/1.1\r\nHost: opencode.ai\r\ncontent-type: application/json\r\n\
         authorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let response = tunnel(&proxy, &ca_pem, "opencode.ai", &go_auth, &request).await;
    let seen = provider.next_request(&mut log).await;
    log.check(
        response.status == 200
            && seen.header_values("authorization") == vec!["Bearer fake-go-key".to_string()],
        "the Go key is presented on /zen/go/v1",
    );

    let (copilot, copilot_auth) = open(
        &proxy,
        &ca_pem,
        &mut log,
        "opencode",
        Some("copilot"),
        "ses-copilot",
    )
    .await;
    log.check(
        copilot["placeholder"]
            == serde_json::json!({ "shape": "opencode-key", "provider": "github-copilot" }),
        "the Copilot session describes the `github-copilot` placeholder entry",
    );
    let request = format!(
        "POST /chat/completions HTTP/1.1\r\nHost: api.githubcopilot.com\r\ncontent-type: application/json\r\n\
         authorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let response = tunnel(
        &proxy,
        &ca_pem,
        "api.githubcopilot.com",
        &copilot_auth,
        &request,
    )
    .await;
    let seen = provider.next_request(&mut log).await;
    log.check(
        response.status == 200
            && seen.header_values("authorization") == vec!["Bearer gho_fakecopilot".to_string()],
        "the Copilot token is presented on api.githubcopilot.com",
    );
    let (status, head, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        "opencode.ai:443",
        Some(&copilot_auth),
    )
    .await;
    log.check(
        status != 200,
        format!("the Copilot login is never presented to opencode.ai: {head:?}"),
    );
    log.check(
        provider.drain().is_empty(),
        "nothing else reached the recording provider",
    );
    let output = proxy.output();
    for key in ["fake-zen-key", "fake-go-key", "gho_fakecopilot"] {
        log.check(
            !output.contains(key),
            format!("the proxy log holds no {key}"),
        );
    }
}

/// Issue `2026-11-14-the-hub-refuses-every-opencode-vault-account-as-an-unsupported-credential`:
/// the accounts `ah accounts add kimi|zai|minimax` seals are OpenCode accounts
/// whose payload is a coding-plan member (`specs/Account-Onboarding.md`), a
/// credential the proxy deliberately does not present
/// (`CODING_PLAN_OPENCODE_MEMBERS`: a Moonshot key sent as Anthropic's would
/// reach a third party). The refusal stays, but it must say what it refused:
/// the kind of credential (the member's provider id, never the key), what the
/// proxy does serve, and what to do, so the operator is not left with the
/// bare code. A served account of the same agent is still served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unserved_opencode_credential_is_refused_naming_its_kind_and_the_way_out() {
    let mut log =
        TestLog::new("an_unserved_opencode_credential_is_refused_naming_its_kind_and_the_way_out");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::bare(work.path());
    for (name, payload) in [
        (
            "plan-zai",
            serde_json::json!({ "zai-coding-plan": { "type": "api", "key": "fake-zai-plan-key" } }),
        ),
        (
            "plan-kimi",
            serde_json::json!({ "kimi-code": { "type": "api", "key": "fake-kimi-plan-key" } }),
        ),
        (
            "other",
            serde_json::json!({ "openrouter": { "type": "api", "key": "fake-openrouter-key" } }),
        ),
        (
            "zen",
            serde_json::json!({ "opencode": { "type": "api", "key": "fake-zen-key" } }),
        ),
    ] {
        setup.add_account(ah_credentials::AgentSoftware::Opencode, name, payload).await;
    }
    let proxy = setup.start(&mut log, "unserved").await;
    let ca_pem = setup.ca_pem();

    for (account, kind) in [
        ("plan-zai", "zai-coding-plan"),
        ("plan-kimi", "kimi-code"),
        ("other", "openrouter"),
    ] {
        let request = serde_json::json!({
            "ah_session_id": format!("ses-{account}"), "agent": "opencode", "account": account
        });
        let response = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &request).await;
        let body = response.body_text();
        log.check(
            response.status == 403 && body.contains("remote_proxy_unsupported_credential"),
            format!(
                "{account}: refused as an unsupported credential ({})",
                response.status
            ),
        );
        let message = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|json| json["message"].as_str().map(str::to_string))
            .unwrap_or_default();
        log.check(
            message.contains(kind),
            format!("{account}: the refusal names the credential kind {kind:?}: {message}"),
        );
        log.check(
            message.contains("Zen") && message.contains("direct-agents"),
            format!("{account}: the refusal says what is served and what to do: {message}"),
        );
        log.check(
            !body.contains("fake-"),
            format!("{account}: the refusal carries no key"),
        );
    }

    let request = serde_json::json!({
        "ah_session_id": "ses-zen", "agent": "opencode", "account": "zen"
    });
    let served = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &request).await;
    log.check(
        served.status == 201,
        format!(
            "a served OpenCode account still opens a session ({})",
            served.status
        ),
    );
    let output = proxy.output();
    for key in [
        "fake-zai-plan-key",
        "fake-kimi-plan-key",
        "fake-openrouter-key",
    ] {
        log.check(
            !output.contains(key),
            format!("the proxy log holds no {key}"),
        );
    }
}
