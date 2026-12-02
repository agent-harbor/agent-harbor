// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `llm-api-proxy serve-remote`: the remote proxy's TLS-first listener, CA
//! lifecycle, published certificate, device-token authentication and routing
//! (`specs/Remote-LLM-Proxy.md`; milestone M1 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! Every test runs the real `llm-api-proxy` binary as a separate process on a
//! `127.0.0.1` port, with its own state directory, and talks to it over real
//! sockets with real TLS (rustls clients that trust only the proxy's CA).
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server (a throwaway CA and a
//!   `localhost` leaf, as in `tests/raw_tls_mitm.rs`) stands in for the
//!   provider; the proxy reaches it through `--route
//!   api.anthropic.com=https://localhost:<port>` and trusts its CA through
//!   `--upstream-ca-cert`. Justification: external determinism and no metered
//!   or credentialed calls to a real provider. It counts accepted TCP
//!   connections, which is how the tests prove that a refused request never
//!   caused an upstream connection.
//! - **Decoy listener.** A loopback TCP listener that is *not* in the route
//!   table stands in for an arbitrary non-provider host. Justification:
//!   blast-radius containment; it counts accepted connections so a refused
//!   `CONNECT` is proven not to have dialed it.
//!
//! - **None for the server** in `e2e_remote_proxy_reports_limit_headers_to_server`
//!   (Account Limits AL17): the real `ah-rest-server` runs in-process on a
//!   loopback port (`RestHarness`, its real database and REST authentication),
//!   and the proxy process reaches it only over HTTP, as it reaches a remote
//!   server. Its store is read through `ah_local_db` to assert what was
//!   stored.
//!
//! The device tokens are throwaway test values listed (as SHA-256 digests) in
//! a static token file; nothing here touches a real credential. Since M2 a
//! forwarded request must name a capture session, so the requests that reach
//! the provider open one first; the proxy host's registry is a temporary
//! `ah-credentials` registry holding fake keys (the injection itself is
//! verified in `tests/remote_injection.rs`). The fixtures live in
//! `tests/support/remote_proxy.rs`.

#[path = "support/remote_proxy.rs"]
mod support;

use llm_api_proxy::mitm::GeneratedCa;
use llm_api_proxy::remote::ca as remote_ca;
use support::*;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn serve_remote_generates_ca_once_with_0600_key_and_never_serves_key() {
    let mut log = TestLog::new("serve_remote_generates_ca_once");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    log.check(
        !setup.state_dir.exists(),
        "the state directory starts absent",
    );

    let first = setup.start(&mut log, "first").await;
    let ca_pem = setup.ca_pem();
    let key_pem = setup.key_pem();
    let ca_json = std::fs::read_to_string(setup.state_dir.join("ca.json")).expect("ca.json");

    // Vacuity guard: the key exists and is the certificate's key.
    let key = rcgen::KeyPair::from_pem(&key_pem).expect("ca-key.pem parses as a private key");
    log.check(
        key.public_key_der() == spki_of_cert(&ca_pem),
        "ca-key.pem is the private key of ca.pem",
    );
    #[cfg(unix)]
    {
        log.check(
            mode_of(&setup.state_dir.join("ca-key.pem")) == 0o600,
            "ca-key.pem is 0600",
        );
        log.check(
            mode_of(&setup.state_dir.join("ca.pem")) == 0o644,
            "ca.pem is 0644",
        );
    }

    // Collect every response body the listener gives, authenticated or not.
    let addr = first.addr();
    let valid = first.session_auth(&ca_pem).await;
    let mut bodies = Vec::new();
    let pem_response = fetch(
        addr,
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        pem_response.status == 200,
        "proxy-ca.pem is served without a token",
    );
    // Negative control: the scan reads real bodies (the certificate is there).
    log.check(
        pem_response.body_text() == ca_pem,
        "proxy-ca.pem body is exactly ca.pem",
    );
    bodies.push(("proxy-ca.pem", pem_response));
    let json_response = fetch(
        addr,
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.json", None),
    )
    .await;
    log.check(
        json_response.status == 200,
        "proxy-ca.json is served without a token",
    );
    bodies.push(("proxy-ca.json", json_response));
    for (path, auth) in [
        ("/", None),
        ("/ca-key.pem", None),
        ("/.well-known/agent-harbor/ca-key.pem", None),
        ("/", Some(valid.as_str())),
        ("/ca-key.pem", Some(valid.as_str())),
        ("/.well-known/agent-harbor/ca-key.pem", Some(valid.as_str())),
        (
            "/.well-known/agent-harbor/proxy-ca-key.pem",
            Some(valid.as_str()),
        ),
        ("/p/state/ca-key.pem", Some(valid.as_str())),
    ] {
        let response = fetch(addr, &ca_pem, &get(path, auth)).await;
        log.line(format!(
            "GET {path} auth={} -> {}",
            auth.is_some(),
            response.status
        ));
        log.check(response.status != 200, format!("GET {path} is not served"));
        bodies.push((path, response));
    }
    for (label, response) in &bodies {
        let text = format!("{}\r\n\r\n{}", response.head, response.body_text());
        assert_no_key_material(&mut log, label, &text, &key_pem);
    }

    // Restart: the CA is reused, not regenerated.
    let first_output = first.output();
    let first_sha = first.ca_sha256.clone();
    drop(first);
    let second = setup.start(&mut log, "second").await;
    log.check(
        second.ca_sha256 == first_sha,
        "the CA fingerprint survives a restart",
    );
    log.check(
        setup.ca_pem() == ca_pem,
        "ca.pem is unchanged after a restart",
    );
    log.check(
        setup.key_pem() == key_pem,
        "ca-key.pem is unchanged after a restart",
    );
    log.check(
        std::fs::read_to_string(setup.state_dir.join("ca.json")).expect("ca.json") == ca_json,
        "ca.json is unchanged after a restart",
    );
    let pem_again = fetch(
        second.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        pem_again.body_text() == ca_pem,
        "the restarted proxy serves the same CA",
    );

    // Logs of both runs hold no key material and no device token.
    let output = format!("{first_output}\n{}", second.output());
    log.check(
        output.contains(&first_sha),
        "the scanned logs are the proxy's real output",
    );
    assert_no_key_material(&mut log, "proxy logs", &output, &key_pem);
    log.check(
        !output.contains(VALID_TOKEN),
        "proxy logs hold no device token",
    );
}

#[tokio::test]
async fn serve_remote_ca_json_matches_served_pem() {
    let mut log = TestLog::new("serve_remote_ca_json_matches_served_pem");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let pem = fetch(
        proxy.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await
    .body_text();
    let json_response = fetch(
        proxy.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.json", None),
    )
    .await;
    log.check(
        json_response
            .head
            .to_ascii_lowercase()
            .contains("content-type: application/json"),
        "proxy-ca.json is served as JSON",
    );
    let json = fetch_json(&json_response);
    log.line(format!("proxy-ca.json: {json}"));

    let keys: std::collections::BTreeSet<&str> =
        json.as_object().expect("object").keys().map(String::as_str).collect();
    log.check(
        keys == ["name_constraints", "not_after", "rotated_at", "sha256"].into_iter().collect(),
        "proxy-ca.json has exactly sha256, not_after, name_constraints and rotated_at",
    );

    let inspected = remote_ca::inspect(&pem).expect("served PEM is one certificate");
    let sha = json["sha256"].as_str().expect("sha256 string");
    // Vacuity guards.
    log.check(
        sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "sha256 is 64 hex characters",
    );
    let constraints: remote_ca::NameConstraintSet =
        serde_json::from_value(json["name_constraints"].clone()).expect("name_constraints");
    log.check(
        !constraints.permitted_dns.is_empty(),
        "name_constraints is non-empty",
    );

    log.check(
        sha == inspected.sha256,
        "sha256 equals the fingerprint of the served DER",
    );
    let not_after: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(json["not_after"].clone()).expect("not_after");
    log.check(
        not_after == inspected.not_after,
        "not_after equals the served certificate's",
    );
    log.check(
        Some(&constraints)
            == inspected.name_constraints.as_ref().map(|extension| &extension.constraints),
        "name_constraints equal the served certificate's extension",
    );
    log.check(
        proxy.ca_sha256 == sha,
        "the startup line reports the same fingerprint",
    );

    // Negative control: an unrelated CA has a different fingerprint.
    let unrelated: GeneratedCa = remote_ca::generate("unrelated", &[]).expect("unrelated CA");
    log.check(
        remote_ca::fingerprint(&unrelated.cert_der) != sha,
        "an unrelated CA's fingerprint differs",
    );
}

#[tokio::test]
async fn serve_remote_rejects_missing_and_unknown_token_before_upstream_connection() {
    let mut log = TestLog::new("serve_remote_rejects_missing_and_unknown_token");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let addr = proxy.addr();
    let target = format!("{PROVIDER_HOST}:443");
    let unknown = bearer(UNKNOWN_TOKEN);

    // CONNECT: missing -> 407, unknown or malformed -> 401.
    let (status, head, _) = connect_tunnel(addr, &ca_pem, &target, None).await;
    log.line(format!("CONNECT without token: {head:?}"));
    log.check(status == 407, "CONNECT without Proxy-Authorization is 407");
    log.check(
        head.to_ascii_lowercase().contains("proxy-authenticate: bearer"),
        "the 407 carries a Proxy-Authenticate challenge",
    );
    let (status, _, _) = connect_tunnel(addr, &ca_pem, &target, Some(&unknown)).await;
    log.check(status == 401, "CONNECT with an unknown token is 401");
    let (status, _, _) = connect_tunnel(addr, &ca_pem, &target, Some("Bearer")).await;
    log.check(
        status == 401,
        "CONNECT with a malformed Proxy-Authorization is 401",
    );

    // Base-URL: the same.
    let path = format!("/p/{PROVIDER_HOST}/v1/messages");
    let response = fetch(addr, &ca_pem, &post(&path, None, "{}")).await;
    log.check(
        response.status == 407,
        "base-URL request without a token is 407",
    );
    let response = fetch(addr, &ca_pem, &post(&path, Some(&unknown), "{}")).await;
    log.check(
        response.status == 401,
        "base-URL request with an unknown token is 401",
    );

    // None of them reached the provider.
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 0,
        "no rejected request opened an upstream connection",
    );

    // specs/Fleet-Observability.md § 3.5: each refusal is one WARN that names
    // the client and, for a token that did not resolve, a prefix of its
    // digest, never the token; the start names the mode.
    let output = proxy.output();
    let refused: Vec<&str> = output
        .lines()
        .filter(|line| line.contains("llm_proxy_request_refused"))
        .collect();
    log.line(format!("refusal lines: {refused:#?}"));
    log.check(
        refused.len() == 5,
        "each of the five refusals is logged once",
    );
    log.check(
        refused.iter().all(|line| line.contains("WARN") && line.contains("peer")),
        "a refusal is a WARN naming the client",
    );
    log.check(
        refused
            .iter()
            .filter(|line| line.contains("credential_digest") && !line.contains("not reported"))
            .count()
            == 2,
        "the two refusals of a readable, unknown token name its digest prefix",
    );
    log.check(
        refused.iter().all(|line| line.contains("credential_digest")),
        "a refusal with no readable token says its digest is not reported",
    );
    // The log writer scrubs a token's shape, so the check that matters is
    // that the digest is cut to its prefix (a full digest identifies the
    // token as well as the token does).
    let unknown_sha256 = {
        use sha2::Digest as _;
        hex::encode(sha2::Sha256::digest(UNKNOWN_TOKEN.as_bytes()))
    };
    log.check(
        output.contains(&unknown_sha256[..8]) && !output.contains(&unknown_sha256),
        "a refused token is named by its digest prefix, never its full digest",
    );
    log.check(
        output
            .lines()
            .any(|line| line.contains("llm_proxy_started") && line.contains("serve-remote")),
        "the start is logged with its mode",
    );

    // Vacuity guard and negative control: a valid token gets through.
    let response = fetch(
        addr,
        &ca_pem,
        &post(&path, Some(&proxy.session_auth(&ca_pem).await), "{}"),
    )
    .await;
    log.line(format!(
        "valid base-URL: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(response.status == 200, "a valid token is forwarded");
    log.check(
        response.body_text() == PROVIDER_BODY,
        "the valid request gets the provider's body",
    );
    provider.next_request(&mut log).await;
    log.check(
        provider.accepted() == 1,
        "the valid request is the first upstream connection",
    );
}

#[tokio::test]
async fn serve_remote_refuses_unrouted_connect_without_dialing() {
    let mut log = TestLog::new("serve_remote_refuses_unrouted_connect");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let decoy = Decoy::start().await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let valid = proxy.session_auth(&ca_pem).await;

    // Vacuity guard: the decoy is reachable directly.
    let mut direct = TcpStream::connect(decoy.addr).await.expect("decoy reachable");
    let mut greeting = [0_u8; 5];
    direct.read_exact(&mut greeting).await.expect("decoy greeting");
    log.check(
        &greeting == b"decoy" && decoy.accepted() == 1,
        "the decoy accepts a direct connection",
    );
    drop(direct);

    for target in [
        decoy.addr.to_string(),
        format!("localhost:{}", decoy.addr.port()),
        "www.example.com:443".to_string(),
    ] {
        let (status, head, tunnel) =
            connect_tunnel(proxy.addr(), &ca_pem, &target, Some(&valid)).await;
        log.line(format!("CONNECT {target}: {head:?}"));
        log.check(
            status == 403 && tunnel.is_none(),
            format!("CONNECT {target} is 403"),
        );
    }
    sleep(Duration::from_millis(300)).await;
    log.check(
        decoy.accepted() == 1,
        "the refused CONNECTs never dialed the decoy",
    );
    log.check(provider.accepted() == 0, "nor the provider");
    // Decision Q104: each refusal is logged with its target and code.
    let output = proxy.output();
    let logged = |target: &str| {
        output.lines().any(|line| {
            line.contains("refused CONNECT to an unrouted host")
                && line.contains(target)
                && line.contains("remote_proxy_connect_unrouted")
        })
    };
    log.check(
        logged("www.example.com:443") && logged(&decoy.addr.to_string()),
        "the proxy logs each refused CONNECT with its target and code",
    );

    // Negative control: a routed host is tunnelled and intercepted.
    let (status, _, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&valid),
    )
    .await;
    log.check(status == 200, "CONNECT to a routed host is 200");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &ca_pem, PROVIDER_HOST)
        .await
        .expect("TLS to the routed host through the tunnel");
    let response = exchange(&mut inner, intercepted_post("{}").as_bytes()).await;
    log.check(
        response.status == 200,
        "the routed host answers through the tunnel",
    );
    provider.next_request(&mut log).await;
}

#[tokio::test]
async fn serve_remote_connect_over_tls_intercepts_routed_host() {
    let mut log = TestLog::new("serve_remote_connect_over_tls_intercepts_routed_host");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // Negative control: plaintext CONNECT (no listener TLS) is refused.
    let mut plain = TcpStream::connect(proxy.addr()).await.expect("connect plaintext");
    plain
        .write_all(
            format!(
                "CONNECT {PROVIDER_HOST}:443 HTTP/1.1\r\nHost: {PROVIDER_HOST}:443\r\nProxy-Authorization: Bearer {VALID_TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("write plaintext CONNECT");
    let mut reply = Vec::new();
    let _ = timeout(STEP_TIMEOUT, plain.read_to_end(&mut reply)).await;
    let reply_text = String::from_utf8_lossy(&reply);
    log.line(format!("plaintext CONNECT reply: {reply_text:?}"));
    log.check(
        !reply_text.contains("200"),
        "a plaintext CONNECT is not established",
    );
    log.check(
        !reply_text.starts_with("HTTP/"),
        "the listener does not speak plaintext HTTP",
    );
    log.check(
        provider.accepted() == 0,
        "the plaintext CONNECT reached no provider",
    );

    // TLS to the listener, CONNECT, TLS to the routed host trusting only the
    // proxy CA, then a request.
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&proxy.session_auth(&ca_pem).await),
    )
    .await;
    log.line(format!("CONNECT: {head:?}"));
    log.check(
        status == 200,
        "authenticated CONNECT to a routed host is 200",
    );
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &ca_pem, PROVIDER_HOST)
        .await
        .expect("the intercepted leaf chains to the proxy CA");
    let body = r#"{"model":"test-model","messages":[{"role":"user","content":"hello through the remote proxy"}]}"#;
    let response = exchange(&mut inner, intercepted_post(body).as_bytes()).await;
    log.line(format!(
        "response: {} {}",
        response.status,
        response.body_text()
    ));

    let observed = provider.next_request(&mut log).await;
    log.check(
        observed.request_line() == "POST /v1/messages HTTP/1.1",
        "the provider receives the exact request path",
    );
    log.check(
        observed.body == body.as_bytes(),
        "the provider receives the exact body",
    );
    log.check(
        response.status == 200,
        "the client sees the provider's status",
    );
    log.check(
        response.body_text() == PROVIDER_BODY,
        "the client sees the provider's body",
    );
    log.check(provider.accepted() == 1, "exactly one upstream connection");
}

#[tokio::test]
async fn serve_remote_base_url_prefix_routes_to_provider_host() {
    let mut log = TestLog::new("serve_remote_base_url_prefix_routes_to_provider_host");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let valid = proxy.session_auth(&ca_pem).await;
    let body =
        r#"{"model":"test-model","messages":[{"role":"user","content":"hello via base URL"}]}"#;

    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&valid),
            body,
        ),
    )
    .await;
    log.line(format!(
        "response: {} {}",
        response.status,
        response.body_text()
    ));
    let observed = provider.next_request(&mut log).await;
    log.check(
        observed.request_line() == "POST /v1/messages HTTP/1.1",
        "the provider sees the path with the /p/<host> prefix stripped",
    );
    log.check(
        observed.body == body.as_bytes(),
        "the provider sees the forwarded body",
    );
    log.check(
        observed.head.contains("x-test-header: preserved"),
        "request headers are forwarded",
    );
    log.check(
        !observed.has_header("proxy-authorization"),
        "the device token is not forwarded upstream",
    );
    log.check(
        response.status == 200,
        "the client sees the provider's status",
    );
    log.check(
        response.body_text() == PROVIDER_BODY,
        "the client sees the provider's body",
    );
    log.check(provider.accepted() == 1, "one upstream connection");

    // Negative control: unrouted prefix and missing prefix are refused.
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post("/p/www.example.com/v1/messages", Some(&valid), body),
    )
    .await;
    log.check(
        response.status == 403,
        "/p/www.example.com/ is refused with 403",
    );
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post("/v1/messages", Some(&valid), body),
    )
    .await;
    log.check(
        response.status == 404,
        "a path without the /p/ prefix is 404",
    );
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}//www.example.com/v1"),
            Some(&valid),
            body,
        ),
    )
    .await;
    log.check(
        response.status == 404,
        "a scheme-relative path cannot leave the provider",
    );
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == 1,
        "the refused requests opened no upstream connection",
    );
}

#[tokio::test]
async fn serve_remote_rotate_ca_changes_fingerprint_and_rotated_at() {
    let mut log = TestLog::new("serve_remote_rotate_ca_changes_fingerprint");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);

    let first = setup.start(&mut log, "first").await;
    let old_ca = setup.ca_pem();
    let old_key = setup.key_pem();
    let old_json = fetch_json(
        &fetch(
            first.addr(),
            &old_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    drop(first);

    // Negative control: a restart without rotate-ca keeps the fingerprint.
    let restarted = setup.start(&mut log, "restart").await;
    let same_json = fetch_json(
        &fetch(
            restarted.addr(),
            &old_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    log.check(same_json == old_json, "a plain restart keeps proxy-ca.json");
    drop(restarted);

    setup.rotate_ca(&mut log);
    let new_ca = setup.ca_pem();
    let new_key = setup.key_pem();
    log.check(new_key != old_key, "rotate-ca writes a new key");
    log.check(new_ca != old_ca, "rotate-ca writes a new certificate");
    #[cfg(unix)]
    log.check(
        mode_of(&setup.state_dir.join("ca-key.pem")) == 0o600,
        "the new key is 0600",
    );

    let rotated = setup.start(&mut log, "rotated").await;
    // The old CA no longer authenticates the listener.
    log.check(
        listener_tls(rotated.addr(), &old_ca).await.is_err(),
        "the rotated listener is not trusted through the old CA",
    );
    let new_json = fetch_json(
        &fetch(
            rotated.addr(),
            &new_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    log.line(format!("old: {old_json}\nnew: {new_json}"));
    let old_sha = old_json["sha256"].as_str().expect("old sha256");
    let new_sha = new_json["sha256"].as_str().expect("new sha256");
    for sha in [old_sha, new_sha] {
        log.check(
            sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "fingerprints are well-formed",
        );
    }
    log.check(
        old_sha != new_sha,
        "proxy-ca.json reports a different sha256",
    );
    log.check(
        new_sha == remote_ca::inspect(&new_ca).expect("new CA").sha256,
        "the new sha256 is the new ca.pem's",
    );
    let old_rotated: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(old_json["rotated_at"].clone()).expect("old rotated_at");
    let new_rotated: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(new_json["rotated_at"].clone()).expect("new rotated_at");
    log.check(new_rotated > old_rotated, "rotated_at moves forward");

    // Intercepted leaves chain to the new CA, and not to the old one.
    let valid = rotated.session_auth(&new_ca).await;
    let target = format!("{PROVIDER_HOST}:443");
    let (status, _, tunnel) = connect_tunnel(rotated.addr(), &new_ca, &target, Some(&valid)).await;
    log.check(status == 200, "CONNECT after rotation is 200");
    log.check(
        tunnel_tls(tunnel.expect("tunnel"), &old_ca, PROVIDER_HOST).await.is_err(),
        "the intercepted leaf does not chain to the old CA",
    );
    let (_, _, tunnel) = connect_tunnel(rotated.addr(), &new_ca, &target, Some(&valid)).await;
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &new_ca, PROVIDER_HOST)
        .await
        .expect("the intercepted leaf chains to the new CA");
    let response = exchange(&mut inner, intercepted_post("{}").as_bytes()).await;
    log.check(
        response.status == 200,
        "interception works under the new CA",
    );
    provider.next_request(&mut log).await;
}

/// A running proxy switches to a rotated CA for new connections, without a
/// restart (rotation takes effect immediately).
#[tokio::test]
async fn serve_remote_reloads_rotated_ca_without_restart() {
    let mut log = TestLog::new("serve_remote_reloads_rotated_ca_without_restart");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::new(work.path()).await;
    let proxy = setup.start(&mut log, "only").await;
    let old_ca = setup.ca_pem();
    let before = fetch_json(
        &fetch(
            proxy.addr(),
            &old_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );

    setup.rotate_ca(&mut log);
    let new_ca = setup.ca_pem();
    let served = fetch(
        proxy.addr(),
        &new_ca,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        served.body_text() == new_ca,
        "the running proxy serves the rotated CA",
    );
    let after = fetch_json(
        &fetch(
            proxy.addr(),
            &new_ca,
            &get("/.well-known/agent-harbor/proxy-ca.json", None),
        )
        .await,
    );
    log.check(
        before["sha256"] != after["sha256"],
        "proxy-ca.json reports the new fingerprint",
    );
    log.check(
        listener_tls(proxy.addr(), &old_ca).await.is_err(),
        "new connections are no longer served under the old CA",
    );
}

/// A `CONNECT` tunnel is bound to the host it was opened for: inside a
/// tunnel to one provider host, neither a request for another routed
/// provider host, nor one for an unrouted host, nor an absolute-form target,
/// nor a TLS SNI for another host reaches anything upstream. The same holds
/// for HTTP/2 streams inside the tunnel.
#[tokio::test]
async fn serve_remote_connect_tunnel_is_bound_to_its_connect_host() {
    const OTHER_PROVIDER_HOST: &str = "api.openai.com";
    let mut log = TestLog::new("serve_remote_connect_tunnel_is_bound_to_its_connect_host");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let decoy = Decoy::start().await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    // The second provider host is routed to the same simulator, so a request
    // that reached it would be counted (and nothing contacts a real provider).
    setup.routes.push(format!(
        "{OTHER_PROVIDER_HOST}=https://localhost:{}",
        provider.addr.port()
    ));
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // HTTP/1.1, Host naming another routed provider host: 421, not forwarded.
    let mut inner =
        authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"http/1.1")
            .await
            .expect("TLS inside the tunnel");
    let response = exchange(
        &mut inner,
        intercepted_post_to(OTHER_PROVIDER_HOST, "/v1/messages", "{}").as_bytes(),
    )
    .await;
    log.line(format!("Host {OTHER_PROVIDER_HOST}: {}", response.status));
    log.check(
        response.status == 421,
        "a request for another routed host inside the tunnel is 421",
    );

    // Host naming an unrouted host.
    let mut inner =
        authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"http/1.1")
            .await
            .expect("TLS inside the tunnel");
    let response = exchange(
        &mut inner,
        intercepted_post_to("www.example.com", "/v1/messages", "{}").as_bytes(),
    )
    .await;
    log.check(
        response.status == 421,
        "a request for an unrouted host inside the tunnel is 421",
    );

    // Absolute-form target naming the decoy, with the tunnel's own Host.
    let mut inner =
        authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"http/1.1")
            .await
            .expect("TLS inside the tunnel");
    let absolute = format!("https://localhost:{}/v1/messages", decoy.addr.port());
    let response = exchange(
        &mut inner,
        intercepted_post_to(PROVIDER_HOST, &absolute, "{}").as_bytes(),
    )
    .await;
    log.line(format!("absolute-form target: {}", response.status));
    log.check(
        response.status != 200,
        "an absolute-form target leaving the route is refused",
    );

    // TLS SNI naming another routed host than the CONNECT target.
    match authenticated_tunnel_tls(
        &proxy,
        &ca_pem,
        PROVIDER_HOST,
        OTHER_PROVIDER_HOST,
        b"http/1.1",
    )
    .await
    {
        Ok(mut inner) => {
            // The Host matches the CONNECT target, so only the SNI check
            // stands between this request and the provider.
            let response = try_exchange(
                &mut inner,
                intercepted_post_to(PROVIDER_HOST, "/v1/messages", "{}").as_bytes(),
            )
            .await;
            log.line(format!(
                "SNI mismatch: {:?}",
                response.as_ref().map(|r| r.status)
            ));
            log.check(
                response.is_none_or(|response| response.status != 200),
                "a tunnel whose SNI names another host serves nothing",
            );
        }
        Err(error) => log.line(format!("SNI mismatch: handshake refused ({error})")),
    }

    // HTTP/2 stream whose :authority names another routed host.
    let inner = authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"h2")
        .await
        .expect("h2 TLS inside the tunnel");
    log.check(
        inner.get_ref().1.alpn_protocol() == Some(&b"h2"[..]),
        "the tunnel negotiates h2",
    );
    let status = h2_post_status(inner, OTHER_PROVIDER_HOST).await.expect("h2 response");
    log.check(
        status == 421,
        "an h2 stream for another routed host inside the tunnel is 421",
    );

    sleep(Duration::from_millis(300)).await;
    log.check(
        provider.accepted() == 0,
        "no misdirected request opened an upstream connection",
    );
    log.check(
        decoy.accepted() == 0,
        "the absolute-form target was never dialed",
    );

    // Negative controls: each host works through its own tunnel, over
    // HTTP/1.1 and h2, so the refusals above are the binding and not a
    // missing route.
    let mut inner = authenticated_tunnel_tls(
        &proxy,
        &ca_pem,
        OTHER_PROVIDER_HOST,
        OTHER_PROVIDER_HOST,
        b"http/1.1",
    )
    .await
    .expect("TLS inside the tunnel");
    let response = exchange(
        &mut inner,
        intercepted_post_to(OTHER_PROVIDER_HOST, "/v1/chat/completions", "{}").as_bytes(),
    )
    .await;
    log.check(
        response.status == 200 && response.body_text() == PROVIDER_BODY,
        "the other provider host is served through its own tunnel",
    );
    provider.next_request(&mut log).await;
    let inner = authenticated_tunnel_tls(&proxy, &ca_pem, PROVIDER_HOST, PROVIDER_HOST, b"h2")
        .await
        .expect("h2 TLS inside the tunnel");
    let status = h2_post_status(inner, PROVIDER_HOST).await.expect("h2 response");
    log.check(
        status == 200,
        "an h2 stream for the tunnel's own host is served",
    );
    provider.next_request(&mut log).await;
    log.check(
        provider.accepted() == 2,
        "only the two matching requests reached the provider",
    );
}

/// The token is checked on the request head: a request without a valid token
/// is refused at once, without the proxy waiting for (and buffering) the body
/// it announced.
#[tokio::test]
async fn serve_remote_refuses_unauthenticated_request_before_reading_its_body() {
    let mut log = TestLog::new("serve_remote_refuses_before_reading_body");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let path = format!("/p/{PROVIDER_HOST}/v1/messages");

    for (auth, expected) in [(None, 407), (Some(bearer(UNKNOWN_TOKEN)), 401)] {
        let auth_header = auth
            .as_deref()
            .map(|value| format!("Proxy-Authorization: {value}\r\n"))
            .unwrap_or_default();
        // Announce a large body and send none of it. A proxy that read the
        // body before authenticating would wait for it until the test's step
        // timeout (and its own 120 s read timeout).
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n{auth_header}content-length: 8000000\r\n\r\n"
        );
        let mut tls = listener_tls(proxy.addr(), &ca_pem).await.expect("TLS to listener");
        let response = exchange(&mut tls, head.as_bytes()).await;
        log.line(format!("auth={} -> {}", auth.is_some(), response.status));
        log.check(
            response.status == expected,
            format!("a bodiless request is refused with {expected} on its head"),
        );
    }
    log.check(
        provider.accepted() == 0,
        "no refused request reached the provider",
    );

    // Negative control: with a valid token the announced body is read and
    // forwarded.
    let body = r#"{"model":"test-model"}"#;
    let response = fetch(
        proxy.addr(),
        &ca_pem,
        &post(&path, Some(&proxy.session_auth(&ca_pem).await), body),
    )
    .await;
    log.check(response.status == 200, "a valid request is forwarded");
    let observed = provider.next_request(&mut log).await;
    log.check(
        observed.body == body.as_bytes(),
        "the provider receives the body read after authentication",
    );
}

// ---------------------------------------------------------------------------
// Account Limits AL17: the remote proxy reports limit windows to the server
// ---------------------------------------------------------------------------

/// The real server (`RestHarness`, real database, owner API key) for the
/// limit-reporting test.
struct LimitServer {
    harness: ah_rest_server::test_harness::rest_harness::RestHarness,
    http: reqwest::Client,
    owner_key: String,
}

impl LimitServer {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(std::collections::HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: ah_rest_server::config::DeploymentMode::SingleUser,
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..ah_rest_server::config::AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        };
        let harness = ah_rest_server::test_harness::rest_harness::RestHarness::start_with_config(
            Arc::new(ah_rest_server::test_harness::test_controller::TestTaskController::new()),
            config,
        )
        .await;
        Self {
            harness,
            http: reqwest::Client::new(),
            owner_key,
        }
    }

    fn url(&self) -> String {
        self.harness.rest_url.clone()
    }

    async fn post(&self, path: &str, body: serde_json::Value) -> serde_json::Value {
        let response = self
            .http
            .post(format!("{}/api/v1/llm-proxy{path}", self.url()))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&body)
            .send()
            .await
            .expect("server request");
        assert_eq!(response.status().as_u16(), 201, "POST {path}");
        response.json().await.expect("JSON answer")
    }

    /// Mint a service token with `scopes`; `(token, token_id)`.
    async fn service_token(&self, name: &str, scopes: &[&str]) -> (String, String) {
        let body = self
            .post(
                "/service-tokens",
                serde_json::json!({"name": name, "scopes": scopes}),
            )
            .await;
        (
            body["token"].as_str().expect("token").to_string(),
            body["token_id"].as_str().expect("token_id").to_string(),
        )
    }

    /// Issue a device proxy token for a fresh device.
    async fn device_token(&self) -> String {
        let device = uuid::Uuid::new_v4().simple().to_string();
        let body = self.post("/device-tokens", serde_json::json!({"device_id": device})).await;
        body["token"].as_str().expect("token").to_string()
    }

    /// The server's latest windows of the proxy host's Claude account, as
    /// `(window kind, device, used %)`.
    async fn windows(&self) -> Vec<(String, String, Option<f64>)> {
        ah_local_db::AccountLimitStore::new(self.harness.db.pool())
            .latest_windows(
                ah_local_db::DEFAULT_TENANT_ID,
                Some(&format!("claude:{HOST_CLAUDE_ACCOUNT}")),
            )
            .await
            .expect("latest windows")
            .into_iter()
            .map(|row| {
                (
                    row.values.window_kind.as_str().to_string(),
                    row.values.device_id,
                    row.values.used_percent,
                )
            })
            .collect()
    }

    /// The history rows of `device` in the 5-hour window of that account.
    async fn history_of(&self, device: &str) -> Vec<(i64, Option<f64>)> {
        let account = format!("claude:{HOST_CLAUDE_ACCOUNT}");
        ah_local_db::AccountLimitStore::new(self.harness.db.pool())
            .history(
                ah_local_db::DEFAULT_TENANT_ID,
                ah_local_db::WindowKey {
                    account_id: &account,
                    window_kind: ah_account_limits::WindowKind::Rolling5h,
                    scope: "",
                },
                None,
                1_000,
            )
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.observation.values.device_id == device)
            .map(|row| (row.local_seq, row.observation.values.used_percent))
            .collect()
    }
}

/// A provider simulator answering every request with the status `status`
/// holds and the unified headers of the 5-hour window at the utilization
/// `utilization` holds (a fraction).
async fn unified_provider(
    dir: &Path,
    utilization: Arc<std::sync::Mutex<String>>,
    status: Arc<std::sync::atomic::AtomicU16>,
) -> ProviderSim {
    ProviderSim::start_with(
        dir,
        Arc::new(move |_: &ObservedRequest| {
            let used = utilization.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
            let reset = (chrono::Utc::now().timestamp() + 3_600).to_string();
            let mut response = SimResponse::ok();
            response.status = status.load(std::sync::atomic::Ordering::SeqCst);
            response.headers.extend([
                (
                    "anthropic-ratelimit-unified-5h-utilization".to_string(),
                    used,
                ),
                ("anthropic-ratelimit-unified-5h-reset".to_string(), reset),
                (
                    "anthropic-ratelimit-unified-5h-status".to_string(),
                    "allowed".to_string(),
                ),
            ]);
            response
        }),
    )
    .await
}

/// A `serve-remote` linked to `server` with the service token `service`,
/// in its own directory under `work`.
async fn linked_proxy(
    log: &mut TestLog,
    work: &Path,
    run: &str,
    server: &LimitServer,
    service: &str,
    provider: &ProviderSim,
) -> (ProxySetup, ProxyProcess) {
    let dir = work.join(run);
    std::fs::create_dir_all(&dir).expect("proxy dir");
    let service_file = dir.join("service-token");
    std::fs::write(&service_file, format!("{service}\n")).expect("write service token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
    }
    let mut setup = ProxySetup::new(&dir).await.with_provider(provider);
    setup.token_verifier_args = Some(vec![
        "--token-verifier".to_string(),
        format!("server:{}", server.url()),
        "--server-service-token-file".to_string(),
        service_file.display().to_string(),
        "--token-cache-ttl".to_string(),
        "0".to_string(),
    ]);
    let proxy = setup.start(log, run).await;
    (setup, proxy)
}

/// One proxied request of a fresh Claude capture session through `proxy`,
/// answered `200`.
async fn proxied_request(proxy: &ProxyProcess, ca_pem: &str, device_token: &str) {
    let (status, body) = proxied_request_status(proxy, ca_pem, device_token).await;
    assert_eq!(status, 200, "proxied: {body}");
}

/// One proxied request of a fresh Claude capture session through `proxy`:
/// the status and body the client got.
async fn proxied_request_status(
    proxy: &ProxyProcess,
    ca_pem: &str,
    device_token: &str,
) -> (u16, String) {
    let session = open_capture_session(
        proxy.addr(),
        ca_pem,
        device_token,
        &serde_json::json!({"ah_session_id": format!("al17-{}", uuid::Uuid::new_v4()), "agent": "claude"}),
    )
    .await;
    assert_eq!(
        session.status,
        201,
        "capture session: {}",
        session.body_text()
    );
    let auth = basic(&capture_session_id(&session), device_token);
    let body = r#"{"model":"test-model","messages":[]}"#;
    let response = fetch(
        proxy.addr(),
        ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&auth),
            body,
        ),
    )
    .await;
    (response.status, response.body_text().to_string())
}

async fn wait_until<F, Fut>(log: &mut TestLog, what: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while !done().await {
        if tokio::time::Instant::now() > deadline {
            log.fail(format!("timed out waiting {what}"));
        }
        sleep(Duration::from_millis(100)).await;
    }
    log.line(format!("done waiting {what}"));
}

/// Milestone AL17 (spec § Rank 1, sink (c)): `serve-remote`, the server and
/// the provider simulator, each on its own loopback port, the proxy a separate
/// process. A proxied request's unified headers become the server's window,
/// with `device_id` = `proxy:<service token id>`, the token that pushes the
/// proxy's registration. A restarted proxy numbers its observations from 1
/// again; the server's `409 local_seq_conflict` makes it renumber above the
/// server's sequence, and its next reading is stored (the AL16 review's gap).
/// A proxy whose service token lacks `account-limits:write` is refused and
/// stores nothing, though it serves its request.
#[tokio::test]
async fn e2e_remote_proxy_reports_limit_headers_to_server() {
    let mut log = TestLog::new("e2e_remote_proxy_reports_limit_headers_to_server");
    let server = LimitServer::start().await;
    let (scoped, scoped_id) = server.service_token("limits-proxy", &["account-limits:write"]).await;
    let (unscoped, unscoped_id) = server.service_token("plain-proxy", &[]).await;
    let device_token = server.device_token().await;
    let work = tempfile::tempdir().expect("tempdir");
    let utilization = Arc::new(std::sync::Mutex::new("0.42".to_string()));
    let status = Arc::new(std::sync::atomic::AtomicU16::new(200));
    let provider = unified_provider(work.path(), utilization.clone(), status.clone()).await;
    let reporting_device = format!("proxy:{scoped_id}");

    // A proxied request: its unified headers become the server's window.
    let (setup, proxy) =
        linked_proxy(&mut log, work.path(), "scoped", &server, &scoped, &provider).await;
    let ca_pem = setup.ca_pem();
    proxied_request(&proxy, &ca_pem, &device_token).await;
    wait_until(&mut log, "for the proxy's window on the server", || async {
        server.windows().await.iter().any(|(kind, device, used)| {
            kind == "rolling_5h"
                && device == &reporting_device
                && used.is_some_and(|used| (used - 42.0).abs() < 1e-6)
        })
    })
    .await;
    let registration = ah_local_db::LlmProxyStore::new(server.harness.db.pool())
        .registration(ah_local_db::DEFAULT_TENANT_ID)
        .await
        .expect("registration");
    log.line(format!("registration: {registration:?}"));
    assert_eq!(
        registration.map(|row| row.service_token_id),
        Some(scoped_id.clone()),
        "the reporting device is the token that pushes the proxy's registration"
    );
    let first = server.history_of(&reporting_device).await;
    log.line(format!("history after the first proxy: {first:?}"));
    assert_eq!(first.len(), 1, "{first:?}");

    // A restarted proxy numbers from 1 again, under a number the server
    // holds with another observation: it renumbers and is stored.
    drop(proxy);
    *utilization.lock().unwrap_or_else(|poison| poison.into_inner()) = "0.61".to_string();
    let (_restarted_setup, restarted) = linked_proxy(
        &mut log,
        work.path(),
        "restarted",
        &server,
        &scoped,
        &provider,
    )
    .await;
    let restarted_ca = _restarted_setup.ca_pem();
    proxied_request(&restarted, &restarted_ca, &device_token).await;
    wait_until(&mut log, "for the restarted proxy's reading", || async {
        server.history_of(&reporting_device).await.len() == 2
    })
    .await;
    let second = server.history_of(&reporting_device).await;
    log.line(format!("history after the restart: {second:?}"));
    assert!(
        second
            .iter()
            .any(|(seq, used)| *seq > first[0].0
                && used.is_some_and(|used| (used - 61.0).abs() < 1e-6)),
        "the restarted proxy's reading is numbered above the first: {second:?}"
    );
    assert!(
        server.windows().await.iter().any(|(kind, device, used)| kind == "rolling_5h"
            && device == &reporting_device
            && used.is_some_and(|used| (used - 61.0).abs() < 1e-6)),
        "the newer reading is the latest row"
    );

    // AL17 review: the windows of a response that refused the credential
    // (401, 403) are not reported (AL-INVALID-FIX), as on every other sink.
    // The next accepted response's reading is: once it is stored, a refused
    // reading posted before it would be stored too (one buffer, in order).
    for refusing in [401, 403] {
        status.store(refusing, std::sync::atomic::Ordering::SeqCst);
        *utilization.lock().unwrap_or_else(|poison| poison.into_inner()) =
            format!("0.9{}", refusing % 10);
        let (answered, body) =
            proxied_request_status(&restarted, &restarted_ca, &device_token).await;
        log.line(format!(
            "a refusing provider ({refusing}): {answered} {body}"
        ));
        assert!(
            answered >= 400,
            "the client sees the provider's refusal: {answered}"
        );
    }
    status.store(200, std::sync::atomic::Ordering::SeqCst);
    *utilization.lock().unwrap_or_else(|poison| poison.into_inner()) = "0.65".to_string();
    proxied_request(&restarted, &restarted_ca, &device_token).await;
    wait_until(
        &mut log,
        "for the accepted reading after the refusals",
        || async {
            server
                .history_of(&reporting_device)
                .await
                .iter()
                .any(|(_, used)| used.is_some_and(|used| (used - 65.0).abs() < 1e-6))
        },
    )
    .await;
    let after_refusals = server.history_of(&reporting_device).await;
    log.line(format!("history after the refusals: {after_refusals:?}"));
    for refused in [91.0, 93.0] {
        assert!(
            after_refusals
                .iter()
                .all(|(_, used)| !used.is_some_and(|used| (used - refused).abs() < 1e-6)),
            "a refused response's reading ({refused}%) was reported: {after_refusals:?}"
        );
    }
    let restarted_output = restarted.output();
    drop(restarted);

    // A token without the scope: the proxy serves the request, the server
    // refuses its observations and stores none.
    *utilization.lock().unwrap_or_else(|poison| poison.into_inner()) = "0.77".to_string();
    let (_plain_setup, plain) = linked_proxy(
        &mut log,
        work.path(),
        "unscoped",
        &server,
        &unscoped,
        &provider,
    )
    .await;
    let plain_ca = _plain_setup.ca_pem();
    proxied_request(&plain, &plain_ca, &device_token).await;
    // Vacuity guard: the proxy did post and was refused (its one warning).
    wait_until(&mut log, "for the unscoped proxy's refusal", || {
        let output = plain.output();
        async move { output.contains("refuses this proxy's limit observations") }
    })
    .await;
    let unscoped_device = format!("proxy:{unscoped_id}");
    assert!(
        server.history_of(&unscoped_device).await.is_empty(),
        "nothing of the unscoped proxy is stored"
    );
    assert!(
        server.windows().await.iter().all(|(_, device, used)| device != &unscoped_device
            && !used.is_some_and(|used| (used - 77.0).abs() < 1e-6)),
        "no window holds the refused reading"
    );
    // No log line of either proxy holds a service or device token.
    let outputs = format!("{restarted_output}\n{}", plain.output());
    for secret in [&scoped, &unscoped, &device_token] {
        assert!(
            !outputs.contains(secret.as_str()),
            "a token in the proxy's log"
        );
    }
}

/// FHA-AREQ9 (`specs/Durable-Execution-State-and-HA.md` § 10; FHA-M12): a
/// proxy started with `--stateless` keeps its state in RAM only. With its
/// state directory on a disk filesystem it refuses to start, names the
/// directory and what it is on, and writes nothing there (no CA, no
/// records). Control: the same setup with its state directory on a tmpfs
/// starts and serves.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn stateless_proxy_refuses_a_disk_state_dir() {
    use llm_api_proxy::remote::stateless::state_filesystem;
    let mut log = TestLog::new("stateless_proxy_refuses_a_disk_state_dir");

    // A disk directory: Cargo's per-target temporary directory, under the
    // target directory. /tmp is not used, since it may itself be a tmpfs.
    let disk = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("disk tempdir");
    let on_disk = state_filesystem(disk.path()).expect("statfs");
    log.check(
        !on_disk.is_ram(),
        format!("vacuity: the disk directory is not RAM-backed ({on_disk})"),
    );
    let mut setup = ProxySetup::bare(disk.path());
    setup.extra_args.push("--stateless".to_string());
    let output = setup.run_to_exit(STEP_TIMEOUT);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.line(format!("disk: {} {stderr}", output.status));
    log.check(
        !output.status.success(),
        "the stateless proxy refuses to start",
    );
    log.check(
        stderr.contains("--stateless")
            && stderr.contains(&setup.state_dir.display().to_string())
            && stderr.contains("tmpfs"),
        "the refusal names the mode, the directory and what it needs",
    );
    let written: Vec<_> = std::fs::read_dir(&setup.state_dir)
        .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    log.check(
        written.is_empty(),
        format!("nothing was written to the disk state directory: {written:?}"),
    );

    // A missing state directory under a disk parent is refused before it is
    // created: the filesystem checked is that of its nearest existing
    // ancestor, so a refused start creates nothing at all.
    let missing_parent = disk.path().join("missing-parent");
    let mut missing = ProxySetup::bare(disk.path());
    missing.state_dir = missing_parent.join("state");
    missing.extra_args.push("--stateless".to_string());
    let output = missing.run_to_exit(STEP_TIMEOUT);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.line(format!("missing under disk: {} {stderr}", output.status));
    log.check(
        !output.status.success() && stderr.contains("--stateless"),
        "a missing state directory under a disk parent is refused",
    );
    log.check(
        !missing_parent.exists(),
        "the refused start created neither the state directory nor its parent",
    );

    // Control: a tmpfs state directory (/dev/shm is one on Linux).
    let ram = tempfile::tempdir_in("/dev/shm").expect("tmpfs tempdir");
    let on_ram = state_filesystem(ram.path()).expect("statfs");
    log.check(
        on_ram.is_ram(),
        format!("vacuity: /dev/shm is RAM-backed ({on_ram})"),
    );
    let mut setup = ProxySetup::bare(disk.path());
    setup.state_dir = ram.path().join("state");
    setup.extra_args.push("--stateless".to_string());
    let proxy = setup.start(&mut log, "stateless-tmpfs").await;
    log.check(
        setup.state_dir.join("ca.pem").exists(),
        "on a tmpfs the stateless proxy starts and keeps its CA there",
    );
    drop(proxy);
}

/// FHA-AREQ9 (FHA-M12): a proxy host without AES-NI serves its clients with
/// ChaCha20-Poly1305. A client that offers only the ChaCha20 suites, in TLS
/// 1.3 and in TLS 1.2, completes its handshake with the listener and
/// negotiates ChaCha20. Control: the same client offering only AES-GCM
/// negotiates AES-GCM, so the assertion names what the client chose.
#[tokio::test]
async fn the_listener_accepts_a_chacha20_only_client() {
    use tokio_rustls::rustls::{self, CipherSuite, crypto::aws_lc_rs::cipher_suite as suites};
    let mut log = TestLog::new("the_listener_accepts_a_chacha20_only_client");
    let work = tempfile::tempdir().expect("tempdir");
    let setup = ProxySetup::bare(work.path());
    let proxy = setup.start(&mut log, "chacha").await;
    let ca_pem = setup.ca_pem();
    let cases = [
        (
            "TLS 1.3 ChaCha20",
            &rustls::version::TLS13,
            vec![suites::TLS13_CHACHA20_POLY1305_SHA256],
            CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
        ),
        (
            "TLS 1.2 ChaCha20",
            &rustls::version::TLS12,
            vec![
                suites::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
                suites::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
            ],
            CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
        ),
        (
            "control: TLS 1.3 AES-GCM",
            &rustls::version::TLS13,
            vec![suites::TLS13_AES_128_GCM_SHA256],
            CipherSuite::TLS13_AES_128_GCM_SHA256,
        ),
    ];
    for (label, version, offered, expected) in cases {
        let mut roots = RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()) {
            roots.add(cert.expect("CA PEM")).expect("add root");
        }
        let provider = rustls::crypto::CryptoProvider {
            cipher_suites: offered,
            ..aws_lc_rs::default_provider()
        };
        let config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[version])
            .expect("client TLS version")
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = TcpStream::connect(proxy.addr()).await.expect("connect");
        let tls = TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(PUBLIC_NAME).expect("server name"), tcp)
            .await;
        let negotiated = tls
            .as_ref()
            .ok()
            .and_then(|stream| stream.get_ref().1.negotiated_cipher_suite())
            .map(|suite| suite.suite());
        log.line(format!("{label}: {negotiated:?} {:?}", tls.as_ref().err()));
        // The TLS 1.2 ECDSA and RSA suites differ only by the CA key type.
        let accepted = match expected {
            CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => matches!(
                negotiated,
                Some(
                    CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
                        | CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
                )
            ),
            other => negotiated == Some(other),
        };
        log.check(accepted, format!("{label}: negotiated {negotiated:?}"));
    }
}
