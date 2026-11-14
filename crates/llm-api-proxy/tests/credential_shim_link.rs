// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! The credential shim's link between the device relay and the remote proxy
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Components,
//! § Remote mode and § Verification 1, 3 and 4; ACS-AREQ1).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a
//! separate process on a `127.0.0.1` port with a real temporary
//! `ah-credentials` registry holding two ChatGPT logins this host holds
//! (`remote_goose_qwen_copilot.rs` does the same for one). The device side
//! is the real device relay ([`DeviceRelay`]) with the real shim
//! ([`ShimLink::serve`], [`NativeLoginWriter`]) writing a Goose login store
//! in a temporary `GOOSE_PATH_ROOT`; the agent's model requests are sent as
//! Goose sends them (its `chatgpt_codex` provider: the placeholder bearer and
//! `ChatGPT-Account-Id` of its `tokens.json`) through `CONNECT` tunnels with
//! the capture session's credentials.
//!
//! - A session switched off a limited account gets its new account's
//!   placeholder written into the agent's login file through the link, the
//!   pending request is answered with the agent's retryable `503`, the next
//!   request carrying the new account id is recorded as adopted, and the
//!   shim is detached once its link ends. No token the provider issued is
//!   ever written on the device.
//! - An order the shim refuses (another session's key, another session) is
//!   substituted and changes no file.
//! - A link without the session's credentials, for another agent or for an
//!   agent version substituted anyway, is refused and attaches nothing.
//! - A guest relay has no shim link, and nothing a guest sends it reaches
//!   the proxy's shim path.
//!
//! # Mocks
//!
//! - **Rotating provider** (`support/rotating_provider.rs`): ChatGPT's
//!   backend for the held logins, answering a model request of a limited
//!   login family with OpenAI's `usage_limit_reached`. Justification: a
//!   test must never present a token to a real provider, and a real one
//!   cannot be made to hit a usage limit on demand.
//! - **Goose's requests** are written by the test, in the shape Goose
//!   1.50.1's `chatgpt_codex` provider sends (`specs/3rd-Party-Agents/Goose.md`),
//!   from the login file the shim writes. Justification: Goose is not
//!   installed on the test hosts, and what is under test is the file the
//!   shim writes and the proxy's answers, not Goose's HTTP client.
//!
//! Every token here is a fake test value.

#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/shim_host.rs"]
mod shim_host;
#[path = "support/remote_proxy.rs"]
mod support;

use ah_credentials::switch_shim::{NativeLoginWriter, ShimKey, serve_shim_channel};
use llm_api_proxy::remote::relay::{DeviceRelay, GuestAccessKey, ShimLink, ShimLinkError};
use llm_api_proxy::remote::shim_link::ShimAttachRequest;
use shim_host::*;
use support::*;

/// Verification 1 and 4 for M1 in remote mode, through the relay's shim
/// link: the session's limited account is switched, the shim writes the new
/// account's placeholder into Goose's login store (keeping its mode), the
/// pending request is answered with the retryable `503` and no
/// `Retry-After`, the next request carries the new account id and is
/// recorded as adopted, and the link's end detaches the shim. The device's
/// login store never holds a token the provider issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_switch_reaches_the_agent_through_the_relays_shim_link_and_is_adopted() {
    let mut log = TestLog::new("a_switch_reaches_the_agent_through_the_relays_shim_link");
    let host = Host::start(&mut log, "shim-m1").await;
    let (session, account, descriptor) = host.open_goose(&mut log, VALID_TOKEN, "ses-m1").await;
    let other = ACCOUNTS
        .iter()
        .map(|(name, _)| *name)
        .find(|name| *name != account)
        .expect("the other account");
    let root = goose_root(&descriptor);
    log.check(
        read_tokens(root.path())["account_id"] == account_id_of(&account),
        "the launch's login store names the session's account",
    );
    #[cfg(unix)]
    let mode_before = {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            tokens_path(root.path()),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("chmod");
        0o600
    };

    let relay = host.relay(&session, VALID_TOKEN).await;
    let link = relay.credential_shim_link().expect("a device relay has a shim link");
    let shim = tokio::spawn(link.serve(launch(root.path()), ShimKey::generate()));
    host.wait_for_event(&mut log, &session, "shim_attached").await;

    // The session's account hits its usage limit (an hour away).
    host.sim.limit_family(host.families[&account], 3600);
    let answered = host.goose_request(&session, root.path()).await;
    log.line(format!(
        "the faulted request: {}\n{}",
        answered.head,
        answered.body_text()
    ));
    log.check(
        answered.status == 503,
        format!(
            "M1 answers the pending request with 503: {}",
            answered.status
        ),
    );
    log.check(
        !answered.head.to_ascii_lowercase().contains("\nretry-after:"),
        "the retryable answer carries no Retry-After",
    );
    log.check(
        host.has_event(&session, "account_switched") && host.has_event(&session, "switch_ordered"),
        format!(
            "the session was switched and the shim ordered: {:?}",
            host.events(&session)
        ),
    );
    let tokens = read_tokens(root.path());
    log.check(
        tokens["account_id"] == account_id_of(other),
        format!(
            "the shim wrote the new account's login: {}",
            tokens["account_id"]
        ),
    );
    log.check(
        ah_credentials::held_placeholder::is_placeholder_token(
            tokens["access_token"].as_str().unwrap_or_default(),
        ),
        "the written login is a placeholder",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(tokens_path(root.path())).expect("meta").permissions().mode();
        log.check(
            mode & 0o777 == mode_before,
            format!("the file keeps its mode: {mode:o}"),
        );
    }
    let text = std::fs::read_to_string(tokens_path(root.path())).expect("tokens");
    assert_no_issued_token(&mut log, &host.sim, "the device's login store", &text);

    // The agent's retry, from the file it re-read.
    let retried = host.goose_request(&session, root.path()).await;
    log.check(
        retried.status == 200,
        format!("the retry on the new account is served: {}", retried.status),
    );
    host.wait_for_event(&mut log, &session, "switch_adopted").await;
    log.check(
        !host.has_event(&session, "switch_not_adopted"),
        "the switch was adopted",
    );
    let upstream = host.sim.inferences();
    log.line(format!("upstream model requests: {upstream:?}"));
    log.check(
        upstream.last().and_then(|record| record.chatgpt_account_id.as_deref())
            == Some(account_id_of(other)),
        "the provider saw the new account's id, as the agent sent it",
    );

    // The agent ends: its shim goes with it, and the proxy detaches it.
    shim.abort();
    let _ = shim.await;
    host.wait_for_event(&mut log, &session, "shim_detached").await;
    drop(relay);
    assert_no_issued_token(
        &mut log,
        &host.sim,
        "the proxy's output",
        &host.proxy.output(),
    );
}

/// Run a shim on `session`'s link whose writer is keyed for `writer_session`
/// with `writer_key`, while the link registered `link_key`; switch the
/// session; the order must be refused, substituted, and change no file.
async fn refused_order_is_substituted(run: &str, writer_session: Option<&str>, wrong_key: bool) {
    let mut log = TestLog::new(run);
    let host = Host::start(&mut log, run).await;
    let (session, account, descriptor) = host.open_goose(&mut log, VALID_TOKEN, run).await;
    let root = goose_root(&descriptor);
    let before = std::fs::read(tokens_path(root.path())).expect("tokens");
    let relay = host.relay(&session, VALID_TOKEN).await;
    let link: ShimLink = relay.credential_shim_link().expect("link");
    let link_key = ShimKey::generate();
    let writer_key = if wrong_key {
        ShimKey::generate()
    } else {
        link_key.clone()
    };
    let (stream, rest) = link
        .open(&launch(root.path()).attach_request(link_key))
        .await
        .expect("the link opens");
    log.check(rest.is_empty(), "nothing follows the 101 before an order");
    let shim_root = root.path().to_path_buf();
    let shim_session = writer_session.unwrap_or(&session).to_string();
    let shim = tokio::spawn(async move {
        let mut writer =
            NativeLoginWriter::new(&shim_root, shim_session, writer_key).expect("writer");
        let (reader, output) = tokio::io::split(stream);
        serve_shim_channel(reader, output, &mut writer).await
    });
    host.wait_for_event(&mut log, &session, "shim_attached").await;

    host.sim.limit_family(host.families[&account], 3600);
    let answered = host.goose_request(&session, root.path()).await;
    log.check(
        answered.status == 200,
        format!(
            "the refused order's request is substituted on the new account: {} {}",
            answered.status,
            answered.body_text()
        ),
    );
    let substituted = host
        .events(&session)
        .into_iter()
        .any(|event| event["event"] == "switch_substituted" && event["reason"] == "shim_failed");
    log.check(
        substituted,
        format!(
            "switch_substituted shim_failed is recorded: {:?}",
            host.events(&session)
        ),
    );
    log.check(
        !host.has_event(&session, "switch_ordered"),
        "no switch was ordered",
    );
    log.check(
        std::fs::read(tokens_path(root.path())).expect("tokens") == before,
        "the refused order changed no file",
    );
    let refusal = if wrong_key {
        "bad_key"
    } else {
        "wrong_session"
    };
    log.check(
        host.proxy.output().contains(refusal),
        format!("the proxy logs the shim's refusal ({refusal})"),
    );
    shim.abort();
}

/// Verification 3 over the link: an order carrying a key the shim was not
/// given is refused (`bad_key`), the request is served by substitution, and
/// no file changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_order_with_another_key_is_refused_and_substituted() {
    refused_order_is_substituted("shim-wrong-key", None, true).await;
}

/// Verification 3 over the link: an order for another session than the
/// shim's is refused (`wrong_session`), the request is served by
/// substitution, and no file changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_order_for_another_session_is_refused_and_substituted() {
    refused_order_is_substituted("shim-wrong-session", Some("cs-some-other-session"), false).await;
}

/// The link is authenticated per session like every proxied request, and
/// is refused (nothing attached) for: an unknown token (`401`), a capture
/// session of another device (`403`), another agent than the session's
/// (`400`), an agent version the strategy substitutes anyway (`409`), and a
/// request that does not upgrade to the shim protocol (`400`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_without_the_sessions_credentials_or_need_is_refused() {
    let mut log = TestLog::new("a_link_without_the_sessions_credentials_or_need_is_refused");
    let host = Host::start(&mut log, "shim-refusals").await;
    let (session, _, _) = host.open_goose(&mut log, VALID_TOKEN, "ses-refusals").await;
    let (foreign, _, _) = host.open_goose(&mut log, OTHER_TOKEN, "ses-foreign").await;
    let root = tempfile::tempdir().expect("root");
    let request = launch(root.path()).attach_request(ShimKey::generate());

    let refused = |result: Result<_, ShimLinkError>| match result {
        Ok(_) => None,
        Err(ShimLinkError::Refused { status, code }) => Some((status, code)),
        Err(other) => Some((0, other.to_string())),
    };

    let relay = host.relay(&session, UNKNOWN_TOKEN).await;
    let answer = refused(relay.credential_shim_link().expect("link").open(&request).await);
    log.check(
        answer.as_ref().is_some_and(|(status, _)| *status == 401),
        format!("an unknown token is refused with 401: {answer:?}"),
    );

    let relay = host.relay(&foreign, VALID_TOKEN).await;
    let answer = refused(relay.credential_shim_link().expect("link").open(&request).await);
    log.check(
        answer.as_ref().is_some_and(|(status, _)| *status == 403),
        format!("another device's session is refused with 403: {answer:?}"),
    );

    let relay = host.relay(&session, VALID_TOKEN).await;
    let link = relay.credential_shim_link().expect("link");
    let mut other_agent = request.clone();
    other_agent.agent = "opencode".to_string();
    let answer = refused(link.open(&other_agent).await);
    log.check(
        answer == Some((400, "remote_proxy_shim_agent_mismatch".to_string())),
        format!("another agent is refused: {answer:?}"),
    );
    let mut unmeasured = request.clone();
    unmeasured.version = "1.99.0".to_string();
    let answer = refused(link.open(&unmeasured).await);
    log.check(
        answer == Some((409, "remote_proxy_shim_not_needed".to_string())),
        format!("an unmeasured version needs no shim: {answer:?}"),
    );
    let mut garbled: ShimAttachRequest = request.clone();
    garbled.version = " ".to_string();
    let answer = refused(link.open(&garbled).await);
    log.check(
        answer == Some((400, "remote_proxy_shim_bad_request".to_string())),
        format!("a malformed attach request is refused: {answer:?}"),
    );
    // Without the Upgrade to the shim protocol.
    let plain = fetch(
        host.proxy.addr(),
        &host.ca_pem,
        &format!(
            "POST /.well-known/agent-harbor/credential-shim HTTP/1.1\r\nHost: localhost\r\n\
             Proxy-Authorization: {}\r\ncontent-type: application/json\r\ncontent-length: \
             {}\r\n\r\n{}",
            basic(&session, VALID_TOKEN),
            serde_json::to_string(&request).expect("json").len(),
            serde_json::to_string(&request).expect("json"),
        ),
    )
    .await;
    log.check(
        plain.status == 400 && error_code(&plain) == "remote_proxy_shim_upgrade_required",
        format!("a request without the Upgrade is refused: {}", plain.status),
    );

    for id in [&session, &foreign] {
        log.check(
            !host.has_event(id, "shim_attached"),
            "nothing was attached to either session",
        );
    }
    log.check(
        !host.proxy.output().contains("credential shim attached"),
        "the proxy attached no shim",
    );
}

/// G11 is not widened: a guest relay has no shim link, refuses a request
/// for the shim path (it serves `CONNECT` only), and a guest that tunnels
/// to the proxy itself reaches it without the device's credentials, so the
/// shim path refuses it. A request for the path inside a provider tunnel
/// goes to the provider's route, never to the shim channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_relay_cannot_reach_the_shim_channel() {
    let mut log = TestLog::new("a_guest_relay_cannot_reach_the_shim_channel");
    let host = Host::start(&mut log, "shim-guest").await;
    let (session, _, _) = host.open_goose(&mut log, VALID_TOKEN, "ses-guest").await;
    let key = GuestAccessKey::generate().expect("guest key");
    let relay = DeviceRelay::bind_for_guest(
        "127.0.0.1:0".parse().expect("listen"),
        host.target(&session, VALID_TOKEN),
        &[] as &[&str],
        key.clone(),
    )
    .await
    .expect("bind guest relay");
    log.check(
        relay.credential_shim_link().is_none(),
        "a guest relay has no credential shim link",
    );
    let relay_addr = relay.local_addr().expect("addr");
    let _running = relay.spawn().expect("spawn guest relay");
    let guest_auth = {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!(
                "{}:{}",
                llm_api_proxy::remote::relay::GUEST_PROXY_USER,
                key.expose()
            ))
        )
    };
    let attach = serde_json::to_string(
        &launch(Path::new("/nonexistent")).attach_request(ShimKey::generate()),
    )
    .expect("json");
    let shim_post = |auth: &str| {
        format!(
            "POST /.well-known/agent-harbor/credential-shim HTTP/1.1\r\nHost: localhost\r\n\
             Proxy-Authorization: {auth}\r\nConnection: Upgrade\r\n\
             Upgrade: agent-harbor-credential-shim/1\r\ncontent-type: application/json\r\n\
             content-length: {}\r\n\r\n{attach}",
            attach.len()
        )
    };

    // The guest asks its relay for the path directly.
    let mut direct = TcpStream::connect(relay_addr).await.expect("connect relay");
    let answer = exchange(&mut direct, shim_post(&guest_auth).as_bytes()).await;
    log.check(
        answer.status == 405,
        format!("the guest relay serves CONNECT only: {}", answer.status),
    );

    // The guest tunnels to the proxy's own address through its relay.
    let mut tunnel = TcpStream::connect(relay_addr).await.expect("connect relay");
    let target = format!("{PUBLIC_NAME}:{}", host.proxy.addr().port());
    tunnel
        .write_all(
            format!(
                "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: \
                 {guest_auth}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("CONNECT");
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, tunnel.read(&mut byte)).await.expect("head") {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    log.line(format!("the guest's CONNECT to the proxy: {head}"));
    if head.starts_with("HTTP/1.1 200") {
        let mut inner = tunnel_tls(tunnel, &host.ca_pem, PUBLIC_NAME).await.expect("TLS");
        // No device token: the guest never holds it.
        let answer = exchange(&mut inner, shim_post(&guest_auth).as_bytes()).await;
        log.check(
            answer.status == 401 || answer.status == 407,
            format!(
                "the proxy refuses the guest's unauthenticated link: {}",
                answer.status
            ),
        );
    }

    // A provider tunnel the relay forwards with the device's credentials:
    // the path inside it is a provider request, not the shim channel.
    let mut forwarded = TcpStream::connect(relay_addr).await.expect("connect relay");
    forwarded
        .write_all(
            format!(
                "CONNECT chatgpt.com:443 HTTP/1.1\r\nHost: chatgpt.com:443\r\n\
                 Proxy-Authorization: {guest_auth}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("CONNECT");
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, forwarded.read(&mut byte)).await.expect("head") {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    log.check(
        head.starts_with(b"HTTP/1.1 200"),
        "the guest's provider tunnel is forwarded",
    );
    let mut inner = tunnel_tls(forwarded, &host.ca_pem, "chatgpt.com").await.expect("TLS");
    let answer = exchange(&mut inner, shim_post("ignored").as_bytes()).await;
    log.check(
        answer.status != 101,
        format!(
            "inside a provider tunnel the path is no shim link: {}",
            answer.status
        ),
    );

    log.check(
        !host.has_event(&session, "shim_attached"),
        "nothing reached the session's shim channel",
    );
    log.check(
        !host.proxy.output().contains("credential shim attached"),
        "the proxy attached no shim",
    );
}
