// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hub outage never ends a device token; only the hub's answer does
//! (decision Q117, `specs/LLM-Request-Capture.md` § Remote proxy service,
//! "Hub outages"; fleet issue
//! `issues/2026-11-08-a-stalled-device-token-verifier-closes-the-capture-sessions-of-valid-tokens.org`).
//!
//! Each test runs the real `llm-api-proxy serve-remote` binary with
//! `--token-verifier server:<URL>`, a one-second positive cache and a
//! one-second revalidation interval, so an outage of a few seconds spans
//! several cache lapses and revalidation ticks. What the tests assert is
//! observed from outside the proxy: the status codes an agent's tunnel and a
//! new connection get, the capture session's files on disk
//! (`session.closed.json`), the proxy's own log, its `/status` document and
//! its `/metrics`.
//!
//! # Mocks
//!
//! - **Scripted hub** (`HubSim`): a loopback HTTP server that answers
//!   `POST /api/v1/llm-proxy/tokens/introspect` with the contract's own
//!   types (`ah_rest_api_contract::LlmProxyIntrospectionResponse`) from a
//!   table the test controls, and that the test can stop (the port refuses
//!   connections), stall (it reads the request and never answers, so the
//!   proxy's 10 s request timeout fires), make answer `500`, and recover on
//!   the same port. Justification: the real Agent Harbor server cannot be
//!   made to stall or fail on demand, and its shortest device-token lifetime
//!   is one hour, which the expiry test cannot wait for. The real server's
//!   introspection contract, revocation and caching are covered against the
//!   real server in `tests/server_introspection_verifier.rs`, which also
//!   runs a real-server outage through a severing relay.
//! - **Simulated provider** (`tests/support/remote_proxy.rs`): a loopback
//!   HTTPS server the proxy routes `api.anthropic.com` to. Justification:
//!   external determinism, no metered or credentialed calls.
//!
//! Every token here is a fake test value; each test checks that none of them
//! appears in the proxy's output (`RUST_LOG=trace`).

#[path = "support/remote_proxy.rs"]
mod support;

use std::collections::HashMap;
use std::sync::Mutex;

use ah_rest_api_contract::{
    LlmProxyInactiveReason, LlmProxyIntrospectionRequest, LlmProxyIntrospectionResponse,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use support::*;

const SERVICE_TOKEN: &str = "ahps_test_hub_outage_service_token";
const PLACEHOLDER: &str = "ah-proxy-managed";
const INTROSPECT_LINE: &str = "POST /api/v1/llm-proxy/tokens/introspect ";
/// The proxy's warning when it first accepts a token on its last good answer.
const OUTAGE_WARNING: &str = "the Agent Harbor server does not answer device token introspection";
/// The proxy's line when the server answers again after that.
const RECOVERY_LINE: &str = "the Agent Harbor server answers device token introspection again";
const VERIFIER_UNAVAILABLE: &str = "remote_proxy_token_verifier_unavailable";

/// How the scripted hub treats an introspection request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HubMode {
    /// Answer from the token table.
    Answer,
    /// Read the request and never answer (the connection ends when the mode
    /// changes or the proxy gives up).
    Stall,
    /// Answer `500`.
    Error,
    /// Answer every token `200 {"active": false, "reason": "suspended"}`:
    /// an inactive answer whose reason this proxy does not know (a newer
    /// hub). It is still the hub's answer that the token is not active.
    InactiveWithAnUnknownReason,
}

/// One device token the hub knows.
#[derive(Debug, Clone)]
struct HubToken {
    device_id: String,
    inactive: Option<LlmProxyInactiveReason>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
struct HubState {
    mode: HubMode,
    tokens: HashMap<String, HubToken>,
}

/// The scripted hub (module documentation, "Mocks").
struct HubSim {
    addr: SocketAddr,
    state: Arc<Mutex<HubState>>,
    /// Introspection requests received, whatever the mode.
    asks: Arc<AtomicUsize>,
    /// Introspection requests answered from the table.
    answered: Arc<AtomicUsize>,
    accept_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Bumped by [`HubSim::stop`]: every open connection ends on it.
    generation: tokio::sync::watch::Sender<u64>,
}

impl HubSim {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind hub");
        let addr = listener.local_addr().expect("hub addr");
        let hub = Self {
            addr,
            state: Arc::new(Mutex::new(HubState {
                mode: HubMode::Answer,
                tokens: HashMap::new(),
            })),
            asks: Arc::default(),
            answered: Arc::default(),
            accept_task: Mutex::new(None),
            generation: tokio::sync::watch::channel(0).0,
        };
        hub.serve(listener);
        hub
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Issue `token` to `device_id`, active, with an optional expiry.
    fn issue(&self, token: &str, device_id: &str, expires_at: Option<DateTime<Utc>>) {
        self.lock().tokens.insert(
            token.to_string(),
            HubToken {
                device_id: device_id.to_string(),
                inactive: None,
                expires_at,
            },
        );
    }

    fn revoke(&self, token: &str) {
        self.lock().tokens.get_mut(token).expect("issued token").inactive =
            Some(LlmProxyInactiveReason::Revoked);
    }

    fn set_mode(&self, mode: HubMode) {
        self.lock().mode = mode;
    }

    fn asks(&self) -> usize {
        self.asks.load(Ordering::SeqCst)
    }

    fn answered(&self) -> usize {
        self.answered.load(Ordering::SeqCst)
    }

    /// Stop the hub: its port refuses connections and every open connection
    /// ends, so no pooled connection outlives the outage.
    fn stop(&self) {
        if let Some(task) = self.accept_task.lock().expect("accept task").take() {
            task.abort();
        }
        self.generation.send_modify(|generation| *generation += 1);
    }

    /// Start the hub again on the same port, in `mode`.
    async fn restart(&self, mode: HubMode) {
        self.set_mode(mode);
        let socket = tokio::net::TcpSocket::new_v4().expect("hub socket");
        socket.set_reuseaddr(true).expect("SO_REUSEADDR");
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            match socket.bind(self.addr) {
                Ok(()) => break,
                Err(error) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "rebind the hub port: {error}"
                    );
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
        let listener = socket.listen(64).expect("hub listen");
        self.serve(listener);
    }

    fn serve(&self, listener: TcpListener) {
        let state = self.state.clone();
        let asks = self.asks.clone();
        let answered = self.answered.clone();
        let generation = self.generation.subscribe();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let mut stop = generation.clone();
                let current = *stop.borrow_and_update();
                let connection =
                    hub_connection(stream, state.clone(), asks.clone(), answered.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        () = connection => {}
                        _ = stop.wait_for(|generation| *generation != current) => {}
                    }
                });
            }
        });
        *self.accept_task.lock().expect("accept task") = Some(task);
    }
}

impl Drop for HubSim {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Serve one request on `stream` and close it.
async fn hub_connection(
    mut stream: TcpStream,
    state: Arc<Mutex<HubState>>,
    asks: Arc<AtomicUsize>,
    answered: Arc<AtomicUsize>,
) {
    let Some((head, body)) = read_request(&mut stream).await else {
        return;
    };
    let lock = || state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (status, reply) = if head.starts_with(INTROSPECT_LINE) {
        asks.fetch_add(1, Ordering::SeqCst);
        let authorized = head.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("authorization")
                    && value.trim() == format!("Bearer {SERVICE_TOKEN}")
            })
        });
        let mode = lock().mode;
        match mode {
            HubMode::Stall => {
                // Hold the request unanswered until the mode changes.
                while lock().mode == HubMode::Stall {
                    sleep(Duration::from_millis(50)).await;
                }
                return;
            }
            HubMode::Error => (500, json!({"error": "internal"}).to_string()),
            HubMode::Answer | HubMode::InactiveWithAnUnknownReason if !authorized => {
                (401, json!({"error": "unauthorized"}).to_string())
            }
            HubMode::InactiveWithAnUnknownReason => {
                answered.fetch_add(1, Ordering::SeqCst);
                (
                    200,
                    json!({"active": false, "reason": "suspended"}).to_string(),
                )
            }
            HubMode::Answer => {
                let request: LlmProxyIntrospectionRequest =
                    serde_json::from_slice(&body).expect("introspection request");
                let entry = lock().tokens.get(&request.token).cloned();
                answered.fetch_add(1, Ordering::SeqCst);
                let inactive = |reason| LlmProxyIntrospectionResponse {
                    active: false,
                    reason: Some(reason),
                    token_id: None,
                    device_id: None,
                    user_id: None,
                    org_id: None,
                    expires_at: None,
                };
                let response = match entry {
                    None => inactive(LlmProxyInactiveReason::Unknown),
                    Some(HubToken {
                        inactive: Some(reason),
                        ..
                    }) => inactive(reason),
                    Some(token) if token.expires_at.is_some_and(|at| at <= Utc::now()) => {
                        inactive(LlmProxyInactiveReason::Expired)
                    }
                    Some(token) => LlmProxyIntrospectionResponse {
                        active: true,
                        reason: None,
                        token_id: Some(format!("tok-{}", token.device_id)),
                        device_id: Some(token.device_id),
                        user_id: None,
                        org_id: None,
                        expires_at: token.expires_at,
                    },
                };
                (
                    200,
                    serde_json::to_string(&response).expect("introspection JSON"),
                )
            }
        }
    } else {
        // Registration pushes and limit observations: this hub takes none,
        // and the proxy retries them in the background.
        (503, json!({"error": "not served by this hub"}).to_string())
    };
    let response = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{reply}",
        reply.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The admin token of the proxies below.
const ADMIN_TOKEN: &str = "ahadm_hub_outage_admin_token_0001";

/// A proxy verifying tokens with `hub`, with the admin surface open to
/// [`ADMIN_TOKEN`].
async fn start_proxy(
    work: &Path,
    hub: &HubSim,
    provider: &ProviderSim,
    log: &mut TestLog,
) -> (ProxySetup, ProxyProcess) {
    let service_file = work.join("service-token");
    std::fs::write(&service_file, format!("{SERVICE_TOKEN}\n")).expect("write service token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
    }
    let mut setup = ProxySetup::new(work).await.with_provider(provider);
    setup.token_verifier_args = Some(
        [
            "--token-verifier",
            &format!("server:{}", hub.url()),
            "--server-service-token-file",
            &service_file.display().to_string(),
            "--token-cache-ttl",
            "1",
            "--token-revalidate-interval",
            "1",
        ]
        .map(str::to_string)
        .to_vec(),
    );
    let admin_file = work.join("admin-token");
    std::fs::write(&admin_file, format!("{ADMIN_TOKEN}\n")).expect("write admin token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&admin_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
    }
    setup.extra_args.extend([
        "--admin-token-file".to_string(),
        admin_file.display().to_string(),
    ]);
    let proxy = setup.start(log, "hub-outage").await;
    (setup, proxy)
}

/// Open a Claude capture session with `token`; its `Proxy-Authorization`
/// value and its directory.
async fn open_session(
    setup: &ProxySetup,
    proxy: &ProxyProcess,
    ca_pem: &str,
    token: &str,
    name: &str,
) -> (String, PathBuf) {
    let response = open_capture_session(
        proxy.addr(),
        ca_pem,
        token,
        &json!({"ah_session_id": name, "agent": "claude"}),
    )
    .await;
    assert_eq!(
        response.status,
        201,
        "capture session {name}: {}",
        response.body_text()
    );
    let id = capture_session_id(&response);
    (
        basic(&id, token),
        setup.state_dir.join("capture-sessions").join(id),
    )
}

/// A base-URL request to the simulated provider with `auth`.
async fn provider_request(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    fetch(
        proxy.addr(),
        ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(auth),
            r#"{"model":"test-model","messages":[]}"#,
        ),
    )
    .await
}

/// `GET /.well-known/agent-harbor/<route>` with the admin token.
async fn admin(proxy: &ProxyProcess, ca_pem: &str, route: &str) -> HttpResponse {
    fetch(
        proxy.addr(),
        ca_pem,
        &format!(
            "GET /.well-known/agent-harbor/{route} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n\
             authorization: Bearer {ADMIN_TOKEN}\r\n\r\n"
        ),
    )
    .await
}

/// The status document's `verifier` object.
async fn verifier_status(proxy: &ProxyProcess, ca_pem: &str, log: &mut TestLog) -> Value {
    let response = admin(proxy, ca_pem, "status").await;
    log.check(response.status == 200, "the status document answers 200");
    let status = fetch_json(&response);
    log.line(format!("status verifier: {}", status["verifier"]));
    status["verifier"].clone()
}

/// The value of the unlabelled metric `name` (`ah_llm_proxy_` prefix added).
fn metric(metrics: &str, name: &str) -> Option<f64> {
    let name = format!("ah_llm_proxy_{name}");
    metrics.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.trim().parse().ok()).flatten()
    })
}

/// Wait until `condition` holds, polling every 100 ms.
async fn wait_until(
    log: &mut TestLog,
    proxy: &ProxyProcess,
    what: &str,
    condition: impl Fn() -> bool,
) {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while !condition() {
        if tokio::time::Instant::now() > deadline {
            log.line(proxy.output());
            log.fail(format!("timed out waiting for {what}"));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// One request inside an open tunnel that must be served.
async fn served_in_tunnel(
    tunnel: &mut h2::client::SendRequest<bytes::Bytes>,
    provider: &mut ProviderSim,
    log: &mut TestLog,
    when: &str,
) {
    let (status, body) = h2_post(tunnel, PROVIDER_HOST, PLACEHOLDER, "{}").await;
    log.line(format!("in-tunnel {when}: {status} {body}"));
    assert_eq!(status, 200, "the open tunnel serves {when}: {body}");
    provider.next_request(log).await;
}

fn assert_no_secrets(output: &str, tokens: &[&str]) {
    for secret in tokens.iter().chain([&SERVICE_TOKEN]) {
        assert!(
            !output.contains(secret),
            "a token appeared in the proxy output"
        );
    }
}

/// (a) and (c): an outage much longer than the cache TTL (the hub stopped,
/// then stalling past the proxy's request timeout, then answering `500`)
/// keeps serving a token the hub accepted before, closes no session, and
/// the same session serves once the hub recovers; a token the proxy never
/// had a good answer for is refused `503` with the named cause.
#[tokio::test]
async fn a_hub_outage_keeps_serving_a_known_good_token_and_closes_no_session() {
    let mut log =
        TestLog::new("a_hub_outage_keeps_serving_a_known_good_token_and_closes_no_session");
    let known = "ahpx_test_hub_outage_known_token";
    let never = "ahpx_test_hub_outage_never_seen_token";
    let hub = HubSim::start().await;
    hub.issue(known, "0123456789abcdef0123456789abcdef", None);
    // Active on the hub, but never presented before the outage.
    hub.issue(never, "fedcba9876543210fedcba9876543210", None);
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();

    let (auth, session_dir) = open_session(&setup, &proxy, &ca_pem, known, "outage-a").await;
    let mut tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &auth).await;
    served_in_tunnel(
        &mut tunnel,
        &mut provider,
        &mut log,
        "while the hub answers",
    )
    .await;
    // Taken now, checked after the first outage phase: the service a
    // session gets is the property under test, the report comes second.
    let before = verifier_status(&proxy, &ca_pem, &mut log).await;

    // Outage 1: the hub is stopped (its port refuses connections) for five
    // cache TTLs and revalidation ticks.
    hub.stop();
    for second in 1..=5 {
        sleep(Duration::from_secs(1)).await;
        served_in_tunnel(
            &mut tunnel,
            &mut provider,
            &mut log,
            &format!("{second} s into the hub's stop"),
        )
        .await;
    }
    assert_eq!(before["last_good_tokens"], 1, "{before}");
    assert_eq!(before["stale_acceptances"], 0, "{before}");
    assert!(before["unanswered_since"].is_null(), "{before}");
    // A new CONNECT and a new capture session of the known token are
    // admitted on its last good answer.
    let mut second_tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &auth).await;
    served_in_tunnel(
        &mut second_tunnel,
        &mut provider,
        &mut log,
        "in a new tunnel, hub stopped",
    )
    .await;
    let (second_auth, second_dir) =
        open_session(&setup, &proxy, &ca_pem, known, "outage-a-new").await;
    // (c) A token the proxy never had a good answer for is refused, naming
    // the cause, at every entry point.
    let refused = provider_request(&proxy, &ca_pem, &bearer(never)).await;
    log.line(format!(
        "never-seen token: {} {}",
        refused.status,
        refused.body_text()
    ));
    assert_eq!(refused.status, 503, "{}", refused.body_text());
    assert_eq!(
        error_code(&refused),
        VERIFIER_UNAVAILABLE,
        "{}",
        refused.body_text()
    );
    let refused_session = open_capture_session(
        proxy.addr(),
        &ca_pem,
        never,
        &json!({"ah_session_id": "never", "agent": "claude"}),
    )
    .await;
    assert_eq!(
        refused_session.status,
        503,
        "{}",
        refused_session.body_text()
    );
    assert_eq!(error_code(&refused_session), VERIFIER_UNAVAILABLE);
    let (status, head, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&bearer(never)),
    )
    .await;
    assert_eq!(status, 503, "{head}");

    let during = verifier_status(&proxy, &ca_pem, &mut log).await;
    assert!(
        during["stale_acceptances"].as_u64().unwrap_or(0) >= 2,
        "admissions and rechecks answered from the last good answer: {during}"
    );
    assert_eq!(during["last_good_tokens"], 1, "{during}");
    assert!(
        during["unanswered_since"].as_str().is_some(),
        "the outage is reported: {during}"
    );
    let metrics = admin(&proxy, &ca_pem, "metrics").await.body_text();
    assert!(
        metric(&metrics, "token_verifier_stale_acceptances_total").unwrap_or(0.0) >= 2.0,
        "{metrics}"
    );
    assert_eq!(
        metric(&metrics, "token_verifier_last_good_tokens"),
        Some(1.0),
        "{metrics}"
    );

    // Outage 2: the hub is back on its port but stalls every introspection
    // past the proxy's 10 s request timeout.
    hub.restart(HubMode::Stall).await;
    let stalled_from = hub.asks();
    wait_until(
        &mut log,
        &proxy,
        "an introspection to reach the stalled hub",
        || hub.asks() > stalled_from,
    )
    .await;
    served_in_tunnel(&mut tunnel, &mut provider, &mut log, "while the hub stalls").await;
    // A new tunnel waits out the stalled introspection, then is admitted.
    let mut stalled_tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &second_auth).await;
    served_in_tunnel(
        &mut stalled_tunnel,
        &mut provider,
        &mut log,
        "in a tunnel opened during the stall",
    )
    .await;

    // Outage 3: the hub answers 500.
    hub.set_mode(HubMode::Error);
    let erroring_from = hub.asks();
    wait_until(&mut log, &proxy, "an introspection answered 500", || {
        hub.asks() > erroring_from + 1
    })
    .await;
    served_in_tunnel(
        &mut tunnel,
        &mut provider,
        &mut log,
        "while the hub answers 500",
    )
    .await;
    let refused = provider_request(&proxy, &ca_pem, &bearer(never)).await;
    assert_eq!(refused.status, 503, "{}", refused.body_text());
    assert_eq!(error_code(&refused), VERIFIER_UNAVAILABLE);

    // No session was closed at any point.
    for dir in [&session_dir, &second_dir] {
        assert!(
            dir.join("session.json").exists(),
            "{} is open",
            dir.display()
        );
        assert!(
            !dir.join("session.closed.json").exists(),
            "an outage closed {}",
            dir.display()
        );
    }
    let output = proxy.output();
    assert!(
        !output.contains("closed capture session"),
        "no capture session was closed during the outage"
    );

    // Recovery: the same sessions serve, without a restart.
    hub.set_mode(HubMode::Answer);
    let answered_from = hub.answered();
    wait_until(&mut log, &proxy, "the hub to answer again", || {
        hub.answered() > answered_from
    })
    .await;
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    let after = loop {
        let after = verifier_status(&proxy, &ca_pem, &mut log).await;
        if after["unanswered_since"].is_null() {
            break after;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the outage never ended: {after}"
        );
        sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(after["last_good_tokens"], 1, "{after}");
    served_in_tunnel(
        &mut tunnel,
        &mut provider,
        &mut log,
        "after the hub recovered",
    )
    .await;
    let mut recovered_tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &auth).await;
    served_in_tunnel(
        &mut recovered_tunnel,
        &mut provider,
        &mut log,
        "in a new tunnel after recovery",
    )
    .await;
    // The token the proxy never accepted works as soon as the hub answers.
    let (never_auth, _) = open_session(&setup, &proxy, &ca_pem, never, "never-after").await;
    let served = provider_request(&proxy, &ca_pem, &never_auth).await;
    assert_eq!(served.status, 200, "{}", served.body_text());
    provider.next_request(&mut log).await;

    let output = proxy.output();
    assert_eq!(
        output.matches(OUTAGE_WARNING).count(),
        1,
        "one warning for one outage"
    );
    assert!(output.contains(RECOVERY_LINE), "the recovery is logged");
    assert!(!output.contains("closed capture session"));
    assert_no_secrets(&output, &[known, never]);
}

/// (b): a hub answer of revoked still ends the token, its sessions closed and
/// its connections refused `401`, both while the hub answers throughout and
/// when the hub comes back from an outage answering inactive; the
/// rejection drops the last good answer, so a later outage does not revive
/// the token.
#[tokio::test]
async fn a_hub_answer_of_revoked_ends_the_token_before_and_after_an_outage() {
    let mut log = TestLog::new("a_hub_answer_of_revoked_ends_the_token_before_and_after_an_outage");
    let first = "ahpx_test_hub_outage_revoked_first";
    let second = "ahpx_test_hub_outage_revoked_second";
    let hub = HubSim::start().await;
    hub.issue(first, "11111111111111111111111111111111", None);
    hub.issue(second, "22222222222222222222222222222222", None);
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();

    // Revoked while the hub answers.
    let (first_auth, first_dir) = open_session(&setup, &proxy, &ca_pem, first, "revoked-1").await;
    let mut first_tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &first_auth).await;
    served_in_tunnel(
        &mut first_tunnel,
        &mut provider,
        &mut log,
        "before the revocation",
    )
    .await;
    hub.revoke(first);
    wait_until(
        &mut log,
        &proxy,
        "the revoked token's session to close",
        || first_dir.join("session.closed.json").exists(),
    )
    .await;
    let (status, body) = h2_post(&mut first_tunnel, PROVIDER_HOST, PLACEHOLDER, "{}").await;
    assert_eq!(status, 502, "{body}");
    assert!(
        body.contains("remote_proxy_capture_session_expired"),
        "{body}"
    );
    let (status, head, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&first_auth),
    )
    .await;
    assert_eq!(status, 401, "{head}");

    // Revoked during an outage, seen when the hub comes back.
    let (second_auth, second_dir) =
        open_session(&setup, &proxy, &ca_pem, second, "revoked-2").await;
    let mut second_tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &second_auth).await;
    served_in_tunnel(
        &mut second_tunnel,
        &mut provider,
        &mut log,
        "before the outage",
    )
    .await;
    hub.stop();
    sleep(Duration::from_secs(3)).await;
    served_in_tunnel(
        &mut second_tunnel,
        &mut provider,
        &mut log,
        "during the outage",
    )
    .await;
    assert!(!second_dir.join("session.closed.json").exists());
    hub.revoke(second);
    hub.restart(HubMode::Answer).await;
    wait_until(
        &mut log,
        &proxy,
        "the session revoked during the outage to close",
        || second_dir.join("session.closed.json").exists(),
    )
    .await;
    let (status, body) = h2_post(&mut second_tunnel, PROVIDER_HOST, PLACEHOLDER, "{}").await;
    assert_eq!(status, 502, "{body}");
    assert!(
        body.contains("remote_proxy_capture_session_expired"),
        "{body}"
    );
    let refused = provider_request(&proxy, &ca_pem, &second_auth).await;
    assert_eq!(refused.status, 401, "{}", refused.body_text());
    assert!(
        refused.body_text().contains("revoked"),
        "{}",
        refused.body_text()
    );

    // The rejection dropped the last good answer: in a new outage the token
    // is not accepted on it.
    let status = verifier_status(&proxy, &ca_pem, &mut log).await;
    assert_eq!(status["last_good_tokens"], 0, "{status}");
    hub.stop();
    let refused = provider_request(&proxy, &ca_pem, &second_auth).await;
    log.line(format!(
        "revoked token in a later outage: {} {}",
        refused.status,
        refused.body_text()
    ));
    assert_eq!(refused.status, 503, "{}", refused.body_text());
    assert_eq!(error_code(&refused), VERIFIER_UNAVAILABLE);
    assert!(
        provider.drain().is_empty(),
        "nothing revoked reached the provider"
    );
    assert_no_secrets(&proxy.output(), &[first, second]);
}

/// An introspection result that says `active: false` is the hub's answer
/// even when its `reason` is one this proxy does not know (a newer hub):
/// it ends the token (`401`, its session closed, its last good answer
/// dropped), and is never mistaken for a hub that does not answer, which
/// would keep the token working on its last good answer.
#[tokio::test]
async fn an_inactive_answer_with_an_unknown_reason_still_ends_the_token() {
    let mut log = TestLog::new("an_inactive_answer_with_an_unknown_reason_still_ends_the_token");
    let token = "ahpx_test_hub_outage_unknown_reason_token";
    let hub = HubSim::start().await;
    hub.issue(token, "33333333333333333333333333333333", None);
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();

    let (auth, dir) = open_session(&setup, &proxy, &ca_pem, token, "unknown-reason").await;
    let mut tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &auth).await;
    served_in_tunnel(&mut tunnel, &mut provider, &mut log, "while active").await;
    let answered = hub.answered();
    hub.set_mode(HubMode::InactiveWithAnUnknownReason);
    wait_until(
        &mut log,
        &proxy,
        "the inactive answer to close the session",
        || dir.join("session.closed.json").exists(),
    )
    .await;
    assert!(hub.answered() > answered, "the hub answered");
    let (status, body) = h2_post(&mut tunnel, PROVIDER_HOST, PLACEHOLDER, "{}").await;
    assert_eq!(status, 502, "{body}");
    let refused = provider_request(&proxy, &ca_pem, &auth).await;
    log.line(format!(
        "after the inactive answer: {} {}",
        refused.status,
        refused.body_text()
    ));
    assert_eq!(refused.status, 401, "{}", refused.body_text());
    let status = verifier_status(&proxy, &ca_pem, &mut log).await;
    assert_eq!(status["last_good_tokens"], 0, "{status}");
    assert_eq!(status["stale_acceptances"], 0, "{status}");

    // No last good answer is left for a later outage to fall back to.
    hub.stop();
    let refused = provider_request(&proxy, &ca_pem, &auth).await;
    assert_eq!(refused.status, 503, "{}", refused.body_text());
    assert_eq!(error_code(&refused), VERIFIER_UNAVAILABLE);
    assert!(
        !file_digests(&setup).contains(&digest(token)),
        "the ended token is not in the answers file"
    );
    assert!(
        provider.drain().is_empty(),
        "nothing reached the provider after the answer"
    );
    assert_no_secrets(&proxy.output(), &[token]);
}

/// (d): the expiry the hub's last good answer carried is the hub's own
/// answer: during an outage the token serves until then and is refused as
/// expired, its sessions closed, after it.
#[tokio::test]
async fn an_expiry_the_hub_gave_is_honoured_during_an_outage() {
    let mut log = TestLog::new("an_expiry_the_hub_gave_is_honoured_during_an_outage");
    let token = "ahpx_test_hub_outage_expiring_token";
    let hub = HubSim::start().await;
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();
    let expires_at = Utc::now() + chrono::Duration::seconds(8);
    hub.issue(token, "33333333333333333333333333333333", Some(expires_at));

    let (auth, dir) = open_session(&setup, &proxy, &ca_pem, token, "expiring").await;
    let mut tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &auth).await;
    served_in_tunnel(
        &mut tunnel,
        &mut provider,
        &mut log,
        "while the hub answers",
    )
    .await;
    hub.stop();
    sleep(Duration::from_secs(3)).await;
    assert!(
        Utc::now() < expires_at,
        "the test host is too slow for this timing"
    );
    served_in_tunnel(
        &mut tunnel,
        &mut provider,
        &mut log,
        "in the outage, before the expiry",
    )
    .await;
    assert!(
        !dir.join("session.closed.json").exists(),
        "closed before its expiry"
    );

    wait_until(
        &mut log,
        &proxy,
        "the expired token's session to close",
        || dir.join("session.closed.json").exists(),
    )
    .await;
    assert!(
        Utc::now() >= expires_at,
        "closed before the expiry the hub gave"
    );
    let (status, body) = h2_post(&mut tunnel, PROVIDER_HOST, PLACEHOLDER, "{}").await;
    assert_eq!(status, 502, "{body}");
    let refused = provider_request(&proxy, &ca_pem, &auth).await;
    assert_eq!(refused.status, 401, "{}", refused.body_text());
    assert!(
        refused.body_text().contains("expired"),
        "{}",
        refused.body_text()
    );
    assert_eq!(
        hub.asks(),
        hub.answered(),
        "the hub was down: nothing else was asked"
    );
    assert_no_secrets(&proxy.output(), &[token]);
}

// ---------------------------------------------------------------------------
// The last good answers across restarts (`device-token-answers.json`)
// ---------------------------------------------------------------------------

/// The file the proxy keeps its last good answers in.
fn answers_file(setup: &ProxySetup) -> PathBuf {
    setup.state_dir.join("device-token-answers.json")
}

/// The digests the answers file lists (empty when it is absent or unusable).
fn file_digests(setup: &ProxySetup) -> Vec<String> {
    std::fs::read(answers_file(setup))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|document| document["answers"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|answer| answer["token_sha256"].as_str().map(str::to_string))
        .collect()
}

fn digest(token: &str) -> String {
    DeviceToken::new(token).sha256_hex()
}

/// Wait until the answers file lists `token` (`listed`) or does not.
async fn wait_for_file(
    log: &mut TestLog,
    proxy: &ProxyProcess,
    setup: &ProxySetup,
    token: &str,
    listed: bool,
) {
    let wanted = digest(token);
    let what = if listed {
        "the answers file to list the token"
    } else {
        "the answers file to drop the token"
    };
    wait_until(log, proxy, what, || {
        file_digests(setup).contains(&wanted) == listed
    })
    .await;
}

/// Stop a proxy process and wait for it to exit.
fn stop_proxy(mut proxy: ProxyProcess) -> String {
    let _ = proxy.child.kill();
    let _ = proxy.child.wait();
    proxy.output()
}

/// Lines of a capture session's request log.
fn captured_requests(session_dir: &Path) -> usize {
    std::fs::read_to_string(session_dir.join("requests.jsonl"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// (e) and (f): a proxy restarted during an outage serves a token the hub
/// accepted before the restart, at admission and in its existing capture
/// session, which records the request; a token the hub answered revoked
/// before the restart is not resurrected by the file.
#[tokio::test]
async fn a_restart_during_an_outage_serves_known_good_tokens_and_not_revoked_ones() {
    let mut log =
        TestLog::new("a_restart_during_an_outage_serves_known_good_tokens_and_not_revoked_ones");
    let known = "ahpx_test_hub_outage_restart_known";
    let revoked = "ahpx_test_hub_outage_restart_revoked";
    let hub = HubSim::start().await;
    hub.issue(known, "44444444444444444444444444444444", None);
    hub.issue(revoked, "55555555555555555555555555555555", None);
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();

    let (known_auth, known_dir) =
        open_session(&setup, &proxy, &ca_pem, known, "restart-known").await;
    let (revoked_auth, revoked_dir) =
        open_session(&setup, &proxy, &ca_pem, revoked, "restart-revoked").await;
    for auth in [&known_auth, &revoked_auth] {
        let served = provider_request(&proxy, &ca_pem, auth).await;
        assert_eq!(served.status, 200, "{}", served.body_text());
        provider.next_request(&mut log).await;
    }
    wait_for_file(&mut log, &proxy, &setup, known, true).await;
    wait_for_file(&mut log, &proxy, &setup, revoked, true).await;

    // The hub answers revoked at the token's next use; the removal reaches
    // the file.
    hub.revoke(revoked);
    let refused = provider_request(&proxy, &ca_pem, &revoked_auth).await;
    assert_eq!(refused.status, 401, "{}", refused.body_text());
    wait_until(
        &mut log,
        &proxy,
        "the revoked token's session to close",
        || revoked_dir.join("session.closed.json").exists(),
    )
    .await;
    wait_for_file(&mut log, &proxy, &setup, revoked, false).await;
    assert!(file_digests(&setup).contains(&digest(known)));

    // The hub goes down, then the proxy restarts.
    hub.stop();
    let first_output = stop_proxy(proxy);
    let proxy = setup.start(&mut log, "hub-outage-restarted").await;
    let status = verifier_status(&proxy, &ca_pem, &mut log).await;
    assert_eq!(
        status["last_good_tokens"], 1,
        "the file was loaded: {status}"
    );

    // (e) The existing session serves, in a new tunnel and by base URL, and
    // its capture log records the requests.
    let captured_before = captured_requests(&known_dir);
    let mut tunnel = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &known_auth).await;
    served_in_tunnel(
        &mut tunnel,
        &mut provider,
        &mut log,
        "after the restart, hub down",
    )
    .await;
    let served = provider_request(&proxy, &ca_pem, &known_auth).await;
    assert_eq!(served.status, 200, "{}", served.body_text());
    provider.next_request(&mut log).await;
    wait_until(
        &mut log,
        &proxy,
        "the session's capture log to record both requests",
        || captured_requests(&known_dir) >= captured_before + 2,
    )
    .await;
    // A new capture session of the same token is admitted too.
    open_session(&setup, &proxy, &ca_pem, known, "restart-known-new").await;

    // (f) The revoked token is not resurrected: no last good answer, so the
    // unreachable hub leaves it refused with the named cause.
    let refused = provider_request(&proxy, &ca_pem, &bearer(revoked)).await;
    log.line(format!(
        "revoked token after the restart: {} {}",
        refused.status,
        refused.body_text()
    ));
    assert_eq!(refused.status, 503, "{}", refused.body_text());
    assert_eq!(error_code(&refused), VERIFIER_UNAVAILABLE);
    let (status, head, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&revoked_auth),
    )
    .await;
    assert_ne!(
        status, 200,
        "the revoked token's session is not served: {head}"
    );
    assert!(
        provider.drain().is_empty(),
        "nothing revoked reached the provider"
    );
    assert_no_secrets(&first_output, &[known, revoked]);
    assert_no_secrets(&proxy.output(), &[known, revoked]);
}

/// Write an answers file by hand.
fn write_answers(setup: &ProxySetup, answers: &[(&str, &str, Option<DateTime<Utc>>)]) {
    let document = json!({
        "format": "ah-device-token-answers/v1",
        "answers": answers.iter().map(|(token, device, expires_at)| json!({
            "token_sha256": digest(token),
            "device_id": device,
            "expires_at": expires_at,
            "accepted_at": Utc::now(),
        })).collect::<Vec<_>>(),
    });
    let path = answers_file(setup);
    std::fs::write(&path, document.to_string()).expect("write answers file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

/// (g): an entry whose expiry has passed is not loaded; a current one is.
#[tokio::test]
async fn an_expired_answer_is_not_loaded_at_start() {
    let mut log = TestLog::new("an_expired_answer_is_not_loaded_at_start");
    let current = "ahpx_test_hub_outage_loaded_current";
    let expired = "ahpx_test_hub_outage_loaded_expired";
    let hub = HubSim::start().await;
    hub.stop();
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    // A first start creates the state directory; the file is then written
    // while no proxy runs.
    let (setup, proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();
    stop_proxy(proxy);
    write_answers(
        &setup,
        &[
            (
                current,
                "66666666666666666666666666666666",
                Some(Utc::now() + chrono::Duration::days(1)),
            ),
            (
                expired,
                "77777777777777777777777777777777",
                Some(Utc::now() - chrono::Duration::seconds(5)),
            ),
        ],
    );
    let proxy = setup.start(&mut log, "hub-outage-loaded").await;
    let status = verifier_status(&proxy, &ca_pem, &mut log).await;
    assert_eq!(
        status["last_good_tokens"], 1,
        "only the current entry loads: {status}"
    );

    let (auth, _) = open_session(&setup, &proxy, &ca_pem, current, "loaded-current").await;
    let served = provider_request(&proxy, &ca_pem, &auth).await;
    assert_eq!(served.status, 200, "{}", served.body_text());
    provider.next_request(&mut log).await;
    let refused = provider_request(&proxy, &ca_pem, &bearer(expired)).await;
    log.line(format!(
        "expired entry: {} {}",
        refused.status,
        refused.body_text()
    ));
    assert_eq!(refused.status, 503, "{}", refused.body_text());
    assert_eq!(error_code(&refused), VERIFIER_UNAVAILABLE);
    assert!(
        !proxy.output().contains(&digest(expired)),
        "the dropped entry is logged without its digest"
    );
}

/// (h): the file is `0600` and holds no token; a symlink, a group- and
/// world-readable file and a corrupt file are each not loaded, never stop
/// the start, and are replaced by a fresh `0600` file at the next write.
#[cfg(unix)]
#[tokio::test]
async fn the_answers_file_is_owner_only_names_no_token_and_survives_bad_files() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log =
        TestLog::new("the_answers_file_is_owner_only_names_no_token_and_survives_bad_files");
    let tokens = [
        "ahpx_test_hub_outage_file_first",
        "ahpx_test_hub_outage_file_symlink",
        "ahpx_test_hub_outage_file_mode",
        "ahpx_test_hub_outage_file_corrupt",
    ];
    let hub = HubSim::start().await;
    for (index, token) in tokens.iter().enumerate() {
        hub.issue(token, &format!("{index:032x}"), None);
    }
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, mut proxy) = start_proxy(work.path(), &hub, &provider, &mut log).await;
    let ca_pem = setup.ca_pem();
    let path = answers_file(&setup);

    let (auth, _) = open_session(&setup, &proxy, &ca_pem, tokens[0], "file-first").await;
    assert_eq!(provider_request(&proxy, &ca_pem, &auth).await.status, 200);
    provider.next_request(&mut log).await;
    wait_for_file(&mut log, &proxy, &setup, tokens[0], true).await;
    let check_file = |label: &str| {
        let metadata = std::fs::symlink_metadata(&path).expect("answers file");
        assert!(metadata.file_type().is_file(), "{label}: a regular file");
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "{label}: mode 0600"
        );
        let bytes = std::fs::read(&path).expect("read answers file");
        let text = String::from_utf8_lossy(&bytes);
        for token in tokens {
            assert!(!text.contains(token), "{label}: the file holds a raw token");
        }
        let document: Value = serde_json::from_slice(&bytes).expect("answers JSON");
        assert_eq!(document["format"], "ah-device-token-answers/v1", "{label}");
    };
    check_file("first write");

    // Each bad file in turn: the proxy restarts on it, loads nothing from it,
    // and its next write replaces it.
    let decoy = work.path().join("decoy-answers.json");
    for (round, token) in tokens.iter().enumerate().skip(1) {
        stop_proxy(proxy);
        let label = match round {
            1 => {
                let real = std::fs::read(&path).expect("read");
                std::fs::write(&decoy, &real).expect("write decoy");
                std::fs::set_permissions(&decoy, std::fs::Permissions::from_mode(0o600))
                    .expect("chmod decoy");
                std::fs::remove_file(&path).expect("remove");
                std::os::unix::fs::symlink(&decoy, &path).expect("symlink");
                "a symlink"
            }
            2 => {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                    .expect("chmod 0644");
                "a 0644 file"
            }
            _ => {
                std::fs::write(&path, b"{ not json").expect("corrupt");
                "a corrupt file"
            }
        };
        let decoy_before = std::fs::read(&decoy).ok();
        proxy = setup.start(&mut log, &format!("hub-outage-file-{round}")).await;
        let status = verifier_status(&proxy, &ca_pem, &mut log).await;
        assert_eq!(
            status["last_good_tokens"], 0,
            "{label} is not loaded: {status}"
        );
        let (auth, _) =
            open_session(&setup, &proxy, &ca_pem, token, &format!("file-{round}")).await;
        assert_eq!(provider_request(&proxy, &ca_pem, &auth).await.status, 200);
        provider.next_request(&mut log).await;
        wait_for_file(&mut log, &proxy, &setup, token, true).await;
        check_file(label);
        assert_eq!(
            std::fs::read(&decoy).ok(),
            decoy_before,
            "{label}: the write never went through a symlink"
        );
    }
    assert_no_secrets(&proxy.output(), &tokens);
}
