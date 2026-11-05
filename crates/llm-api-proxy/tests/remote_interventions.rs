// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's `[credentials.interventions]` flags
//! (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration flags
//! (ACS-M2), ACS-AREQ1, decisions Q3-Q5).
//!
//! - `substitution = "recorded"`: a request whose agent version records no
//!   source study or blessing is refused before anything is sent, and the
//!   default (`unrestricted`) serves it as before (review rows 1, 7, 8).
//! - `borrowed-logins = false`: an OpenCode session is not served by a held
//!   Codex ChatGPT login (decision Q39; review row 3), which it is by
//!   default.
//! - `answer-auth = false`: a held login, whose refreshes the proxy answers
//!   for the agent, is not served (review rows 4, 5).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process, as `remote_account_selection.rs` and `remote_opencode.rs` do.
//!
//! # Mocks
//!
//! - **Simulated provider** (`support/remote_proxy.rs`, `ProviderSim`) for
//!   `api.anthropic.com`: records every request, so a refusal is checked to
//!   have sent nothing. Justification: no test may present a key to a real
//!   provider.
//! - **Rotating provider simulator** (`support/rotating_provider.rs`) for
//!   the held ChatGPT login's token endpoint and `chatgpt.com`.
//!   Justification: as in `remote_opencode.rs`.
//!
//! Every token, key and account here is a fake test value.

#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use rotating_provider::*;
use support::*;

const REQUEST_BODY: &str = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
const PLACEHOLDER: &str = "ah-proxy-managed";
const API_KEY: &str = "sk-ant-api03-fake-alpha-account-key";
/// The vault device id of the simulated proxy host.
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

/// A capture-session answer: its status and JSON body.
struct Opened {
    status: u16,
    json: serde_json::Value,
}

impl Opened {
    fn auth(&self) -> String {
        basic(
            self.json["capture_session_id"].as_str().expect("capture_session_id"),
            VALID_TOKEN,
        )
    }
}

async fn open(proxy: &ProxyProcess, ca_pem: &str, body: serde_json::Value) -> Opened {
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &body).await;
    Opened {
        status: response.status,
        json: serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null),
    }
}

/// A base-URL Claude request through `auth`'s capture session.
async fn call(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    let request = format!(
        "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// A proxy with one Claude API-key account and `config_extra`.
async fn api_key_setup(work: &Path, provider: &ProviderSim, config_extra: &str) -> ProxySetup {
    let mut setup = ProxySetup::bare(work).with_provider(provider);
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            "alpha",
            serde_json::json!({ "ANTHROPIC_API_KEY": API_KEY }),
        )
        .await;
    setup.set_config_extra(config_extra);
    setup
}

/// `substitution = "recorded"`: the session has no credential shim, so its
/// agent version is unknown and records no intervention. Its request is
/// refused with `remote_proxy_intervention_not_recorded` and reaches no
/// provider; the same request without the flag is served with the
/// account's key.
#[tokio::test]
async fn recorded_substitution_refuses_a_session_whose_version_records_no_intervention() {
    let mut log = TestLog::new(
        "recorded_substitution_refuses_a_session_whose_version_records_no_intervention",
    );
    for (label, extra, served) in [
        ("default", "", true),
        (
            "recorded",
            "[credentials.interventions]\nsubstitution = \"recorded\"\n",
            false,
        ),
    ] {
        let work = tempfile::tempdir().expect("tempdir");
        let mut provider = ProviderSim::start(work.path()).await;
        let setup = api_key_setup(work.path(), &provider, extra).await;
        let proxy = setup.start(&mut log, label).await;
        let ca_pem = setup.ca_pem();

        let opened = open(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("s-{label}"), "agent": "claude" }),
        )
        .await;
        log.check(
            opened.status == 201,
            &format!("{label}: the session is issued"),
        );
        let answer = call(&proxy, &ca_pem, &opened.auth()).await;
        let body: serde_json::Value = serde_json::from_slice(&answer.body).unwrap_or_default();
        log.line(format!("{label}: {} {}", answer.status, answer.body_text()));
        let sent = provider.drain();
        if served {
            log.check(answer.status == 200, "default: the request is served");
            log.check(
                sent.len() == 1 && sent[0].header_values("x-api-key").concat() == API_KEY,
                "default: the provider received the account's key",
            );
        } else {
            log.check(
                answer.status == 403,
                "recorded: the request is refused with 403",
            );
            log.check(
                body["error"] == "remote_proxy_intervention_not_recorded",
                "recorded: the refusal names the missing intervention record",
            );
            log.check(sent.is_empty(), "recorded: nothing reached the provider");
        }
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

/// A proxy holding one Codex ChatGPT login `chatgpt`, routed to `sim`, with
/// `config_extra`.
async fn held_setup(work: &Path, sim: &RotatingProviderSim, config_extra: &str) -> ProxySetup {
    let mut setup = ProxySetup::new(work).await;
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    mark_this_device(&setup);
    setup
        .add_account(
            ah_credentials::AgentSoftware::Codex,
            "chatgpt",
            sim.new_login(Style::Codex).codex_auth_json(),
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
        .find(|account| account.name == "chatgpt")
        .expect("entry");
    entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    setup.set_config_extra(config_extra);
    setup
}

/// `borrowed-logins = false`: an OpenCode session naming the held Codex
/// login is refused (`remote_proxy_borrowed_login_disabled`), while a Codex
/// session is still served by it. By default the OpenCode session is issued on it (decision Q39).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn borrowed_logins_off_keeps_opencode_off_a_held_codex_login() {
    let mut log = TestLog::new("borrowed_logins_off_keeps_opencode_off_a_held_codex_login");
    for (label, extra, borrowed) in [
        ("default", "", true),
        (
            "off",
            "[credentials.interventions]\nborrowed-logins = false\n",
            false,
        ),
    ] {
        let work = tempfile::tempdir().expect("tempdir");
        let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
        let setup = held_setup(work.path(), &sim, extra).await;
        let proxy = setup.start(&mut log, label).await;
        let ca_pem = setup.ca_pem();

        let opencode = open(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("oc-{label}"), "agent": "opencode", "account": "chatgpt" }),
        )
        .await;
        log.line(format!(
            "{label}: opencode {} {}",
            opencode.status, opencode.json
        ));
        if borrowed {
            log.check(
                opencode.status == 201,
                "default: OpenCode is served by the held login",
            );
        } else {
            log.check(
                opencode.status == 403,
                "off: the OpenCode session is refused",
            );
            log.check(
                opencode.json["error"] == "remote_proxy_borrowed_login_disabled",
                "off: the refusal names the borrowed login",
            );
        }
        let codex = open(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("cx-{label}"), "agent": "codex", "account": "chatgpt" }),
        )
        .await;
        log.check(
            codex.status == 201,
            &format!("{label}: Codex is served by its own login"),
        );
    }
}

/// `answer-auth = false`: a Codex session naming the held login, whose
/// refreshes the proxy would answer for the agent, is refused with
/// `remote_proxy_auth_answers_disabled`; by default it is issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answer_auth_off_serves_no_held_login() {
    let mut log = TestLog::new("answer_auth_off_serves_no_held_login");
    for (label, extra, served) in [
        ("default", "", true),
        (
            "off",
            "[credentials.interventions]\nanswer-auth = false\n",
            false,
        ),
    ] {
        let work = tempfile::tempdir().expect("tempdir");
        let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
        let setup = held_setup(work.path(), &sim, extra).await;
        let proxy = setup.start(&mut log, label).await;
        let ca_pem = setup.ca_pem();

        let codex = open(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("cx-{label}"), "agent": "codex", "account": "chatgpt" }),
        )
        .await;
        log.line(format!("{label}: codex {} {}", codex.status, codex.json));
        if served {
            log.check(codex.status == 201, "default: the held login serves Codex");
        } else {
            log.check(codex.status == 403, "off: the session is refused with 403");
            log.check(
                codex.json["error"] == "remote_proxy_auth_answers_disabled",
                "off: the refusal names the disabled auth answers",
            );
        }
    }
}

/// One `GET` of OpenCode's routing discovery on the Codex backend, with the
/// placeholder credential, as a stream of the open HTTP/2 connection
/// `client`; status and body.
async fn accounts_check(client: &mut h2::client::SendRequest<bytes::Bytes>) -> (u16, String) {
    let request = http::Request::builder()
        .method("GET")
        .uri("https://chatgpt.com/backend-api/wham/accounts/check")
        .header("authorization", format!("Bearer {PLACEHOLDER}"))
        .header("chatgpt-account-id", PLACEHOLDER)
        .header("originator", "opencode")
        .body(())
        .expect("h2 request");
    let ready = tokio::time::timeout(STEP_TIMEOUT, client.clone().ready())
        .await
        .expect("h2 ready timed out")
        .expect("h2 ready");
    *client = ready;
    let (response, _) = client.send_request(request, true).expect("send h2 request");
    let response = tokio::time::timeout(STEP_TIMEOUT, response)
        .await
        .expect("h2 response timed out")
        .expect("h2 response");
    let status = response.status().as_u16();
    let mut body = response.into_body();
    let mut text = Vec::new();
    while let Some(chunk) = tokio::time::timeout(STEP_TIMEOUT, body.data())
        .await
        .expect("h2 body timed out")
    {
        let chunk = chunk.expect("h2 body chunk");
        let _ = body.flow_control().release_capacity(chunk.len());
        text.extend_from_slice(&chunk);
    }
    (status, String::from_utf8_lossy(&text).into_owned())
}

/// The flags apply to tunnels that are already open: an OpenCode session
/// served by the held Codex login over one HTTP/2 tunnel (two streams on one
/// connection, so the credential the tunnel cached is the one re-checked)
/// gets its next request refused with `remote_proxy_borrowed_login_disabled`
/// once the proxy host's configuration turns `borrowed-logins` off, without
/// a restart or a new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_borrowed_logins_off_applies_to_an_open_tunnel() {
    let mut log = TestLog::new("turning_borrowed_logins_off_applies_to_an_open_tunnel");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let setup = held_setup(work.path(), &sim, "").await;
    let proxy = setup.start(&mut log, "open-tunnel").await;
    let ca_pem = setup.ca_pem();

    let opencode = open(
        &proxy,
        &ca_pem,
        serde_json::json!({ "ah_session_id": "oc-open", "agent": "opencode", "account": "chatgpt" }),
    )
    .await;
    log.check(
        opencode.status == 201,
        "OpenCode is served by the held login",
    );
    let mut client = h2_tunnel(&proxy, &ca_pem, "chatgpt.com", &opencode.auth()).await;
    let (status, body) = accounts_check(&mut client).await;
    log.line(format!("before: {status} {body}"));
    log.check(status == 200, "before the edit the request is served");

    let mut config = std::fs::read_to_string(&setup.credentials_config).expect("config");
    config.push_str("\n[credentials.interventions]\nborrowed-logins = false\n");
    std::fs::write(&setup.credentials_config, config).expect("rewrite the config");

    let (status, body) = accounts_check(&mut client).await;
    log.line(format!("after: {status} {body}"));
    let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    log.check(
        status == 403,
        "after the edit the same connection's request is refused",
    );
    log.check(
        body["error"] == "remote_proxy_borrowed_login_disabled",
        "the refusal names the borrowed login",
    );
}
