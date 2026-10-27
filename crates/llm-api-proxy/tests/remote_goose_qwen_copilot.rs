// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose, Qwen Code and GitHub Copilot CLI sessions on the remote proxy
//! (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`, decisions Q53-Q55;
//! `specs/Remote-LLM-Proxy-Coverage.md` G9).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with a real temporary `ah-credentials`
//! registry, as `remote_opencode.rs` does. Devices are test clients: TLS to
//! the listener, a capture session for the agent, then `CONNECT` tunnels
//! carrying the requests the agents send, with the remote-mode placeholder
//! where the agent puts its key.
//!
//! - A Goose key is presented on its provider's host only, in that
//!   provider's header (`Authorization: Bearer`, `x-api-key`,
//!   `x-goog-api-key`); the capture session describes the provider for the
//!   device.
//! - A Qwen Code key is presented on its endpoint's host only; a key of an
//!   endpoint the proxy does not serve is refused.
//! - A Copilot GitHub token is presented on `api.githubcopilot.com` in place
//!   of Copilot's `openshell:resolve:env:` placeholder; the GitHub MCP server
//!   is refused and a token Copilot itself refuses is not served.
//!
//! # Mocks
//!
//! - **Recording provider** (`support/remote_proxy.rs`, `ProviderSim`) for
//!   every provider host: records every request head so the injected header
//!   can be checked outside the code under test. Justification: a test must
//!   never present a key to a real provider.
//!
//! Every key, token and account here is a fake test value; token-shaped
//! values are assembled at run time.

#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use rotating_provider::{RotatingProviderSim, Style};
use support::*;

const PLACEHOLDER: &str = "ah-proxy-managed";
const BODY: &str = r#"{"model":"m","messages":[]}"#;

/// Open a capture session for `agent` naming `account`; the parsed `201`
/// body and its `Proxy-Authorization`.
async fn open(
    proxy: &ProxyProcess,
    ca_pem: &str,
    log: &mut TestLog,
    agent: &str,
    account: &str,
) -> (serde_json::Value, String) {
    let request = serde_json::json!({
        "ah_session_id": format!("ses-{agent}-{account}"),
        "agent": agent,
        "account": account,
    });
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &request).await;
    if response.status != 201 {
        log.fail(format!(
            "capture session {agent}/{account}: {} {}",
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

/// A `POST` of [`BODY`] to `target` on `host` with `header` (the agent's
/// credential header, carrying the placeholder).
fn post_with(host: &str, target: &str, header: &str) -> String {
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\n{header}\r\n\
         content-length: {}\r\n\r\n{BODY}",
        BODY.len()
    )
}

/// The credential headers a recorded request carried.
fn credentials_of(seen: &ObservedRequest) -> Vec<(&'static str, Vec<String>)> {
    ["authorization", "x-api-key", "x-goog-api-key"]
        .into_iter()
        .map(|name| (name, seen.header_values(name)))
        .filter(|(_, values)| !values.is_empty())
        .collect()
}

/// Decision Q53: each Goose provider key is presented on its own host, in
/// the header that provider takes, in place of the placeholder; the capture
/// session tells the device which provider (and recorded model) to run; the
/// key is never presented on another provider's host, and OpenRouter's
/// key-management API is refused without forwarding anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn goose_keys_are_presented_on_their_providers_host_only() {
    let mut log = TestLog::new("goose_keys_are_presented_on_their_providers_host_only");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::bare(work.path());
    let cases = [
        (
            "openai",
            "api.openai.com",
            "/v1/chat/completions",
            "authorization",
            "Bearer ",
        ),
        (
            "anthropic",
            "api.anthropic.com",
            "/v1/messages",
            "x-api-key",
            "",
        ),
        (
            "google",
            "generativelanguage.googleapis.com",
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent",
            "x-goog-api-key",
            "",
        ),
        (
            "xai",
            "api.x.ai",
            "/v1/chat/completions",
            "authorization",
            "Bearer ",
        ),
        (
            "openrouter",
            "openrouter.ai",
            "/api/v1/chat/completions",
            "authorization",
            "Bearer ",
        ),
    ];
    for (name, host, ..) in cases {
        setup.routes.push(provider.route_arg_for(host));
        let key_env = ah_credentials::endpoint_keys::GooseProvider::from_id(name)
            .expect("served provider")
            .key_env();
        setup
            .add_account(
                ah_credentials::AgentSoftware::Goose,
                &format!("goose-{name}"),
                serde_json::json!({
                    "GOOSE_PROVIDER": name,
                    key_env: format!("fake-goose-{name}-key"),
                    "GOOSE_MODEL": "sim-model",
                }),
            )
            .await;
    }
    setup.upstream_ca = Some(provider.ca_path.clone());
    let proxy = setup.start(&mut log, "goose").await;
    let ca_pem = setup.ca_pem();

    for (name, host, target, header, scheme) in cases {
        let (issued, auth) =
            open(&proxy, &ca_pem, &mut log, "goose", &format!("goose-{name}")).await;
        log.check(
            issued["placeholder"]
                == serde_json::json!({ "shape": "goose-key", "provider": name, "model": "sim-model" }),
            format!("{name}: the session describes the provider and model: {issued}"),
        );
        let placeholder_header = format!("{header}: {scheme}{PLACEHOLDER}");
        let response = tunnel(
            &proxy,
            &ca_pem,
            host,
            &auth,
            &post_with(host, target, &placeholder_header),
        )
        .await;
        log.check(
            response.status == 200,
            format!("{name}: {target} served ({})", response.status),
        );
        let seen = provider.next_request(&mut log).await;
        let presented = credentials_of(&seen);
        let key = format!("fake-goose-{name}-key");
        log.check(
            presented
                .iter()
                .any(|(name, values)| *name == header && values == &vec![format!("{scheme}{key}")])
                && presented
                    .iter()
                    .all(|(_, values)| values.iter().all(|value| value.contains(&key))),
            format!(
                "{name}: only the provider's key, in {header} ({:?})",
                presented.iter().map(|(name, _)| *name).collect::<Vec<_>>()
            ),
        );
        // Never on another provider's host.
        let other = if host == "api.openai.com" {
            "api.anthropic.com"
        } else {
            "api.openai.com"
        };
        let (status, head, _) =
            connect_tunnel(proxy.addr(), &ca_pem, &format!("{other}:443"), Some(&auth)).await;
        log.check(
            status != 200,
            format!("{name}: the key is never presented to {other}: {head:?}"),
        );
    }

    // Decision Q42: OpenRouter's key-management API is refused, nothing is
    // forwarded.
    let (_, auth) = open(&proxy, &ca_pem, &mut log, "goose", "goose-openrouter").await;
    let response = tunnel(
        &proxy,
        &ca_pem,
        "openrouter.ai",
        &auth,
        &post_with(
            "openrouter.ai",
            "/api/v1/keys",
            &format!("authorization: Bearer {PLACEHOLDER}"),
        ),
    )
    .await;
    log.check(
        response.status == 403 && error_code(&response) == "remote_proxy_path_refused",
        format!("OpenRouter's key API is refused: {}", response.status),
    );
    log.check(
        provider.drain().is_empty(),
        "nothing else reached the recording provider",
    );
    let output = proxy.output();
    for (name, ..) in cases {
        log.check(
            !output.contains(&format!("fake-goose-{name}-key")),
            format!("the proxy log holds no {name} key"),
        );
    }
}

/// Decision Q54: a Qwen Code key is presented on its endpoint's host only
/// (`Authorization: Bearer`), the capture session names the endpoint for the
/// device, the key never reaches another DashScope region or OpenAI, and an
/// account of an endpoint the proxy does not serve is refused before any
/// session is issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qwen_keys_are_presented_on_their_endpoint_only() {
    let mut log = TestLog::new("qwen_keys_are_presented_on_their_endpoint_only");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::bare(work.path());
    for host in [
        "dashscope-intl.aliyuncs.com",
        "dashscope.aliyuncs.com",
        "coding.dashscope.aliyuncs.com",
        "api.openai.com",
    ] {
        setup.routes.push(provider.route_arg_for(host));
    }
    setup.upstream_ca = Some(provider.ca_path.clone());
    for (name, base_url) in [
        (
            "qwen-intl",
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        ),
        ("qwen-coding", "https://coding.dashscope.aliyuncs.com/v1"),
        ("qwen-elsewhere", "https://example.com/v1"),
    ] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Qwen,
                name,
                serde_json::json!({
                    "OPENAI_API_KEY": format!("fake-{name}-key"),
                    "OPENAI_BASE_URL": base_url,
                }),
            )
            .await;
    }
    let proxy = setup.start(&mut log, "qwen").await;
    let ca_pem = setup.ca_pem();

    for (name, host, target, base_url) in [
        (
            "qwen-intl",
            "dashscope-intl.aliyuncs.com",
            "/compatible-mode/v1/chat/completions",
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        ),
        (
            "qwen-coding",
            "coding.dashscope.aliyuncs.com",
            "/v1/chat/completions",
            "https://coding.dashscope.aliyuncs.com/v1",
        ),
    ] {
        let (issued, auth) = open(&proxy, &ca_pem, &mut log, "qwen", name).await;
        log.check(
            issued["placeholder"]
                == serde_json::json!({ "shape": "qwen-key", "base_url": base_url }),
            format!("{name}: the session names the endpoint: {issued}"),
        );
        let response = tunnel(
            &proxy,
            &ca_pem,
            host,
            &auth,
            &post_with(
                host,
                target,
                &format!("authorization: Bearer {PLACEHOLDER}"),
            ),
        )
        .await;
        let seen = provider.next_request(&mut log).await;
        log.check(
            response.status == 200
                && seen.header_values("authorization") == vec![format!("Bearer fake-{name}-key")],
            format!(
                "{name}: the key is presented on {host} ({})",
                response.status
            ),
        );
        for other in ["dashscope.aliyuncs.com", "api.openai.com"] {
            let (status, head, _) =
                connect_tunnel(proxy.addr(), &ca_pem, &format!("{other}:443"), Some(&auth)).await;
            log.check(
                status != 200,
                format!("{name}: never presented to {other}: {head:?}"),
            );
        }
    }
    // The other endpoint's path is refused on the Coding Plan host.
    let (_, auth) = open(&proxy, &ca_pem, &mut log, "qwen", "qwen-coding").await;
    let response = tunnel(
        &proxy,
        &ca_pem,
        "coding.dashscope.aliyuncs.com",
        &auth,
        &post_with(
            "coding.dashscope.aliyuncs.com",
            "/api/v1/files",
            &format!("authorization: Bearer {PLACEHOLDER}"),
        ),
    )
    .await;
    log.check(
        response.status == 403 && error_code(&response) == "remote_proxy_path_refused",
        format!("DashScope's native API is refused: {}", response.status),
    );

    let refused = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "ses-x", "agent": "qwen", "account": "qwen-elsewhere" }),
    )
    .await;
    log.check(
        refused.status != 201 && error_code(&refused) == "remote_proxy_unsupported_credential",
        format!(
            "an unserved endpoint's key is refused: {} {}",
            refused.status,
            refused.body_text()
        ),
    );
    log.check(
        provider.drain().is_empty(),
        "nothing else reached the recording provider",
    );
    let output = proxy.output();
    for name in ["qwen-intl", "qwen-coding", "qwen-elsewhere"] {
        log.check(
            !output.contains(&format!("fake-{name}-key")),
            format!("the proxy log holds no {name} key"),
        );
    }
}

/// Decision Q55: a Copilot account's GitHub token replaces Copilot's
/// `openshell:resolve:env:` placeholder on `api.githubcopilot.com`
/// (chat completions, the auto-model session); the GitHub MCP server and
/// Copilot's remote agent sessions are refused without forwarding; the
/// token is never presented elsewhere; a classic token is not served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copilot_tokens_replace_the_placeholder_on_copilots_api_only() {
    let mut log = TestLog::new("copilot_tokens_replace_the_placeholder_on_copilots_api_only");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::bare(work.path());
    setup.routes.push(provider.route_arg_for("api.githubcopilot.com"));
    setup.upstream_ca = Some(provider.ca_path.clone());
    let token = format!("{}{}", "gho_", "FakeCopilotToken0".repeat(2));
    let classic = format!("{}{}", "ghp_", "FakeClassicToken0".repeat(2));
    setup
        .add_account(
            ah_credentials::AgentSoftware::Copilot,
            "copilot-main",
            ah_credentials::copilot_login::token_payload(&token),
        )
        .await;
    setup
        .add_account(
            ah_credentials::AgentSoftware::Copilot,
            "copilot-classic",
            serde_json::json!({ "COPILOT_GITHUB_TOKEN": classic }),
        )
        .await;
    let proxy = setup.start(&mut log, "copilot").await;
    let ca_pem = setup.ca_pem();

    let (issued, auth) = open(&proxy, &ca_pem, &mut log, "copilot", "copilot-main").await;
    log.check(
        issued["placeholder"] == serde_json::json!({ "shape": "copilot" }),
        format!("the session describes the Copilot placeholder: {issued}"),
    );
    let placeholder = format!(
        "authorization: Bearer {}",
        ah_credentials::copilot_login::PLACEHOLDER_TOKEN
    );
    for target in ["/chat/completions", "/models/session", "/responses"] {
        let response = tunnel(
            &proxy,
            &ca_pem,
            "api.githubcopilot.com",
            &auth,
            &post_with("api.githubcopilot.com", target, &placeholder),
        )
        .await;
        let seen = provider.next_request(&mut log).await;
        log.check(
            response.status == 200
                && seen.header_values("authorization") == vec![format!("Bearer {token}")],
            format!(
                "{target}: the token replaces the placeholder ({})",
                response.status
            ),
        );
    }
    for target in ["/mcp", "/mcp/readonly", "/agents/sessions"] {
        let response = tunnel(
            &proxy,
            &ca_pem,
            "api.githubcopilot.com",
            &auth,
            &post_with("api.githubcopilot.com", target, &placeholder),
        )
        .await;
        log.check(
            response.status == 403 && error_code(&response) == "remote_proxy_path_refused",
            format!("{target} is refused ({})", response.status),
        );
    }
    for other in ["api.openai.com", "api.anthropic.com"] {
        let (status, head, _) =
            connect_tunnel(proxy.addr(), &ca_pem, &format!("{other}:443"), Some(&auth)).await;
        log.check(
            status != 200,
            format!("the token is never presented to {other}: {head:?}"),
        );
    }
    let refused = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "ses-c", "agent": "copilot", "account": "copilot-classic" }),
    )
    .await;
    log.check(
        refused.status != 201 && error_code(&refused) == "remote_proxy_unsupported_credential",
        format!("a classic token is not served: {}", refused.status),
    );
    log.check(
        provider.drain().is_empty(),
        "nothing else reached the recording provider",
    );
    let output = proxy.output();
    log.check(
        !output.contains(&token) && !output.contains(&classic),
        "the proxy log holds no token",
    );
}

/// G1 for the G9 agents: an unnamed Goose session is given one of the Goose
/// accounts by the proxy's selection (decisions Q33-Q37), and a Goose session
/// never gets another agent's account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unnamed_goose_sessions_are_given_goose_accounts() {
    let mut log = TestLog::new("unnamed_goose_sessions_are_given_goose_accounts");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    for name in ["goose-a", "goose-b"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Goose,
                name,
                serde_json::json!({ "GOOSE_PROVIDER": "openai", "OPENAI_API_KEY": format!("fake-{name}") }),
            )
            .await;
    }
    let proxy = setup.start(&mut log, "goose-selection").await;
    let ca_pem = setup.ca_pem();
    let mut bound = std::collections::BTreeSet::new();
    for session in 0..4 {
        let response = open_capture_session(
            proxy.addr(),
            &ca_pem,
            VALID_TOKEN,
            &serde_json::json!({ "ah_session_id": format!("ses-goose-{session}"), "agent": "goose" }),
        )
        .await;
        let issued: serde_json::Value =
            serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
        log.check(
            response.status == 201,
            format!(
                "unnamed goose session {session}: {} {issued}",
                response.status
            ),
        );
        bound.insert(issued["account"].as_str().unwrap_or_default().to_string());
    }
    log.check(
        bound.iter().all(|account| account.starts_with("goose-")),
        format!("only Goose accounts serve Goose sessions: {bound:?}"),
    );
    log.check(
        bound.len() == 2,
        format!("the sessions are spread over both Goose accounts: {bound:?}"),
    );
}

/// The vault device id of the simulated proxy host (held logins).
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

/// Store `login` as `agent` account `name`, held by this host
/// ([`THIS_DEVICE`]).
async fn add_held(
    setup: &ProxySetup,
    agent: ah_credentials::AgentSoftware,
    name: &str,
    login: serde_json::Value,
) {
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        serde_json::json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");
    setup.add_account(agent, name, login).await;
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
    entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
}

/// A form-encoded `POST` of `body` to `target` on `host`.
fn form_post(host: &str, target: &str, body: &str) -> String {
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/x-www-form-urlencoded\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Whether `body` is the proxy's placeholder refresh answer.
fn is_placeholder_answer(body: &[u8]) -> bool {
    let answer: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    answer["refresh_token"] == PLACEHOLDER
        && ah_credentials::held_placeholder::is_placeholder_token(
            answer["access_token"].as_str().unwrap_or_default(),
        )
}

/// Decision Q57: a held ChatGPT login and a held grok login serve Goose
/// sessions (Goose's `chatgpt_codex` and `xai_oauth` providers sign in with
/// the Codex and grok CLIs' clients): each Goose capture session carries the
/// login's placeholder descriptor, Goose's model requests on `chatgpt.com`
/// and `api.x.ai` are served with the held access token, and Goose's own
/// form-encoded refresh of its placeholder (`auth.openai.com/oauth/token`,
/// `auth.x.ai/oauth2/token`) is answered by the proxy and never reaches the
/// provider. A Goose key account is still served beside them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_chatgpt_and_grok_logins_serve_goose_sessions() {
    let mut log = TestLog::new("held_chatgpt_and_grok_logins_serve_goose_sessions");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), std::time::Duration::from_secs(600)).await;
    let mut setup = ProxySetup::bare(work.path());
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    add_held(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "held-chatgpt",
        sim.new_login(Style::Codex).codex_auth_json(),
    )
    .await;
    add_held(
        &setup,
        ah_credentials::AgentSoftware::Grok,
        "held-supergrok",
        sim.new_login(Style::Grok).grok_auth_json(),
    )
    .await;
    let proxy = setup.start(&mut log, "goose-held").await;
    let ca_pem = setup.ca_pem();

    // ChatGPT: Goose's chatgpt_codex provider.
    let (issued, auth) = open(&proxy, &ca_pem, &mut log, "goose", "held-chatgpt").await;
    log.check(
        issued["placeholder"]["shape"] == "codex-chatgpt",
        format!("the Goose session carries the codex-chatgpt descriptor: {issued}"),
    );
    let body = r#"{"model":"gpt-5.5","input":"hi","stream":true}"#;
    let model = format!(
        "POST /backend-api/codex/responses HTTP/1.1\r\nHost: chatgpt.com\r\n\
         content-type: application/json\r\nauthorization: Bearer {PLACEHOLDER}\r\n\
         chatgpt-account-id: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let served = tunnel(&proxy, &ca_pem, "chatgpt.com", &auth, &model).await;
    log.check(
        served.status == 200
            && sim.inferences().last().is_some_and(|record| {
                record.generation.is_some()
                    && record.chatgpt_account_id.as_deref()
                        == Some(rotating_provider::CHATGPT_ACCOUNT_ID)
            }),
        format!(
            "Goose's request on chatgpt.com is served with the held token ({})",
            served.status
        ),
    );
    // Goose 1.50.1's refresh: form-encoded, Codex's client id.
    let refreshed = tunnel(
        &proxy,
        &ca_pem,
        "auth.openai.com",
        &auth,
        &form_post(
            "auth.openai.com",
            "/oauth/token",
            &format!(
                "grant_type=refresh_token&refresh_token={PLACEHOLDER}&client_id={}",
                rotating_provider::CODEX_CLIENT_ID
            ),
        ),
    )
    .await;
    log.check(
        refreshed.status == 200 && is_placeholder_answer(&refreshed.body),
        format!(
            "Goose's ChatGPT placeholder refresh is answered ({} {})",
            refreshed.status,
            refreshed.body_text()
        ),
    );

    // SuperGrok: Goose's xai_oauth provider, OpenAI-compatible on api.x.ai.
    let (issued, auth) = open(&proxy, &ca_pem, &mut log, "goose", "held-supergrok").await;
    log.check(
        issued["placeholder"]["shape"] == "grok-oidc",
        format!("the Goose session carries the grok-oidc descriptor: {issued}"),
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
            "Goose's request on api.x.ai is served with the held token ({})",
            served.status
        ),
    );
    let refreshed = tunnel(
        &proxy,
        &ca_pem,
        "auth.x.ai",
        &auth,
        &form_post(
            "auth.x.ai",
            "/oauth2/token",
            &format!(
                "grant_type=refresh_token&refresh_token={PLACEHOLDER}&client_id={}",
                rotating_provider::GROK_CLIENT_ID
            ),
        ),
    )
    .await;
    log.check(
        refreshed.status == 200 && is_placeholder_answer(&refreshed.body),
        format!(
            "Goose's xAI placeholder refresh is answered ({} {})",
            refreshed.status,
            refreshed.body_text()
        ),
    );
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "the placeholder never reached a simulated token endpoint",
    );
    let output = proxy.output();
    log.check(
        !sim.issued_tokens().iter().any(|token| output.contains(token.as_str())),
        "the proxy log holds no issued token",
    );
}
