// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy presents a credential its host holds only for the
//! requests on its host's allowlist (`specs/LLM-Request-Capture.md` § Remote
//! proxy service, "Path allowlist"; decision Q42).
//!
//! One real `llm-api-proxy serve-remote` process (a separate process on a
//! `127.0.0.1` port, as in `remote_claude.rs`) holds one account of each
//! kind the proxy serves: a held Claude Code claude.ai login and a Claude API
//! key, a held Codex ChatGPT login, a held `grok login`, an Amp API key and
//! an OpenCode Zen key. A device (a test client) opens a capture session on
//! each and sends, through a `CONNECT` tunnel with its placeholder
//! credential:
//!
//! - an inference request: forwarded, and the simulated provider sees the
//!   proxy host's credential;
//! - the provider's credential-minting and account-management requests
//!   (Anthropic's `create_api_key`, OpenAI's admin keys, ChatGPT's rate-limit
//!   credits and plugin installs, xAI key paths, Amp's `createAccessToken`
//!   and CLI token redemption, OpenCode's console token endpoint), also
//!   disguised with dot segments, a method from the body, an allowed
//!   method in the query with a minting one in the body or later in the
//!   query, a method named twice in the body, or a method-override header:
//!   each is answered `403` `remote_proxy_path_refused`, and the simulated
//!   provider receives nothing for it, so the held credential was never
//!   presented.
//!
//! # Mocks
//!
//! - **Rotating provider simulator** (`support/rotating_provider.rs`): the
//!   providers' APIs and token endpoints. Justification: no test may present
//!   a token to a real provider.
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
const CLAUDE_API_KEY: &str = "sk-ant-api03-fake-proxy-host-key-0002";
const AMP_KEY: &str = "sgamp_user_fake_proxy_host_key_0003";
const ZEN_KEY: &str = "fake-zen-key-0004";
const PATH_REFUSED: &str = "remote_proxy_path_refused";

fn credentials_config(setup: &ProxySetup) -> ah_credentials::CredentialsConfig {
    ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    }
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

/// Open a capture session for `agent` on `account`; its
/// `Proxy-Authorization`.
async fn open(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    agent: &str,
    account: &str,
) -> String {
    let request = serde_json::json!({
        "ah_session_id": format!("ses-{account}"),
        "agent": agent,
        "account": account,
    });
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &request).await;
    if response.status != 201 {
        log.fail(format!(
            "{agent} capture session {account}: {} {}",
            response.status,
            response.body_text()
        ));
    }
    basic(&capture_session_id(&response), VALID_TOKEN)
}

/// `method target` with `body` to `host` through a new tunnel, carrying the
/// placeholder in every credential header an agent on the device uses.
async fn send(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    host: &str,
    method: &str,
    target: &str,
    body: &str,
) -> HttpResponse {
    send_with(proxy, ca_pem, auth, host, method, target, "", body).await
}

/// [`send`] with `extra` (complete header lines) added to the request head.
#[allow(clippy::too_many_arguments)]
async fn send_with(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    host: &str,
    method: &str,
    target: &str,
    extra: &str,
    body: &str,
) -> HttpResponse {
    // Anthropic's version header only where Claude Code sends it: the
    // simulator tells the providers apart by their headers.
    let anthropic = if host == "api.anthropic.com" {
        "anthropic-version: 2023-06-01\r\n"
    } else {
        ""
    };
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\n\
         {anthropic}{extra}authorization: Bearer {PLACEHOLDER}\r\nx-api-key: {PLACEHOLDER}\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    );
    let (status, head, tunnel) =
        connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
    assert_eq!(status, 200, "CONNECT {host}: {head}");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), ca_pem, host).await.expect("tunnel TLS");
    exchange(&mut inner, request.as_bytes()).await
}

/// How many requests the simulator received on its APIs (inference and
/// OpenCode's gateway alike).
fn received(sim: &RotatingProviderSim) -> usize {
    sim.inferences().len() + sim.gateway_requests().len()
}

/// One session's checks: `allowed` is forwarded with the proxy host's
/// credential; each of `refused` is answered `403 remote_proxy_path_refused`
/// and nothing reaches the simulator for it.
#[allow(clippy::too_many_arguments)]
async fn check_session(
    proxy: &ProxyProcess,
    ca_pem: &str,
    sim: &RotatingProviderSim,
    log: &mut TestLog,
    auth: &str,
    allowed: (&str, &str, &str, &str),
    refused: &[(&str, &str, &str, &str)],
) {
    let (host, method, target, body) = allowed;
    let before = received(sim);
    let served = send(proxy, ca_pem, auth, host, method, target, body).await;
    log.check(
        served.status == 200 && received(sim) == before + 1,
        format!(
            "{method} {host}{target} is forwarded ({} {})",
            served.status,
            served.body_text()
        ),
    );
    for (host, method, target, body) in refused {
        check_refused(
            proxy,
            ca_pem,
            sim,
            log,
            auth,
            (host, method, target, "", body),
        )
        .await;
    }
}

/// `method target` with the `extra` header lines and `body` to `host` is
/// answered `403 remote_proxy_path_refused` and nothing reaches the
/// simulator for it.
async fn check_refused(
    proxy: &ProxyProcess,
    ca_pem: &str,
    sim: &RotatingProviderSim,
    log: &mut TestLog,
    auth: &str,
    (host, method, target, extra, body): (&str, &str, &str, &str, &str),
) {
    let before = received(sim);
    let answer = send_with(proxy, ca_pem, auth, host, method, target, extra, body).await;
    let code = serde_json::from_slice::<serde_json::Value>(&answer.body)
        .ok()
        .and_then(|body| body["error"].as_str().map(str::to_string));
    log.check(
        answer.status == 403 && code.as_deref() == Some(PATH_REFUSED),
        format!(
            "{method} {host}{target} [{}] is refused with {PATH_REFUSED} ({} {})",
            extra.trim(),
            answer.status,
            answer.body_text()
        ),
    );
    log.check(
        received(sim) == before,
        format!(
            "{method} {host}{target} [{}]: nothing reached the provider",
            extra.trim()
        ),
    );
}

/// Decision Q42: per provider, inference is served and the credential-minting
/// and account-management endpoints are refused without presenting the
/// proxy host's credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn minting_and_account_requests_are_refused_without_presenting_the_credential() {
    use ah_credentials::AgentSoftware;
    let mut log = TestLog::new("minting_and_account_requests_are_refused");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    sim.add_claude_key(CLAUDE_API_KEY);
    sim.add_amp_key(AMP_KEY);
    sim.add_gateway_key(ZEN_KEY);
    let mut setup = ProxySetup::bare(work.path());
    setup.routes.extend(sim.route_args());
    setup.routes.extend(sim.claude_route_args());
    setup.routes.extend(sim.amp_route_args());
    setup.routes.extend(sim.gateway_route_args());
    // `api.openai.com` goes to the simulator too, so a request the proxy
    // wrongly forwarded could never reach the real provider.
    let port = sim.route_args()[0].rsplit(':').next().expect("port").to_string();
    setup.routes.push(format!("api.openai.com=https://localhost:{port}"));
    setup.upstream_ca = Some(sim.ca_path.clone());
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        serde_json::json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");

    let claude = sim.new_login(Style::Claude);
    add_held(
        &setup,
        AgentSoftware::Claude,
        "claude-held",
        claude.claude_credentials_json(),
    )
    .await;
    setup
        .add_account(
            AgentSoftware::Claude,
            "claude-key",
            serde_json::json!({ "ANTHROPIC_API_KEY": CLAUDE_API_KEY }),
        )
        .await;
    let codex = sim.new_login(Style::Codex);
    add_held(
        &setup,
        AgentSoftware::Codex,
        "codex-held",
        codex.codex_auth_json(),
    )
    .await;
    let grok = sim.new_login(Style::Grok);
    add_held(
        &setup,
        AgentSoftware::Grok,
        "grok-held",
        grok.grok_auth_json(),
    )
    .await;
    setup
        .add_account(
            AgentSoftware::Amp,
            "amp-key",
            serde_json::json!({
                "auth_mode": "api-key",
                "server_url": "https://ampcode.com/",
                "api_key": AMP_KEY,
            }),
        )
        .await;
    setup
        .add_account(
            AgentSoftware::Opencode,
            "opencode-zen",
            serde_json::json!({ "opencode": { "type": "api", "key": ZEN_KEY } }),
        )
        .await;
    let proxy = setup.start(&mut log, "path-allowlist").await;
    let ca_pem = setup.ca_pem();

    let messages = r#"{"model":"claude-sim","max_tokens":16,"messages":[]}"#;
    let anthropic_refused: &[(&str, &str, &str, &str)] = &[
        (
            "api.anthropic.com",
            "POST",
            "/api/oauth/claude_cli/create_api_key",
            "",
        ),
        (
            "api.anthropic.com",
            "GET",
            "/api/oauth/claude_cli/roles",
            "",
        ),
        (
            "api.anthropic.com",
            "POST",
            "/api/auth/trusted_devices",
            "{}",
        ),
        (
            "api.anthropic.com",
            "POST",
            "/v1/messages/../../api/oauth/claude_cli/create_api_key",
            "",
        ),
        (
            "api.anthropic.com",
            "POST",
            "/v1/messages/%2e%2e/%2e%2e/api/oauth/claude_cli/create_api_key",
            "",
        ),
        (
            "api.anthropic.com",
            "PUT",
            "/api/oauth/organizations/00000000-0000-0000-0000-000000000000/overage_spend_limit",
            "{}",
        ),
        (
            "api.anthropic.com",
            "POST",
            "/v1/organizations/api_keys",
            "{}",
        ),
        ("api.anthropic.com", "GET", "/v1/messages", ""),
    ];
    for account in ["claude-held", "claude-key"] {
        let auth = open(&proxy, &ca_pem, &mut log, "claude", account).await;
        check_session(
            &proxy,
            &ca_pem,
            &sim,
            &mut log,
            &auth,
            ("api.anthropic.com", "POST", "/v1/messages", messages),
            anthropic_refused,
        )
        .await;
        // A header asking for another method: a server honouring it would
        // run an allowed `GET` as an account `PATCH`, or inference as a
        // `DELETE`.
        for (method, target, extra) in [
            (
                "GET",
                "/api/oauth/account/settings",
                "X-HTTP-Method-Override: PATCH\r\n",
            ),
            ("POST", "/v1/messages", "x-http-method: DELETE\r\n"),
        ] {
            check_refused(
                &proxy,
                &ca_pem,
                &sim,
                &mut log,
                &auth,
                ("api.anthropic.com", method, target, extra, messages),
            )
            .await;
        }
    }

    let responses = r#"{"model":"test-model","input":"hi"}"#;
    let auth = open(&proxy, &ca_pem, &mut log, "codex", "codex-held").await;
    check_session(
        &proxy,
        &ca_pem,
        &sim,
        &mut log,
        &auth,
        (
            "chatgpt.com",
            "POST",
            "/backend-api/codex/responses",
            responses,
        ),
        &[
            (
                "chatgpt.com",
                "POST",
                "/backend-api/wham/rate-limit-reset-credits/consume",
                "{}",
            ),
            (
                "chatgpt.com",
                "POST",
                "/backend-api/ps/plugins/plugin_x/install",
                "{}",
            ),
            ("chatgpt.com", "POST", "/backend-api/wham/tasks", "{}"),
            ("chatgpt.com", "GET", "/api/auth/session", ""),
            (
                "api.openai.com",
                "POST",
                "/v1/organization/admin_api_keys",
                "{}",
            ),
            (
                "api.openai.com",
                "POST",
                "/v1/realtime/client_secrets",
                "{}",
            ),
        ],
    )
    .await;

    let auth = open(&proxy, &ca_pem, &mut log, "grok", "grok-held").await;
    check_session(
        &proxy,
        &ca_pem,
        &sim,
        &mut log,
        &auth,
        ("api.x.ai", "POST", "/v1/chat/completions", responses),
        &[
            ("api.x.ai", "POST", "/v1/api-key", "{}"),
            ("cli-chat-proxy.grok.com", "POST", "/v1/api-key", "{}"),
            ("cli-chat-proxy.grok.com", "DELETE", "/v1/user", ""),
        ],
    )
    .await;

    let auth = open(&proxy, &ca_pem, &mut log, "amp", "amp-key").await;
    check_session(
        &proxy,
        &ca_pem,
        &sim,
        &mut log,
        &auth,
        ("ampcode.com", "POST", "/api/internal?getUserInfo", "{}"),
        &[
            (
                "ampcode.com",
                "POST",
                "/api/internal?createAccessToken",
                "{}",
            ),
            (
                "ampcode.com",
                "POST",
                "/api/internal?createGitAccessToken",
                "{}",
            ),
            (
                "ampcode.com",
                "POST",
                "/api/internal?mintPortalLoginURL",
                "{}",
            ),
            (
                "ampcode.com",
                "POST",
                "/api/internal?getUserInfo",
                r#"{"method":"createAccessToken","params":{}}"#,
            ),
            (
                "ampcode.com",
                "POST",
                "/api/internal",
                r#"{"method":"getGitHubGitAccessToken","params":{}}"#,
            ),
            // A method named twice (JSON parsers disagree on which wins),
            // a minting name later in the query, a batch array.
            (
                "ampcode.com",
                "POST",
                "/api/internal?getUserInfo",
                r#"{"method":"getUserInfo","method":"createAccessToken"}"#,
            ),
            (
                "ampcode.com",
                "POST",
                "/api/internal?getUserInfo&createAccessToken",
                "",
            ),
            (
                "ampcode.com",
                "POST",
                "/api/internal?getUserInfo",
                r#"[{"method":"createAccessToken"}]"#,
            ),
            ("ampcode.com", "POST", "/api/auth/cli-redeem", "{}"),
            ("ampcode.com", "POST", "/api/auth/oauth-logout", "{}"),
        ],
    )
    .await;

    let auth = open(&proxy, &ca_pem, &mut log, "opencode", "opencode-zen").await;
    check_session(
        &proxy,
        &ca_pem,
        &sim,
        &mut log,
        &auth,
        ("opencode.ai", "POST", "/zen/v1/responses", responses),
        &[
            ("opencode.ai", "POST", "/console/auth/device/token", "{}"),
            ("opencode.ai", "GET", "/console/api/user", ""),
        ],
    )
    .await;

    // The proxy host's credentials reached the simulator only on the
    // forwarded requests, and the refusals are in the proxy's log.
    let inferences = sim.inferences();
    log.check(
        inferences.iter().all(|record| {
            !record.path.contains("create_api_key")
                && !record.path.contains("admin_api_keys")
                && !record.path.contains("/api/auth/")
        }),
        format!(
            "no refused path reached the simulator: {:?}",
            inferences
                .iter()
                .map(|record| format!("{} {}", record.method, record.path))
                .collect::<Vec<_>>()
        ),
    );
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "no grant carried the placeholder",
    );
    let output = proxy.output();
    log.check(
        output.contains(PATH_REFUSED),
        "the proxy log names the refusals",
    );
    log.check(
        !output.contains(CLAUDE_API_KEY) && !output.contains(AMP_KEY) && !output.contains(ZEN_KEY),
        "the proxy log holds no key",
    );
    let issued = sim.issued_tokens();
    log.check(
        !issued.iter().any(|token| output.contains(token.as_str())),
        "the proxy log holds no issued token",
    );
}
