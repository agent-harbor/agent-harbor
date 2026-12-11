// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connector's HTTP path: `HTTPS_PROXY` and an extra CA bundle are
//! honoured, redirects are not followed, and the API base cannot be changed
//! at run time (`specs/Department-SaaS-Connectors.md` § The connector server).
//!
//! What is a stand-in, and why:
//!
//! - **The SaaS API is a fixture-replay server** (`ReplayServer`, or the
//!   replay inside the proxy below). A test cannot hold a real Stripe or Intuit
//!   credential, and the claims are about where requests go and what arrives,
//!   which only a recorder at the receiving end can show.
//! - **The egress broker is an `InterceptingProxy`**: a real `CONNECT` proxy
//!   that terminates TLS with a leaf signed by a per-test CA, the way the
//!   per-session broker of M7c will. The broker does not exist yet; what this
//!   crate must guarantee is that a client given `HTTPS_PROXY` and the CA
//!   reaches the API through it and only through it.
//! - **The connector is the `fixture` connector** compiled into the test
//!   build (`test-hooks`), since no real connector exists yet. Its production
//!   base is `https://api.connector-fixture.test`, a reserved name that
//!   resolves nowhere, so a request that bypassed the proxy could not succeed.
//!
//! The binary, its environment, sockets, TLS and certificate verification are
//! all real.

mod common;

use ah_mcp_connector::test_support::{
    FIXTURE_BEARER, Fixture, FixtureConnector, FixtureSet, InterceptingProxy, ReplayServer, TestCa,
};
use ah_mcp_connector::{
    AccessMode, ApiBase, ConnectorHandler, HttpClientConfig, SaasHttpClient, ToolCall,
};
use common::{Connector, TestLog};
use serde_json::{Value, json};

const SUITE: &str = "proxy_and_ca";
const FIXTURE_HOST: &str = "api.connector-fixture.test";

fn probe_fixtures() -> FixtureSet {
    FixtureSet(vec![Fixture {
        method: "GET".into(),
        path: "/v1/probe?limit=2".into(),
        status: 200,
        headers: vec![],
        body: json!({"ok": true, "items": [1, 2]}),
        request_body: None,
    }])
}

/// The proxy, and the CA bundle written where `SSL_CERT_FILE` can name it.
async fn proxy_with_ca() -> (InterceptingProxy, tempfile::TempDir, String) {
    let ca = TestCa::generate().expect("generate the test CA");
    let dir = tempfile::tempdir().expect("CA dir");
    let ca_path = dir.path().join("session-ca.pem");
    std::fs::write(&ca_path, ca.certificate_pem()).expect("write the CA bundle");
    let proxy = InterceptingProxy::start(ca, probe_fixtures()).await.expect("start the proxy");
    (proxy, dir, ca_path.to_string_lossy().into_owned())
}

async fn http_get(connector: &mut Connector, path: &str, log: &mut TestLog) -> Value {
    connector
        .request(
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "fixture.http_get", "arguments": {"path": path}}
            }),
            log,
        )
        .await
}

#[tokio::test]
async fn the_client_reaches_the_api_through_https_proxy_trusting_the_extra_ca() {
    let mut log = TestLog::new(SUITE, "through_proxy");
    let (proxy, _dir, ca_path) = proxy_with_ca().await;
    let proxy_url = proxy.proxy_url();
    let mut connector = Connector::start(
        &["fixture", "--mode", "read-only"],
        &[("HTTPS_PROXY", &proxy_url), ("SSL_CERT_FILE", &ca_path)],
    );
    let answer = http_get(&mut connector, "/v1/probe?limit=2", &mut log).await;
    connector.finish(&mut log).await;
    log.note(&format!(
        "connects: {:?}\nrequests: {:#?}",
        proxy.connects(),
        proxy.requests()
    ));

    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({"status": 200, "body": {"ok": true, "items": [1, 2]}})
    );
    assert_eq!(proxy.connects(), [format!("{FIXTURE_HOST}:443")]);
    let requests = proxy.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/v1/probe?limit=2");
    assert_eq!(request.header("host"), Some(FIXTURE_HOST));
    // The credential arrives as a bearer header value, where a broker
    // substitutes placeholders.
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {FIXTURE_BEARER}").as_str())
    );
}

#[tokio::test]
async fn without_the_extra_ca_the_intercepting_proxy_is_refused() {
    let mut log = TestLog::new(SUITE, "no_ca");
    let (proxy, _dir, _ca_path) = proxy_with_ca().await;
    let proxy_url = proxy.proxy_url();
    let mut connector = Connector::start(
        &["fixture", "--mode", "read-only"],
        &[("HTTPS_PROXY", &proxy_url)],
    );
    let answer = http_get(&mut connector, "/v1/probe?limit=2", &mut log).await;
    connector.finish(&mut log).await;
    log.note(&format!(
        "connects: {:?}\nrequests: {:#?}",
        proxy.connects(),
        proxy.requests()
    ));

    assert_eq!(answer["result"]["isError"], true, "{answer}");
    // The tunnel was opened, but the certificate was refused before any
    // request (or its bearer header) was written into it.
    assert_eq!(proxy.connects(), [format!("{FIXTURE_HOST}:443")]);
    assert!(proxy.requests().is_empty(), "{:#?}", proxy.requests());
}

#[tokio::test]
async fn only_https_proxy_routes_the_client_and_no_proxy_cannot_bypass_it() {
    let mut log = TestLog::new(SUITE, "proxy_vars");
    let (proxy, _dir, ca_path) = proxy_with_ca().await;
    let proxy_url = proxy.proxy_url();

    // HTTP_PROXY and ALL_PROXY are not read: with no HTTPS_PROXY the client
    // goes direct, and the fixture host resolves nowhere.
    let mut direct = Connector::start(
        &["fixture", "--mode", "read-only"],
        &[
            ("HTTP_PROXY", &proxy_url),
            ("ALL_PROXY", &proxy_url),
            ("SSL_CERT_FILE", &ca_path),
        ],
    );
    let answer = http_get(&mut direct, "/v1/probe?limit=2", &mut log).await;
    direct.finish(&mut log).await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert!(proxy.connects().is_empty(), "{:?}", proxy.connects());

    // NO_PROXY naming the host (or everything) does not take the client off
    // the proxy it was given; the lowercase spelling works too.
    for (var, no_proxy) in [("HTTPS_PROXY", "*"), ("https_proxy", FIXTURE_HOST)] {
        let mut proxied = Connector::start(
            &["fixture", "--mode", "read-only"],
            &[
                (var, &proxy_url),
                ("NO_PROXY", no_proxy),
                ("no_proxy", no_proxy),
                ("SSL_CERT_FILE", &ca_path),
            ],
        );
        let answer = http_get(&mut proxied, "/v1/probe?limit=2", &mut log).await;
        proxied.finish(&mut log).await;
        assert_eq!(
            answer["result"]["isError"], false,
            "{var} with NO_PROXY={no_proxy}: {answer}"
        );
    }
    log.note(&format!("connects: {:?}", proxy.connects()));
    assert_eq!(proxy.connects().len(), 2);
}

#[tokio::test]
async fn the_api_base_cannot_be_overridden_at_run_time() {
    let mut log = TestLog::new(SUITE, "no_override");
    let (proxy, _dir, ca_path) = proxy_with_ca().await;
    let proxy_url = proxy.proxy_url();
    // A server the override attempts point at: it must receive nothing.
    let decoy = ReplayServer::start(probe_fixtures()).await.expect("start the decoy");
    let decoy_url = decoy.base_url().to_string();
    let decoy_authority = decoy.base_url().authority().to_string();

    let mut env = vec![
        ("HTTPS_PROXY", proxy_url.as_str()),
        ("SSL_CERT_FILE", ca_path.as_str()),
    ];
    for var in [
        "AH_MCP_CONNECTOR_API_BASE",
        "AH_MCP_CONNECTOR_BASE_URL",
        "AH_CONNECTOR_API_BASE",
        "API_BASE_URL",
        "BASE_URL",
        "FIXTURE_API_BASE",
        "STRIPE_API_BASE",
    ] {
        env.push((var, decoy_url.as_str()));
    }
    let mut connector = Connector::start(&["fixture", "--mode", "read-only"], &env);
    let answer = http_get(&mut connector, "/v1/probe?limit=2", &mut log).await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");

    // A tool argument cannot name another authority either.
    for path in [
        format!("//{decoy_authority}/v1/probe?limit=2"),
        format!("{decoy_url}v1/probe?limit=2"),
        "/v1/../../probe".to_string(),
    ] {
        let refused = http_get(&mut connector, &path, &mut log).await;
        assert_eq!(refused["error"]["code"], -32602, "{path}: {refused}");
    }
    connector.finish(&mut log).await;
    log.note(&format!(
        "connects: {:?}\ndecoy requests: {:#?}",
        proxy.connects(),
        decoy.requests()
    ));

    assert_eq!(proxy.connects(), [format!("{FIXTURE_HOST}:443")]);
    assert!(
        decoy.requests().is_empty(),
        "the decoy was reached: {:#?}",
        decoy.requests()
    );
}

#[tokio::test]
async fn the_replay_server_answers_fixtures_records_requests_and_redirects_are_not_followed() {
    let mut log = TestLog::new(SUITE, "replay");
    let target = ReplayServer::start(probe_fixtures()).await.expect("start the redirect target");
    let fixtures = FixtureSet::from_json(
        &json!([
            {"method": "GET", "path": "/v1/balance", "body": {"available": 150}},
            {"method": "GET", "path": "/v1/moved", "status": 302,
             "headers": [["Location", format!("{}v1/probe?limit=2", target.base_url())]]}
        ])
        .to_string(),
    )
    .expect("parse the fixture file");
    let api = ReplayServer::start(fixtures).await.expect("start the API");
    let client = SaasHttpClient::new(
        ApiBase::test_override(api.base_url()),
        &HttpClientConfig::default(),
    )
    .expect("build the client");
    let connector = FixtureConnector::new(AccessMode::WriteGated, client);

    let call = |path: &str| {
        ToolCall::new(
            "fixture.http_get",
            json!({"path": path}).as_object().cloned().unwrap_or_default(),
        )
    };
    let balance = connector.call_tool(call("/v1/balance")).await.expect("balance");
    assert_eq!(
        balance.structured,
        json!({"status": 200, "body": {"available": 150}})
    );
    let missing = connector.call_tool(call("/v1/unknown")).await.expect("unmatched is a response");
    assert_eq!(missing.structured["status"], 404);
    let moved = connector.call_tool(call("/v1/moved")).await.expect("a redirect is a response");
    assert_eq!(moved.structured["status"], 302);
    log.note(&format!(
        "api: {:#?}\ntarget: {:#?}",
        api.requests(),
        target.requests()
    ));

    let paths: Vec<String> = api.requests().into_iter().map(|request| request.path).collect();
    assert_eq!(paths, ["/v1/balance", "/v1/unknown", "/v1/moved"]);
    assert!(api.requests().iter().all(|request| request.tunnel.is_none()));
    assert!(
        target.requests().is_empty(),
        "the redirect was followed: {:#?}",
        target.requests()
    );
}

/// A response body of exactly the documented 32 MiB is read whole, however
/// many reads it arrives in; one byte more is refused as too large instead of
/// being buffered (`SaasHttpClient::send_json`, whose limit
/// [`ah_mcp_connector::http::MAX_RESPONSE_BYTES`] documents 32 MiB). The
/// sizes are written out rather than taken from the crate, so that the test
/// checks the documented value and not whatever the crate holds.
#[tokio::test]
async fn a_response_of_exactly_the_limit_is_read_and_a_larger_one_is_refused() {
    use ah_mcp_connector::HttpError;

    const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
    let mut log = TestLog::new(SUITE, "response_limit");
    assert_eq!(
        ah_mcp_connector::http::MAX_RESPONSE_BYTES,
        MAX_RESPONSE_BYTES,
        "the exported limit is the documented 32 MiB"
    );
    // A JSON string body is its length plus the two quotes on the wire.
    let fixture = |path: &str, wire_bytes: usize| Fixture {
        method: "GET".into(),
        path: path.into(),
        status: 200,
        headers: vec![],
        body: Value::String("a".repeat(wire_bytes - 2)),
        request_body: None,
    };
    let api = ReplayServer::start(FixtureSet(vec![
        fixture("/exact", MAX_RESPONSE_BYTES),
        fixture("/over", MAX_RESPONSE_BYTES + 1),
    ]))
    .await
    .expect("start the API");
    let client = SaasHttpClient::new(
        ApiBase::test_override(api.base_url()),
        &HttpClientConfig::default(),
    )
    .expect("build the client");
    let get = |path: &str| client.request(reqwest::Method::GET, path).expect("a request");

    let exact = client.send_json(get("/exact")).await;
    log.note(&format!(
        "exact: {:?}",
        exact.as_ref().map(|response| response.status)
    ));
    let exact = exact.expect("a body of exactly the limit is read");
    assert_eq!(exact.status, 200);
    assert_eq!(
        exact.body.as_str().map(str::len),
        Some(MAX_RESPONSE_BYTES - 2)
    );

    let over = client.send_json(get("/over")).await;
    log.note(&format!(
        "over: {:?}",
        over.as_ref().map(|response| response.status)
    ));
    assert!(
        matches!(over, Err(HttpError::ResponseTooLarge)),
        "{:?}",
        over.map(|response| response.status)
    );
}

/// A transport failure's tool error says why: the client reports the whole
/// cause chain (`http::describe`), so when the intercepting proxy presents a
/// certificate the connector was not told to trust, the error names the
/// certificate, not just "error sending request".
#[tokio::test]
async fn a_refused_certificate_is_named_in_the_tool_error() {
    let mut log = TestLog::new(SUITE, "no_ca_reason");
    let (proxy, _dir, _ca_path) = proxy_with_ca().await;
    let proxy_url = proxy.proxy_url();
    let mut connector = Connector::start(
        &["fixture", "--mode", "read-only"],
        &[("HTTPS_PROXY", &proxy_url)],
    );
    let answer = http_get(&mut connector, "/v1/probe?limit=2", &mut log).await;
    connector.finish(&mut log).await;

    assert_eq!(answer["result"]["isError"], true, "{answer}");
    let error = answer["result"]["structuredContent"]["error"].as_str().unwrap_or_default();
    assert!(error.starts_with("request failed: "), "{answer}");
    assert!(
        error.contains("certificate"),
        "the TLS reason is named: {answer}"
    );
}
