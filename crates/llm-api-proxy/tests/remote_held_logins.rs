// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Held rotating logins on the remote proxy (`specs/Remote-LLM-Proxy-Held-Logins.md`
//! § Planned Changes, "Single-holder ownership of rotating logins",
//! § Verification items 1-3, and the Q10 refusal that stays for logins this
//! host does not hold).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port, with its own state directory and a real
//! temporary `ah-credentials` registry (`--credentials-dir`) whose held
//! accounts carry a holder record naming this host's vault device id
//! (`vault/this-device.json` in the same directory). Devices are test clients
//! with their own device tokens: TLS to the listener, a capture session, then
//! `CONNECT` tunnels (HTTP/1.1 per request, or one long-lived HTTP/2 tunnel)
//! carrying model requests with the placeholder credential.
//!
//! # Mocks
//!
//! - **Rotating provider simulator** (`support/rotating_provider.rs`): a
//!   loopback HTTPS server reached through `--route` for `chatgpt.com`,
//!   `api.x.ai` and the token endpoint hosts `auth.openai.com` and
//!   `auth.x.ai`, trusted through `--upstream-ca-cert`. It implements
//!   refresh-token rotation with reuse detection (a retired token revokes the
//!   family), short access-token lifetimes and injected failures.
//!   Justification: the real token endpoints cannot be driven to reuse
//!   detection, a `5xx` or a hang on demand, and no test may present a token
//!   to a real provider.
//! - **Static device-token verifier** (`--device-tokens`), as in the other
//!   remote-proxy tests.
//!
//! Every token and account here is a fake test value. Nothing reads or
//! writes this host's real `~/.codex` or `~/.grok`.

#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use rotating_provider::*;
use support::*;

/// The vault device id of the simulated proxy host.
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
/// Another vault device.
const OTHER_DEVICE: &str = "ffeeddccbbaa99887766554433221100";
const SECOND_TOKEN: &str = "ahpx_test_second_device_token_0003";
const SECOND_DEVICE_ID: &str = "test-device-2";
const PLACEHOLDER: &str = "ah-proxy-managed";
const CODEX_HOST: &str = "chatgpt.com";
const GROK_HOST: &str = "api.x.ai";
const CODEX_PATH: &str = "/backend-api/codex/responses";
const GROK_PATH: &str = "/v1/chat/completions";
const BODY: &str = r#"{"model":"test-model","input":"hi"}"#;

// ---------------------------------------------------------------------------
// Setup
// ---------------------------------------------------------------------------

fn credentials_config(setup: &ProxySetup) -> ah_credentials::CredentialsConfig {
    ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    }
}

/// A proxy setup routed to `sim`, on a host whose vault device id is
/// [`THIS_DEVICE`], with a second device token.
async fn held_setup(work: &Path, sim: &RotatingProviderSim) -> ProxySetup {
    let mut setup = ProxySetup::new(work).await;
    setup.routes.extend(sim.route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    setup.add_device_token(SECOND_TOKEN, SECOND_DEVICE_ID);
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        serde_json::json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");
    setup
}

/// Store `login` as `name` and record `holder` (if any) as its holder.
async fn add_login(
    setup: &ProxySetup,
    agent: ah_credentials::AgentSoftware,
    name: &str,
    login: serde_json::Value,
    holder: Option<&str>,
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
    entry.holder = holder.map(|device| ah_credentials::HolderRecord::new(device, ""));
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
}

async fn entry(setup: &ProxySetup, name: &str) -> ah_credentials::Account {
    ah_credentials::storage::load_registry(&credentials_config(setup))
        .await
        .expect("registry")
        .accounts
        .into_iter()
        .find(|account| account.name == name)
        .expect("entry")
}

async fn stored(setup: &ProxySetup, name: &str) -> serde_json::Value {
    let account = entry(setup, name).await;
    ah_credentials::storage::read_account_credentials(&credentials_config(setup), &account, None)
        .await
        .expect("key file parses")
}

fn journal_path(setup: &ProxySetup, name: &str, agent: &str) -> PathBuf {
    setup
        .credentials_dir
        .join("keys")
        .join(name)
        .join(format!(".{agent}.refresh.json"))
}

fn sha256_hex(value: &str) -> String {
    ah_credentials::held::sha256_hex(value)
}

// ---------------------------------------------------------------------------
// Device clients
// ---------------------------------------------------------------------------

/// A device: its token and every byte the proxy sent it.
struct Device {
    token: &'static str,
    received: Arc<std::sync::Mutex<Vec<u8>>>,
}

impl Device {
    fn new(token: &'static str) -> Self {
        Self {
            token,
            received: Arc::default(),
        }
    }

    fn keep(&self, bytes: &[u8]) {
        self.received.lock().expect("received").extend_from_slice(bytes);
    }

    /// Open a capture session for `agent` / `account`; the `201` or refusal.
    async fn open_session(
        &self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        agent: &str,
        account: &str,
    ) -> HttpResponse {
        let response = open_capture_session(
            proxy.addr(),
            ca_pem,
            self.token,
            &serde_json::json!({ "ah_session_id": "test-ah-session", "agent": agent, "account": account }),
        )
        .await;
        self.keep(response.head.as_bytes());
        self.keep(&response.body);
        response
    }

    /// The `Proxy-Authorization` of a new capture session.
    async fn session(
        &self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        agent: &str,
        account: &str,
    ) -> String {
        let response = self.open_session(proxy, ca_pem, agent, account).await;
        assert_eq!(
            response.status,
            201,
            "capture session {agent}/{account}: {}",
            response.body_text()
        );
        basic(&capture_session_id(&response), self.token)
    }

    /// One model request through a new HTTP/1.1 tunnel, carrying the
    /// placeholder credential an agent on the device holds.
    async fn request_h1(
        &self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        host: &str,
        auth: &str,
    ) -> HttpResponse {
        let path = if host == CODEX_HOST {
            CODEX_PATH
        } else {
            GROK_PATH
        };
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\nauthorization: Bearer {PLACEHOLDER}\r\nchatgpt-account-id: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{BODY}",
            BODY.len()
        );
        self.tunnel_request_h1(proxy, ca_pem, host, auth, &request).await
    }

    /// One `method target` request with `content_type` and `body` to `host`
    /// (an auth host) through a new HTTP/1.1 tunnel, without any credential
    /// header.
    #[allow(clippy::too_many_arguments)]
    async fn auth_request_h1(
        &self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        host: &str,
        auth: &str,
        method: &str,
        target: &str,
        content_type: &str,
        body: &str,
    ) -> HttpResponse {
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        self.tunnel_request_h1(proxy, ca_pem, host, auth, &request).await
    }

    /// `request` (a complete HTTP/1.1 request) through a new tunnel to
    /// `host`; the answer, or the refusal of the `CONNECT`.
    async fn tunnel_request_h1(
        &self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        host: &str,
        auth: &str,
        request: &str,
    ) -> HttpResponse {
        let mut tls = listener_tls(proxy.addr(), ca_pem).await.expect("TLS to listener");
        tls.write_all(
            format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\nProxy-Authorization: {auth}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write CONNECT");
        tls.flush().await.expect("flush CONNECT");
        // The head byte by byte, so no tunnel bytes are consumed.
        let mut raw = Vec::new();
        let mut byte = [0_u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            match timeout(STEP_TIMEOUT, tls.read(&mut byte))
                .await
                .expect("CONNECT answer timed out")
            {
                Ok(1) => raw.push(byte[0]),
                _ => break,
            }
        }
        if parse_response(&raw).status != 200 {
            // A refused CONNECT carries a JSON body; read it to the end.
            let mut chunk = [0_u8; 4096];
            loop {
                match timeout(STEP_TIMEOUT, tls.read(&mut chunk)).await.expect("refusal timed out")
                {
                    Ok(0) | Err(_) => break,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            self.keep(&raw);
            return parse_response(&raw);
        }
        self.keep(&raw);
        let mut inner = tunnel_tls(tls, ca_pem, host).await.expect("TLS inside the tunnel");
        let response = exchange(&mut inner, request.as_bytes()).await;
        self.keep(response.head.as_bytes());
        self.keep(&response.body);
        response
    }

    /// One model request on an open HTTP/2 tunnel; the status.
    async fn request_h2(
        &self,
        client: &mut h2::client::SendRequest<bytes::Bytes>,
        host: &str,
    ) -> u16 {
        let path = if host == CODEX_HOST {
            CODEX_PATH
        } else {
            GROK_PATH
        };
        let request = http::Request::builder()
            .method("POST")
            .uri(format!("https://{host}{path}"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {PLACEHOLDER}"))
            .body(())
            .expect("h2 request");
        let ready = timeout(STEP_TIMEOUT, client.clone().ready())
            .await
            .expect("h2 ready timed out")
            .expect("h2 ready");
        *client = ready;
        let (response, mut send) = client.send_request(request, false).expect("send h2 request");
        send.send_data(bytes::Bytes::from_static(BODY.as_bytes()), true)
            .expect("send h2 body");
        let response = timeout(STEP_TIMEOUT, response)
            .await
            .expect("h2 response timed out")
            .expect("h2 response");
        let status = response.status().as_u16();
        self.keep(format!("{:?}", response.headers()).as_bytes());
        let mut body = response.into_body();
        while let Some(chunk) = timeout(STEP_TIMEOUT, body.data()).await.expect("h2 body timed out")
        {
            let chunk = chunk.expect("h2 body chunk");
            let _ = body.flow_control().release_capacity(chunk.len());
            self.keep(&chunk);
        }
        status
    }

    /// Everything this device received, as text.
    fn received_text(&self) -> String {
        String::from_utf8_lossy(&self.received.lock().expect("received")).into_owned()
    }
}

/// Fail if any token the simulator issued appears in `haystack`.
fn assert_no_issued_token(
    log: &mut TestLog,
    label: &str,
    haystack: &str,
    sim: &RotatingProviderSim,
) {
    let leaked = sim.issued_tokens().into_iter().filter(|token| haystack.contains(token)).count();
    log.check(
        leaked == 0,
        format!("{label}: no issued access, id or refresh token"),
    );
}

fn header_value(response: &HttpResponse, name: &str) -> Option<String> {
    response.head.lines().find_map(|line| {
        let (header, value) = line.split_once(':')?;
        header.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_string())
    })
}

// ---------------------------------------------------------------------------
// 1. Two devices, many refresh cycles, no reuse
// ---------------------------------------------------------------------------

/// Spec § Verification 1: Codex-style and Grok-style held logins; two
/// devices (separate device tokens) run concurrent requests through one
/// proxy — one over a long-lived HTTP/2 tunnel, which proves the credential
/// is looked up per request, the other over a new tunnel per request — while
/// access tokens fall due every two seconds, over at least five refresh
/// cycles. No request fails, the simulator sees one refresh per cycle and no
/// reuse, every request carries the current access token, and neither device
/// ever receives a token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_share_held_logins_over_many_refresh_cycles_without_reuse() {
    let mut log = TestLog::new("two_devices_share_held_logins_over_many_refresh_cycles");
    let work = tempfile::tempdir().expect("tempdir");
    let cycle = Duration::from_secs(2);
    let sim = RotatingProviderSim::start(work.path(), cycle).await;
    let setup = held_setup(work.path(), &sim).await;
    let codex = sim.new_login(Style::Codex);
    let grok = sim.new_login(Style::Grok);
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "held-codex",
        codex.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Grok,
        "held-grok",
        grok.grok_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    let proxy = setup.start(&mut log, "cycles").await;
    let ca_pem = setup.ca_pem();

    let first = Arc::new(Device::new(VALID_TOKEN));
    let second = Arc::new(Device::new(SECOND_TOKEN));
    let first_codex = first.session(&proxy, &ca_pem, "codex", "held-codex").await;
    let first_grok = first.session(&proxy, &ca_pem, "grok", "held-grok").await;
    let second_codex = second.session(&proxy, &ca_pem, "codex", "held-codex").await;
    let second_grok = second.session(&proxy, &ca_pem, "grok", "held-grok").await;

    let started = std::time::Instant::now();
    let run_for = cycle * 6 + Duration::from_millis(1500);
    let failures = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let proxy = Arc::new(proxy);
    let mut tasks = Vec::new();
    // The first device: one HTTP/2 tunnel per host, kept open throughout,
    // two concurrent streams at a time.
    for (host, auth) in [(CODEX_HOST, first_codex), (GROK_HOST, first_grok)] {
        let client = h2_tunnel(&proxy, &ca_pem, host, &auth).await;
        for _ in 0..2 {
            let (device, failures, mut client) = (first.clone(), failures.clone(), client.clone());
            tasks.push(tokio::spawn(async move {
                let mut sent = 0;
                while started.elapsed() < run_for {
                    let status = device.request_h2(&mut client, host).await;
                    sent += 1;
                    if status != 200 {
                        failures.lock().expect("failures").push(format!("h2 {host}: {status}"));
                    }
                    sleep(Duration::from_millis(120)).await;
                }
                sent
            }));
        }
    }
    // The second device: a new tunnel for every request.
    for (host, auth) in [(CODEX_HOST, second_codex), (GROK_HOST, second_grok)] {
        for _ in 0..2 {
            let (device, failures, proxy, ca_pem, auth) = (
                second.clone(),
                failures.clone(),
                proxy.clone(),
                ca_pem.clone(),
                auth.clone(),
            );
            tasks.push(tokio::spawn(async move {
                let mut sent = 0;
                while started.elapsed() < run_for {
                    let response = device.request_h1(&proxy, &ca_pem, host, &auth).await;
                    sent += 1;
                    if response.status != 200 {
                        failures.lock().expect("failures").push(format!(
                            "h1 {host}: {} {}",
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
    log.line(format!("{total} device requests in {elapsed:?}"));
    let failures = failures.lock().expect("failures").clone();
    log.check(
        failures.is_empty(),
        format!("no device request failed: {failures:?}"),
    );

    for (style, family) in [(Style::Codex, codex.family), (Style::Grok, grok.family)] {
        let grants: Vec<GrantRecord> =
            sim.grants().into_iter().filter(|grant| grant.style == style).collect();
        log.line(format!(
            "{style:?}: {} grants: {:?}",
            grants.len(),
            grants.iter().map(|grant| grant.outcome).collect::<Vec<_>>()
        ));
        log.check(
            grants.iter().all(|grant| grant.outcome == "rotated"),
            format!("{style:?}: every grant presented the current refresh token (no reuse)"),
        );
        log.check(
            !sim.revoked(family),
            format!("{style:?}: the token family was never revoked"),
        );
        log.check(
            grants.len() >= 5,
            format!("{style:?}: at least five refresh cycles ({})", grants.len()),
        );
        let max_cycles = (elapsed.as_secs_f64() / cycle.as_secs_f64()).ceil() as usize + 1;
        log.check(
            grants.len() <= max_cycles,
            format!(
                "{style:?}: at most one refresh per cycle ({} <= {max_cycles})",
                grants.len()
            ),
        );
        let min_gap = grants
            .windows(2)
            .map(|pair| pair[1].at.duration_since(pair[0].at))
            .min()
            .unwrap_or(cycle);
        log.check(
            min_gap >= cycle - Duration::from_millis(500),
            format!("{style:?}: no two refreshes in one cycle (closest {min_gap:?})"),
        );
    }
    let inferences = sim.inferences();
    log.check(
        inferences.len() == total,
        format!("the provider saw every request once ({})", inferences.len()),
    );
    log.check(
        inferences.iter().all(|request| request.status == 200),
        "the provider accepted every injected access token",
    );
    log.check(
        inferences.iter().all(|request| {
            request.generation.is_some_and(|(generation, newest)| generation + 1 >= newest)
        }),
        "every request carried the current access token (at most one refresh behind a refresh \
         that committed while it was in flight)",
    );
    log.check(
        inferences
            .iter()
            .filter(|request| request.style == Style::Codex)
            .all(|request| request.chatgpt_account_id.as_deref() == Some(CHATGPT_ACCOUNT_ID)),
        "every Codex request carried the held login's ChatGPT account id",
    );
    log.check(
        !inferences.iter().any(|request| request.authorization.contains(PLACEHOLDER)),
        "the placeholder never reached the provider",
    );
    for device in [&first, &second] {
        let text = device.received_text();
        log.check(!text.is_empty(), "the device received answers");
        assert_no_issued_token(&mut log, &format!("device {}", device.token), &text, &sim);
    }
    // The key file holds the current pair; no journal is left.
    log.check(
        stored(&setup, "held-codex").await["tokens"]["refresh_token"]
            == sim.current_refresh(codex.family),
        "the key file holds the Codex family's current refresh token",
    );
    log.check(
        !journal_path(&setup, "held-codex", "codex").exists()
            && !journal_path(&setup, "held-grok", "grok").exists(),
        "no refresh journal is left",
    );
    let output = proxy.output();
    log.check(
        output.contains("held credential refresh"),
        "the proxy logs each refresh",
    );
    assert_no_issued_token(&mut log, "proxy log", &output, &sim);
}

// ---------------------------------------------------------------------------
// 2. Refresh failures are diagnosed
// ---------------------------------------------------------------------------

/// Spec § Verification 2: the simulator rejects the refresh (`invalid_grant`,
/// and separately reuse after a stray copy refreshed); the agent's request
/// gets `502` with `remote_proxy_held_credential_needs_login` /
/// `..._reuse_detected`, a new capture session is refused with the same
/// code, the holder record and status show the state (as `ah credentials
/// list` prints it), the proxy logs the event without a token, and a
/// rejected token is not presented again. A transient `5xx` gives `503` with
/// `Retry-After` and recovers on the next request after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_and_failed_refreshes_are_diagnosed() {
    let mut log = TestLog::new("rejected_and_failed_refreshes_are_diagnosed");
    let work = tempfile::tempdir().expect("tempdir");
    // Due at once: every first request refreshes.
    let sim = RotatingProviderSim::start(work.path(), Duration::ZERO).await;
    let setup = held_setup(work.path(), &sim).await;
    let rejected = sim.new_login(Style::Codex);
    let reused = sim.new_login(Style::Codex);
    let transient = sim.new_login(Style::Grok);
    sim.set_lifetime(Duration::from_secs(600));
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-rejected",
        rejected.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-reused",
        reused.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Grok,
        "grok-transient",
        transient.grok_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    let proxy = setup.start(&mut log, "failures").await;
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);

    // invalid_grant -> needs_login. The capture session's own resolution is
    // the first request that refreshes, so the injection is placed first.
    sim.inject(Style::Codex, Inject::InvalidGrant);
    let refused = device.open_session(&proxy, &ca_pem, "codex", "codex-rejected").await;
    log.line(format!(
        "codex-rejected session: {} {}",
        refused.status,
        refused.body_text()
    ));
    log.check(
        refused.status == 502 && error_code(&refused) == ah_credentials::held::NEEDS_LOGIN,
        "a launch selecting the rejected login fails at the capture session with needs_login",
    );
    log.check(
        refused.body_text().contains("ah credentials reauth codex-rejected"),
        "the message names the fix",
    );
    let account = entry(&setup, "codex-rejected").await;
    let holder = account.holder.clone().expect("holder");
    log.check(
        account.status == ah_credentials::AccountStatus::Expired
            && holder.last_refresh_error == ah_credentials::held::NEEDS_LOGIN
            && holder.last_refresh_error_reason == "invalid_grant",
        format!("the holder record shows the rejection: {holder:?}"),
    );
    log.check(
        ah_credentials::held::custody_label(&account).as_deref()
            == Some("held: needs login (invalid grant)"),
        "the listing shows `held: needs login (invalid grant)`",
    );
    let grants_before = sim.grants().len();
    let again = device.open_session(&proxy, &ca_pem, "codex", "codex-rejected").await;
    log.check(
        again.status == 502 && error_code(&again) == ah_credentials::held::NEEDS_LOGIN,
        "a second launch is refused the same way",
    );
    log.check(
        sim.grants().len() == grants_before,
        "a rejected token is not presented again",
    );

    // A stray copy refreshed the login: the proxy's token is retired and the
    // provider reports reuse.
    let auth = device.session(&proxy, &ca_pem, "codex", "codex-reused").await;
    let _stray = sim.refresh_directly(reused.family);
    sim.force_401(Style::Codex);
    let response = device.request_h1(&proxy, &ca_pem, CODEX_HOST, &auth).await;
    log.line(format!(
        "codex-reused after the stray refresh: {}",
        response.status
    ));
    log.check(
        response.status == 401,
        "the upstream 401 is passed to the agent, not replayed",
    );
    let response = device.request_h1(&proxy, &ca_pem, CODEX_HOST, &auth).await;
    log.line(format!(
        "codex-reused next request: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(
        response.status == 502 && error_code(&response) == ah_credentials::held::REUSE_DETECTED,
        "the agent's request gets 502 reuse_detected",
    );
    log.check(
        response.body_text().contains("codex logout"),
        "the message warns against `codex logout`",
    );
    let account = entry(&setup, "codex-reused").await;
    log.check(
        ah_credentials::held::custody_label(&account).as_deref()
            == Some("held: needs login (reuse detected)"),
        "the listing shows `held: needs login (reuse detected)`",
    );
    let refused = device.open_session(&proxy, &ca_pem, "codex", "codex-reused").await;
    log.check(
        refused.status == 502 && error_code(&refused) == ah_credentials::held::REUSE_DETECTED,
        "a new launch fails at the capture session with reuse_detected",
    );

    // A transient 5xx: 503 with Retry-After, then recovery.
    sim.inject(Style::Grok, Inject::ServerError);
    let unavailable = device.open_session(&proxy, &ca_pem, "grok", "grok-transient").await;
    let retry_after: u64 = header_value(&unavailable, "retry-after")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    log.line(format!(
        "grok-transient: {} retry-after={retry_after} {}",
        unavailable.status,
        unavailable.body_text()
    ));
    log.check(
        unavailable.status == 503
            && error_code(&unavailable) == ah_credentials::held::REFRESH_UNAVAILABLE
            && (1..=30).contains(&retry_after),
        "a 5xx answers 503 refresh_unavailable with Retry-After",
    );
    log.check(
        journal_path(&setup, "grok-transient", "grok").exists(),
        "the journal stays in `sent` after a 5xx (the grant may have been processed)",
    );
    let account = entry(&setup, "grok-transient").await;
    log.check(
        account.status == ah_credentials::AccountStatus::Active,
        "a transient failure leaves the account active",
    );
    sleep(Duration::from_secs(retry_after) + Duration::from_millis(500)).await;
    let auth = device.session(&proxy, &ca_pem, "grok", "grok-transient").await;
    let response = device.request_h1(&proxy, &ca_pem, GROK_HOST, &auth).await;
    log.check(
        response.status == 200,
        "after Retry-After the next request succeeds",
    );
    let grok_grants: Vec<GrantRecord> =
        sim.grants().into_iter().filter(|grant| grant.style == Style::Grok).collect();
    log.check(
        grok_grants.len() == 2
            && grok_grants[1].presented == transient.refresh_token
            && grok_grants[1].outcome == "rotated",
        "the recovery presented the stored token once more and it rotated",
    );
    log.check(
        !journal_path(&setup, "grok-transient", "grok").exists(),
        "the journal is gone",
    );
    log.check(
        entry(&setup, "grok-transient")
            .await
            .holder
            .expect("holder")
            .last_refresh_error
            .is_empty(),
        "the success clears the recorded transient state",
    );

    let output = proxy.output();
    for code in [
        ah_credentials::held::NEEDS_LOGIN,
        ah_credentials::held::REUSE_DETECTED,
        ah_credentials::held::REFRESH_UNAVAILABLE,
    ] {
        log.check(
            output
                .lines()
                .any(|line| line.contains("held credential refresh") && line.contains(code)),
            format!("the proxy log has a refresh event with {code}"),
        );
    }
    assert_no_issued_token(&mut log, "proxy log", &output, &sim);
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

/// Q21: an upstream `401` answered to the current access token refreshes the
/// held login before the `401` reaches the agent; the request is not
/// replayed, and the agent's retry carries the new token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upstream_401_refreshes_the_held_login_and_is_passed_through() {
    let mut log = TestLog::new("upstream_401_refreshes_the_held_login");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let setup = held_setup(work.path(), &sim).await;
    let login = sim.new_login(Style::Codex);
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "held-codex",
        login.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    let proxy = setup.start(&mut log, "401").await;
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);
    let auth = device.session(&proxy, &ca_pem, "codex", "held-codex").await;
    let mut client = h2_tunnel(&proxy, &ca_pem, CODEX_HOST, &auth).await;

    log.check(
        device.request_h2(&mut client, CODEX_HOST).await == 200,
        "a fresh login is served",
    );
    log.check(
        sim.grants().is_empty(),
        "a login that is not due is not refreshed",
    );
    sim.force_401(Style::Codex);
    log.check(
        device.request_h2(&mut client, CODEX_HOST).await == 401,
        "the 401 is passed through",
    );
    let grants = sim.grants();
    log.check(
        grants.len() == 1 && grants[0].outcome == "rotated",
        "the 401 refreshed the login once, before the answer was passed on",
    );
    log.check(
        device.request_h2(&mut client, CODEX_HOST).await == 200,
        "the retry is served",
    );
    let inferences = sim.inferences();
    log.check(inferences.len() == 3, "the 401'd request was not replayed");
    log.check(
        inferences[2].generation == Some((2, 2)),
        "the retry on the same tunnel carried the refreshed access token",
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

// ---------------------------------------------------------------------------
// 3. Restart mid-refresh keeps the pair
// ---------------------------------------------------------------------------

/// Start a capture-session request for the Codex `account` that is left in
/// flight (the proxy is killed while it refreshes); its outcome is ignored.
fn start_session_request(
    proxy: &ProxyProcess,
    ca_pem: &str,
    account: &str,
) -> tokio::task::JoinHandle<()> {
    let (addr, ca_pem) = (proxy.addr(), ca_pem.to_string());
    let body = serde_json::json!({ "ah_session_id": "s", "agent": "codex", "account": account })
        .to_string();
    tokio::spawn(async move {
        let Ok(mut tls) = listener_tls(addr, &ca_pem).await else {
            return;
        };
        let request = post(
            "/.well-known/agent-harbor/capture-sessions",
            Some(&bearer(VALID_TOKEN)),
            &body,
        );
        let _ = try_exchange(&mut tls, request.as_bytes()).await;
    })
}

/// Wait until the simulator holds `count` hanging grants.
async fn wait_for_hang(log: &mut TestLog, sim: &RotatingProviderSim, count: usize) {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while sim.hung() < count {
        if tokio::time::Instant::now() > deadline {
            log.fail("the refresh grant never reached the simulator");
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// Spec § Verification 3: the proxy process is killed (a) after the
/// provider's answer was journaled as `received` and before the commit, and
/// (b) after the grant was sent and before any answer was written, once with
/// the simulator not having processed it (the retry after restart succeeds)
/// and once having processed it (the retry is rejected as reuse and reported
/// as `needs_login` / `interrupted_refresh`). The key file is never left torn
/// or empty.
///
/// In (a) the window between the `received` journal and the commit is
/// microseconds wide, so it is held open instead of raced: while the
/// simulator withholds its answer (after rotating), the key file is replaced
/// by a directory, which the store's atomic write refuses to replace. The
/// proxy's own refresh then journals the answer as `received`, its commit
/// fails, and the proxy is killed; the key file is put back before the
/// restart. On disk that is exactly a crash between the two steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_mid_refresh_keeps_the_token_pair() {
    let mut log = TestLog::new("restart_mid_refresh_keeps_the_token_pair");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::ZERO).await;
    let setup = held_setup(work.path(), &sim).await;
    // Due at once.
    let received = sim.new_login(Style::Codex);
    let before = sim.new_login(Style::Codex);
    let after = sim.new_login(Style::Codex);
    sim.set_lifetime(Duration::from_secs(600));
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-received",
        received.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-hang-before",
        before.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-hang-after",
        after.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;

    // (a) The proxy's refresh is answered (the provider rotated) and the
    // answer journaled, but the commit cannot happen; then the kill.
    let proxy = setup.start(&mut log, "a").await;
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);
    sim.inject(Style::Codex, Inject::HoldAnswer);
    let pending = start_session_request(&proxy, &ca_pem, "codex-received");
    wait_for_hang(&mut log, &sim, 1).await;
    let key_file = setup.credentials_dir.join("keys").join("codex-received").join("codex.json");
    let parked = key_file.with_file_name("codex.json.parked");
    std::fs::rename(&key_file, &parked).expect("park the key file");
    std::fs::create_dir(&key_file).expect("block the key file");
    sim.release_answers();
    timeout(STEP_TIMEOUT, pending)
        .await
        .expect("the refresh finished")
        .expect("capture-session request task");
    let journal: serde_json::Value = serde_json::from_slice(
        &std::fs::read(journal_path(&setup, "codex-received", "codex")).expect("journal"),
    )
    .expect("journal parses");
    let rotated = sim.current_refresh(received.family);
    log.check(
        journal["state"] == "received" && journal["response"]["refresh_token"] == rotated,
        "(a) the refresh journaled the provider's answer as `received`",
    );
    drop(proxy);
    std::fs::remove_dir(&key_file).expect("unblock the key file");
    std::fs::rename(&parked, &key_file).expect("restore the key file");
    log.check(
        stored(&setup, "codex-received").await["tokens"]["refresh_token"] == received.refresh_token,
        "(a) the key file still holds the pair the provider has retired",
    );
    let proxy = setup.start(&mut log, "a-restarted").await;
    let auth = device.session(&proxy, &ca_pem, "codex", "codex-received").await;
    let response = device.request_h1(&proxy, &ca_pem, CODEX_HOST, &auth).await;
    log.check(response.status == 200, "(a) the recovered login is served");
    let grants = sim.grants();
    log.check(
        grants.len() == 1 && grants[0].presented == received.refresh_token,
        "(a) no further refresh: the journaled answer was committed",
    );
    log.check(
        sim.inferences().last().and_then(|request| request.generation) == Some((2, 2)),
        "(a) the request carried the rotated access token",
    );
    log.check(
        stored(&setup, "codex-received").await["tokens"]["refresh_token"] == rotated,
        "(a) the key file holds the rotated pair",
    );
    log.check(
        !journal_path(&setup, "codex-received", "codex").exists(),
        "(a) the journal is gone",
    );
    log.check(
        !sim.revoked(received.family),
        "(a) the token family is intact",
    );

    // (b1) The grant is sent; the simulator has not processed it; the proxy
    // is killed while it waits.
    sim.inject(Style::Codex, Inject::HangBeforeProcessing);
    let pending = start_session_request(&proxy, &ca_pem, "codex-hang-before");
    wait_for_hang(&mut log, &sim, 2).await;
    let journal: serde_json::Value = serde_json::from_slice(
        &std::fs::read(journal_path(&setup, "codex-hang-before", "codex")).expect("journal"),
    )
    .expect("journal parses");
    log.check(
        journal["state"] == "sent"
            && journal["presented_refresh_token_sha256"] == sha256_hex(&before.refresh_token),
        "(b1) the journal says `sent` with the presented token's hash",
    );
    drop(proxy);
    pending.abort();
    log.check(
        stored(&setup, "codex-hang-before").await["tokens"]["refresh_token"]
            == before.refresh_token,
        "(b1) the key file is intact after the kill",
    );
    let proxy = setup.start(&mut log, "b1").await;
    let auth = device.session(&proxy, &ca_pem, "codex", "codex-hang-before").await;
    let response = device.request_h1(&proxy, &ca_pem, CODEX_HOST, &auth).await;
    log.check(
        response.status == 200,
        "(b1) after the restart the login is served",
    );
    let last = sim.grants().last().cloned().expect("grant");
    log.check(
        last.presented == before.refresh_token && last.outcome == "rotated",
        "(b1) the restart retried once with the stored token and it rotated",
    );
    log.check(
        stored(&setup, "codex-hang-before").await["tokens"]["refresh_token"]
            == sim.current_refresh(before.family),
        "(b1) the key file holds the new pair",
    );
    log.check(
        !journal_path(&setup, "codex-hang-before", "codex").exists(),
        "(b1) the journal is gone",
    );

    // (b2) The simulator processed the grant (rotated), then the proxy was
    // killed before the answer arrived: the new pair is lost.
    sim.inject(Style::Codex, Inject::HangAfterProcessing);
    let pending = start_session_request(&proxy, &ca_pem, "codex-hang-after");
    wait_for_hang(&mut log, &sim, 3).await;
    drop(proxy);
    pending.abort();
    let proxy = setup.start(&mut log, "b2").await;
    let refused = device.open_session(&proxy, &ca_pem, "codex", "codex-hang-after").await;
    log.line(format!(
        "(b2) after restart: {} {}",
        refused.status,
        refused.body_text()
    ));
    log.check(
        refused.status == 502 && error_code(&refused) == ah_credentials::held::NEEDS_LOGIN,
        "(b2) the rejected retry is needs_login",
    );
    log.check(
        refused.body_text().contains("interrupted_refresh"),
        "(b2) the reason is interrupted_refresh",
    );
    let account = entry(&setup, "codex-hang-after").await;
    log.check(
        account.holder.as_ref().is_some_and(|holder| {
            holder.last_refresh_error == ah_credentials::held::NEEDS_LOGIN
                && holder.last_refresh_error_reason == ah_credentials::held::INTERRUPTED_REFRESH
        }),
        "(b2) the holder record says needs_login / interrupted_refresh, not reuse",
    );
    log.check(
        stored(&setup, "codex-hang-after").await["tokens"]["refresh_token"] == after.refresh_token,
        "(b2) the key file is intact (never torn or empty)",
    );
    log.check(
        !journal_path(&setup, "codex-hang-after", "codex").exists(),
        "(b2) the journal is gone",
    );
    assert_no_issued_token(&mut log, "proxy log", &proxy.output(), &sim);
}

// ---------------------------------------------------------------------------
// 4. Rotating logins this host does not hold
// ---------------------------------------------------------------------------

/// Q10 stays for every rotating login this host does not hold: one without a
/// holder record, one held by another device, and a held login of a shape
/// holding is not defined for. None reaches the token endpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rotating_logins_not_held_here_are_still_refused() {
    let mut log = TestLog::new("rotating_logins_not_held_here_are_still_refused");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::ZERO).await;
    let setup = held_setup(work.path(), &sim).await;
    let unheld = sim.new_login(Style::Codex);
    let elsewhere = sim.new_login(Style::Grok);
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-unheld",
        unheld.codex_auth_json(),
        None,
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Grok,
        "grok-elsewhere",
        elsewhere.grok_auth_json(),
        Some(OTHER_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Claude,
        "claude-elsewhere",
        // Holding is defined for Claude Code's login since G2 (Q40), so the
        // refusal case is a login another device holds.
        serde_json::json!({ "claudeAiOauth": { "accessToken": "fake-claude-access", "refreshToken": "fake-claude-refresh" } }),
        Some(OTHER_DEVICE),
    )
    .await;
    let proxy = setup.start(&mut log, "unheld").await;
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);
    for (agent, account) in [
        ("codex", "codex-unheld"),
        ("grok", "grok-elsewhere"),
        ("claude", "claude-elsewhere"),
    ] {
        let refused = device.open_session(&proxy, &ca_pem, agent, account).await;
        log.line(format!(
            "{account}: {} {}",
            refused.status,
            refused.body_text()
        ));
        log.check(
            refused.status == 403
                && error_code(&refused) == llm_api_proxy::remote::ROTATING_CREDENTIAL_UNSUPPORTED,
            format!("{account} is refused 403 with remote_proxy_rotating_credential_unsupported"),
        );
    }
    log.check(
        sim.grants().is_empty(),
        "no refresh grant was sent for a login this host does not hold",
    );
    // Removing the device identity un-holds everything: the held check is
    // against this host's own vault device id.
    std::fs::remove_file(setup.credentials_dir.join("vault/this-device.json")).expect("remove");
    let held = sim.new_login(Style::Codex);
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "codex-held",
        held.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    let refused = device.open_session(&proxy, &ca_pem, "codex", "codex-held").await;
    log.check(
        refused.status == 403
            && error_code(&refused) == llm_api_proxy::remote::ROTATING_CREDENTIAL_UNSUPPORTED,
        "a host that is no enrolled vault device holds nothing",
    );
}

// ---------------------------------------------------------------------------
// 5. The agent's own refresh never reaches the provider
// ---------------------------------------------------------------------------

/// The placeholder refresh token a device's agent presents.
const PLACEHOLDER_REFRESH: &str = "ah-proxy-managed";
const CODEX_AUTH_HOST: &str = "auth.openai.com";
const GROK_AUTH_HOST: &str = "auth.x.ai";

/// One request to an auth host on an open HTTP/2 tunnel; status and body.
async fn auth_request_h2(
    client: &mut h2::client::SendRequest<bytes::Bytes>,
    host: &str,
    method: &str,
    path: &str,
    content_type: &str,
    body: &'static str,
) -> (u16, String) {
    let request = http::Request::builder()
        .method(method)
        .uri(format!("https://{host}{path}"))
        .header("content-type", content_type)
        .body(())
        .expect("h2 request");
    let ready = timeout(STEP_TIMEOUT, client.clone().ready())
        .await
        .expect("h2 ready timed out")
        .expect("h2 ready");
    *client = ready;
    let (response, mut send) = client.send_request(request, body.is_empty()).expect("send");
    if !body.is_empty() {
        send.send_data(bytes::Bytes::from_static(body.as_bytes()), true)
            .expect("send h2 body");
    }
    let response = timeout(STEP_TIMEOUT, response)
        .await
        .expect("h2 response timed out")
        .expect("h2 response");
    let status = response.status().as_u16();
    let mut received = response.into_body();
    let mut text = Vec::new();
    while let Some(chunk) = timeout(STEP_TIMEOUT, received.data()).await.expect("h2 body timed out")
    {
        let chunk = chunk.expect("h2 body chunk");
        let _ = received.flow_control().release_capacity(chunk.len());
        text.extend_from_slice(&chunk);
    }
    (status, String::from_utf8_lossy(&text).into_owned())
}

/// Whether `answer` is the proxy's placeholder refresh answer: a placeholder
/// access token a year from expiry, the placeholder refresh token again, and
/// no id token.
fn is_placeholder_answer(answer: &serde_json::Value) -> bool {
    let access = answer["access_token"].as_str().unwrap_or("");
    let year_ahead = ah_credentials::held::jwt_exp(access)
        .is_some_and(|exp| exp > chrono::Utc::now() + chrono::Duration::days(360));
    answer["refresh_token"] == PLACEHOLDER_REFRESH
        && answer.get("id_token").is_none()
        && answer["token_type"] == "Bearer"
        && ah_credentials::held_placeholder::is_placeholder_token(access)
        && year_ahead
}

/// Spec § Verification 5 (proxy side): with the device's placeholder, a
/// forced `401` makes the agent's recovery send its refresh grant to the
/// token endpoint host; the proxy answers it (after its own refresh of the
/// held login), the simulator's token endpoint receives no request carrying
/// the placeholder, and the retry is served with the refreshed token. A
/// refresh grant carrying a real refresh token is refused with
/// `remote_proxy_device_refresh_token_refused` and not forwarded (the
/// simulator sees no grant and does not revoke the family). Authorization,
/// device-code and revocation requests get `remote_proxy_auth_host_refused`.
/// Grok's OpenID discovery is answered so that its token endpoint stays on
/// the intercepted host. A held login that needs a login answers the
/// placeholder refresh with its `502` code, never `invalid_grant`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_agent_refresh_is_answered_by_the_proxy_and_never_forwarded() {
    let mut log = TestLog::new("device_agent_refresh_is_answered_by_the_proxy");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let setup = held_setup(work.path(), &sim).await;
    let codex = sim.new_login(Style::Codex);
    let grok = sim.new_login(Style::Grok);
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Codex,
        "held-codex",
        codex.codex_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    add_login(
        &setup,
        ah_credentials::AgentSoftware::Grok,
        "held-grok",
        grok.grok_auth_json(),
        Some(THIS_DEVICE),
    )
    .await;
    let proxy = setup.start(&mut log, "auth-hosts").await;
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);

    // The capture session of a held login describes the placeholder.
    let opened = device.open_session(&proxy, &ca_pem, "codex", "held-codex").await;
    let issued: serde_json::Value = serde_json::from_slice(&opened.body).expect("201 JSON");
    log.line(format!("codex capture session: {issued}"));
    log.check(
        issued["placeholder"]
            == serde_json::json!({
                "shape": "codex-chatgpt", "plan_type": "plus", "account_id": CHATGPT_ACCOUNT_ID
            }),
        "the codex capture session carries the codex-chatgpt placeholder descriptor",
    );
    let codex_auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    let opened = device.open_session(&proxy, &ca_pem, "grok", "held-grok").await;
    let issued: serde_json::Value = serde_json::from_slice(&opened.body).expect("201 JSON");
    log.check(
        issued["placeholder"]
            == serde_json::json!({
                "shape": "grok-oidc", "issuer": "https://auth.x.ai", "client_id": GROK_CLIENT_ID
            }),
        "the grok capture session carries the grok-oidc placeholder descriptor",
    );
    let grok_auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    // An API-key account has no placeholder.
    let opened = device.open_session(&proxy, &ca_pem, "codex", HOST_CODEX_ACCOUNT).await;
    let issued: serde_json::Value = serde_json::from_slice(&opened.body).expect("201 JSON");
    log.check(
        issued.get("placeholder").is_none(),
        "an API-key account's capture session has no placeholder",
    );
    let api_key_auth = basic(&capture_session_id(&opened), VALID_TOKEN);

    // --- Codex: a forced 401, then the agent's own refresh grant (HTTP/2).
    let mut chatgpt = h2_tunnel(&proxy, &ca_pem, CODEX_HOST, &codex_auth).await;
    log.check(
        device.request_h2(&mut chatgpt, CODEX_HOST).await == 200,
        "the held login is served",
    );
    sim.force_401(Style::Codex);
    log.check(
        device.request_h2(&mut chatgpt, CODEX_HOST).await == 401,
        "the forced 401 reaches the agent",
    );
    log.check(
        sim.grants().len() == 1,
        "the proxy refreshed the held login itself after the 401",
    );
    let mut auth_openai = h2_tunnel(&proxy, &ca_pem, CODEX_AUTH_HOST, &codex_auth).await;
    let (status, body) = auth_request_h2(
        &mut auth_openai,
        CODEX_AUTH_HOST,
        "POST",
        "/oauth/token",
        "application/json",
        r#"{"client_id":"app_EMoamEEZ73f0CkXaXp7hrann","grant_type":"refresh_token","refresh_token":"ah-proxy-managed"}"#,
    )
    .await;
    device.keep(body.as_bytes());
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    log.check(
        status == 200 && is_placeholder_answer(&answer),
        format!("the codex placeholder refresh is answered with a placeholder pair ({status})"),
    );
    log.check(
        device.request_h2(&mut chatgpt, CODEX_HOST).await == 200,
        "the agent's retry is served",
    );
    log.check(
        sim.inferences().last().and_then(|record| record.generation) == Some((2, 2)),
        "the retry carried the access token of the proxy's refresh",
    );

    // --- Grok: discovery, then a form-encoded placeholder grant (HTTP/1.1).
    let discovery = device
        .auth_request_h1(
            &proxy,
            &ca_pem,
            GROK_AUTH_HOST,
            &grok_auth,
            "GET",
            "/.well-known/openid-configuration",
            "application/json",
            "",
        )
        .await;
    let document: serde_json::Value = serde_json::from_slice(&discovery.body).unwrap_or_default();
    log.line(format!("grok discovery: {} {document}", discovery.status));
    log.check(
        discovery.status == 200 && document["token_endpoint"] == "https://auth.x.ai/oauth2/token",
        "grok's OpenID discovery is answered and its token endpoint stays on auth.x.ai",
    );
    let grant = format!(
        "grant_type=refresh_token&refresh_token={PLACEHOLDER_REFRESH}&client_id={GROK_CLIENT_ID}"
    );
    let refreshed = device
        .auth_request_h1(
            &proxy,
            &ca_pem,
            GROK_AUTH_HOST,
            &grok_auth,
            "POST",
            "/oauth2/token",
            "application/x-www-form-urlencoded",
            &grant,
        )
        .await;
    let answer: serde_json::Value = serde_json::from_slice(&refreshed.body).unwrap_or_default();
    log.check(
        refreshed.status == 200 && is_placeholder_answer(&answer),
        format!(
            "the grok placeholder refresh is answered with a placeholder pair ({})",
            refreshed.status
        ),
    );

    // --- A real refresh token on a device is refused, never forwarded.
    let grants_before = sim.grants().len();
    let real = sim.current_refresh(codex.family);
    let grant = serde_json::json!({
        "client_id": CODEX_CLIENT_ID, "grant_type": "refresh_token", "refresh_token": real,
    })
    .to_string();
    let refused = device
        .auth_request_h1(
            &proxy,
            &ca_pem,
            CODEX_AUTH_HOST,
            &codex_auth,
            "POST",
            "/oauth/token",
            "application/json",
            &grant,
        )
        .await;
    log.check(
        refused.status == 403
            && error_code(&refused) == "remote_proxy_device_refresh_token_refused",
        format!(
            "a real refresh token is refused ({} {})",
            refused.status,
            error_code(&refused)
        ),
    );
    let grok_real = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={GROK_CLIENT_ID}",
        sim.current_refresh(grok.family)
    );
    let refused = device
        .auth_request_h1(
            &proxy,
            &ca_pem,
            GROK_AUTH_HOST,
            &grok_auth,
            "POST",
            "/oauth2/token",
            "application/x-www-form-urlencoded",
            &grok_real,
        )
        .await;
    log.check(
        refused.status == 403
            && error_code(&refused) == "remote_proxy_device_refresh_token_refused",
        "a real grok refresh token is refused",
    );
    log.check(
        sim.grants().len() == grants_before
            && !sim.revoked(codex.family)
            && !sim.revoked(grok.family),
        "the refused grants were not forwarded: no grant reached the provider, no family revoked",
    );

    // --- Logins are never performed through the proxy.
    for (host, auth, method, target, content_type, body) in [
        (
            CODEX_AUTH_HOST,
            &codex_auth,
            "GET",
            "/oauth/authorize?client_id=x&response_type=code",
            "text/plain",
            "",
        ),
        (
            CODEX_AUTH_HOST,
            &codex_auth,
            "POST",
            "/oauth/revoke",
            "application/json",
            r#"{"token":"x","token_type_hint":"refresh_token"}"#,
        ),
        (
            CODEX_AUTH_HOST,
            &codex_auth,
            "POST",
            "/oauth/token",
            "application/x-www-form-urlencoded",
            "grant_type=authorization_code&code=x&redirect_uri=http%3A%2F%2Flocalhost",
        ),
        (
            GROK_AUTH_HOST,
            &grok_auth,
            "POST",
            "/oauth2/device/code",
            "application/x-www-form-urlencoded",
            "client_id=x&scope=openid",
        ),
        (
            GROK_AUTH_HOST,
            &grok_auth,
            "POST",
            "/oauth2/revoke",
            "application/x-www-form-urlencoded",
            "token=x",
        ),
    ] {
        let response = device
            .auth_request_h1(
                &proxy,
                &ca_pem,
                host,
                auth,
                method,
                target,
                content_type,
                body,
            )
            .await;
        log.check(
            response.status == 403 && error_code(&response) == "remote_proxy_auth_host_refused",
            format!(
                "{method} {host}{target} is refused ({} {})",
                response.status,
                error_code(&response)
            ),
        );
    }
    // A placeholder refresh for an account that is not held: nothing to
    // refresh.
    let response = device
        .auth_request_h1(
            &proxy,
            &ca_pem,
            CODEX_AUTH_HOST,
            &api_key_auth,
            "POST",
            "/oauth/token",
            "application/json",
            r#"{"grant_type":"refresh_token","refresh_token":"ah-proxy-managed"}"#,
        )
        .await;
    log.check(
        response.status == 403 && error_code(&response) == "remote_proxy_auth_host_refused",
        "a placeholder refresh for an API-key account is refused",
    );
    // Without a capture session nothing is answered at all.
    let (status, _, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{CODEX_AUTH_HOST}:443"),
        Some(&format!("Bearer {VALID_TOKEN}")),
    )
    .await;
    log.check(
        status == 403,
        "an auth host needs a capture session like a provider host",
    );

    // --- A held login that needs a login: its code, never invalid_grant.
    sim.inject(Style::Codex, Inject::InvalidGrant);
    sim.force_401(Style::Codex);
    log.check(
        device.request_h2(&mut chatgpt, CODEX_HOST).await == 401,
        "the next forced 401 is passed through",
    );
    let (status, body) = auth_request_h2(
        &mut auth_openai,
        CODEX_AUTH_HOST,
        "POST",
        "/oauth/token",
        "application/json",
        r#"{"client_id":"app_EMoamEEZ73f0CkXaXp7hrann","grant_type":"refresh_token","refresh_token":"ah-proxy-managed"}"#,
    )
    .await;
    let code = serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default()["error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    log.check(
        status == 502 && code == "remote_proxy_held_credential_needs_login",
        format!("a held login that needs a login answers 502 needs_login ({status} {code})"),
    );

    // The provider never saw the placeholder, and nothing reached a device.
    let grants = sim.grants();
    log.line(format!(
        "grants: {:?}",
        grants.iter().map(|grant| grant.outcome).collect::<Vec<_>>()
    ));
    log.check(
        grants.iter().all(|grant| grant.presented != PLACEHOLDER_REFRESH),
        "the simulated token endpoints received no grant carrying the placeholder",
    );
    log.check(
        grants.iter().all(|grant| grant.outcome != "reuse"),
        "no refresh token was reused",
    );
    let session_logs = files_text(&setup.state_dir.join("capture-sessions"));
    log.check(
        session_logs.contains("\"host\":\"auth.openai.com\"")
            && session_logs.contains("\"host\":\"auth.x.ai\""),
        "the auth-host answers are in the capture-session logs",
    );
    let output = proxy.output();
    log.check(
        output.contains("refused a device's refresh grant carrying a real refresh token"),
        "the proxy log records the refused device refresh token",
    );
    assert_no_issued_token(&mut log, "proxy log", &output, &sim);
    assert_no_issued_token(&mut log, "capture-session logs", &session_logs, &sim);
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

/// The text of every file under `dir`.
fn files_text(dir: &Path) -> String {
    let mut text = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                text.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    text
}

// ---------------------------------------------------------------------------
// Q26: a CA from before the auth hosts joined the intercepted set
// ---------------------------------------------------------------------------

/// Write a CA into `state_dir` as a proxy before decision Q26 generated it:
/// name-constrained to the provider hosts and the public name, without
/// `auth.openai.com` and `auth.x.ai`.
fn write_pre_q26_ca(state_dir: &Path) -> String {
    use llm_api_proxy::remote::ca;
    let public: ca::PublicName = PUBLIC_NAME.parse().expect("public name");
    let mut constraints = ca::name_constraints_for(std::slice::from_ref(&public));
    constraints
        .permitted_dns
        .retain(|host| !ah_domain_types::REMOTE_PROXY_AUTH_HOSTS.contains(&host.as_str()));
    let generated = ca::generate_with_constraints("pre-q26-remote-proxy-ca", &constraints, 3650)
        .expect("generate CA");
    let inspected = ca::inspect(&generated.cert_pem).expect("inspect CA");
    let metadata = llm_api_proxy::remote::CaMetadata {
        sha256: inspected.sha256.clone(),
        not_after: inspected.not_after,
        rotated_at: chrono::Utc::now() - chrono::Duration::days(30),
        name_constraints: inspected.name_constraints.expect("constraints").constraints,
    };
    std::fs::create_dir_all(state_dir).expect("state dir");
    let key = state_dir.join("ca-key.pem");
    std::fs::write(&key, &generated.key_pem).expect("key");
    // Owner-only, as the proxy keeps its CA, where the platform has modes;
    // a Windows file keeps its directory's ACL.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod key");
    }
    std::fs::write(state_dir.join("ca.pem"), &generated.cert_pem).expect("cert");
    std::fs::write(
        state_dir.join("ca.json"),
        serde_json::to_vec_pretty(&metadata).expect("metadata"),
    )
    .expect("metadata");
    inspected.sha256
}

/// Q26: a proxy whose CA predates the auth hosts keeps serving everything
/// else, refuses a capture session for a held Codex or grok account (and the
/// auth hosts themselves) with `remote_proxy_ca_rotation_required`, and
/// serves the held accounts after `serve-remote rotate-ca`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_logins_need_a_ca_that_permits_the_auth_hosts() {
    let mut log = TestLog::new("held_logins_need_a_ca_that_permits_the_auth_hosts");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(600)).await;
    let setup = held_setup(work.path(), &sim).await;
    for (agent, name, login) in [
        (
            ah_credentials::AgentSoftware::Codex,
            "held-codex",
            sim.new_login(Style::Codex).codex_auth_json(),
        ),
        (
            ah_credentials::AgentSoftware::Grok,
            "held-grok",
            sim.new_login(Style::Grok).grok_auth_json(),
        ),
    ] {
        add_login(&setup, agent, name, login, Some(THIS_DEVICE)).await;
    }
    let legacy_sha = write_pre_q26_ca(&setup.state_dir);
    let proxy = setup.start(&mut log, "pre-q26").await;
    log.check(
        proxy.ca_sha256 == legacy_sha,
        "the proxy starts on the existing CA",
    );
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);

    // Everything else is still served.
    let auth = device.session(&proxy, &ca_pem, "codex", HOST_CODEX_ACCOUNT).await;
    let (status, _, _) =
        connect_tunnel(proxy.addr(), &ca_pem, "api.openai.com:443", Some(&auth)).await;
    log.check(status == 200, "an API-key account is still served");

    // A held account is refused before the agent would start.
    for (agent, name) in [("codex", "held-codex"), ("grok", "held-grok")] {
        let response = device.open_session(&proxy, &ca_pem, agent, name).await;
        log.check(
            response.status == 502 && error_code(&response) == "remote_proxy_ca_rotation_required",
            format!(
                "the {agent} held account is refused ({} {})",
                response.status,
                error_code(&response)
            ),
        );
        log.check(
            response.body_text().contains("rotate-ca"),
            "the refusal names the fix",
        );
    }
    // The auth hosts themselves are refused with the same code.
    let (status, head, _) =
        connect_tunnel(proxy.addr(), &ca_pem, "auth.openai.com:443", Some(&auth)).await;
    log.check(
        status == 502,
        format!("CONNECT to an auth host is refused: {head:?}"),
    );
    log.check(
        proxy.output().contains("remote_proxy_ca_rotation_required"),
        "the proxy log says why",
    );

    // After rotate-ca the running proxy reloads and serves the held logins.
    setup.rotate_ca(&mut log);
    let ca_pem = setup.ca_pem();
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    let opened = loop {
        let response = device.open_session(&proxy, &ca_pem, "codex", "held-codex").await;
        if response.status == 201 || tokio::time::Instant::now() >= deadline {
            break response;
        }
        sleep(Duration::from_millis(200)).await;
    };
    log.check(
        opened.status == 201,
        format!(
            "after rotate-ca the held account is served: {}",
            opened.body_text()
        ),
    );
    let auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    log.check(
        device.request_h1(&proxy, &ca_pem, CODEX_HOST, &auth).await.status == 200,
        "a request with the held login is served after the rotation",
    );
    let (status, _, _) =
        connect_tunnel(proxy.addr(), &ca_pem, "auth.openai.com:443", Some(&auth)).await;
    log.check(
        status == 200,
        "the auth host is intercepted after the rotation",
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

// ---------------------------------------------------------------------------
// 6. The vault's view decides what the proxy serves (Q76 per credential)
// ---------------------------------------------------------------------------

/// The vault's view of one account, as the custodian's sync writes it into
/// the store's `accounts.toml`: the account entry's state and identity, and
/// this store's credential of it (its secret at the account's key path).
struct ViewOf {
    holder: &'static str,
    state: ah_credentials::vault_account::EntryState,
    custody: ah_credentials::vault_account::HolderCustody,
    serves: ah_credentials::vault_account::HolderServes,
    /// The credential's own identity, when it differs from the account's.
    other_identity: bool,
}

impl ViewOf {
    fn served() -> Self {
        Self {
            holder: THIS_DEVICE,
            state: ah_credentials::vault_account::EntryState::Active,
            custody: ah_credentials::vault_account::HolderCustody::Held,
            serves: ah_credentials::vault_account::HolderServes::LlmProxy,
            other_identity: false,
        }
    }
}

/// Write `view` into the registry entry of the Codex account `name`.
async fn set_view(setup: &ProxySetup, name: &str, view: ViewOf) {
    use ah_credentials::vault_account::{
        AccountIdentity, AccountVaultView, CredentialReuse, EntryState, IdentitySource,
        LocalCredential,
    };
    let config = credentials_config(setup);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let entry = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name)
        .expect("entry");
    let identity = "11".repeat(32);
    entry.vault = Some(AccountVaultView {
        state: EntryState::Active,
        retired_at: None,
        identity: Some(AccountIdentity {
            provider_account_sha256: identity.clone(),
            source: IdentitySource::Claims,
            limit_provider: "openai-chatgpt".into(),
        }),
        revision: 1,
        in_vault: true,
        metadata_only: false,
        unclaimed: false,
        identity_shared_with: Vec::new(),
        merged_into: None,
    });
    let mut holder = ah_credentials::HolderRecord::new(view.holder, "");
    holder.custody = Some(view.custody);
    holder.serves = Some(view.serves);
    if view.custody == ah_credentials::vault_account::HolderCustody::HandoverPending {
        holder.handover_from = Some(THIS_DEVICE.to_string());
    }
    entry.credentials = vec![LocalCredential {
        id: "c-0123456789ab".into(),
        label: "proxy-host".into(),
        kind: CredentialReuse::NonReusable,
        provider_account_sha256: if view.other_identity {
            "22".repeat(32)
        } else {
            identity
        },
        holder: Some(holder),
        state: view.state,
        key_path: Some(format!("keys/{name}/codex.json")),
        in_vault: true,
        revision: 1,
        ..LocalCredential::default()
    }];
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
}

/// Q76 per credential, on the custodian's proxy: the store's view of the
/// vault (what the custodian's sync recorded) decides what is served, at
/// every connection, whatever holder record the store keeps. Each Codex
/// login below has a holder record naming this host:
///
/// - the vault records it held here and served: served;
/// - held by another device (the other device's claim was earlier), or
///   handed over from here: not served (`remote_proxy_rotating_credential_unsupported`);
/// - retired, or of another identity than its account: not served
///   (`remote_proxy_account_inactive`);
/// - held here for the custodian's own agents (`serves = "device"`, the Free
///   login): listed, never served;
/// - held here and its key file gone: `remote_proxy_held_credential_missing`
///   (new), unless a handover journal explains it (inactive while it
///   resumes).
///
/// No refused login reaches the token endpoint; an unnamed session is
/// served by the one account that can be (the refusals are per account).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_vaults_view_decides_which_held_logins_are_served() {
    use ah_credentials::vault_account::{EntryState, HolderCustody, HolderServes};
    let mut log = TestLog::new("the_vaults_view_decides_which_held_logins_are_served");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let mut setup = held_setup(work.path(), &sim).await;
    // Only held logins: an unnamed session is served by whichever can be.
    setup.default_accounts.clear();
    setup.set_config_extra("");
    let names = [
        "served",
        "elsewhere",
        "handed-over",
        "retired",
        "mismatch",
        "device-only",
        "missing",
        "missing-journaled",
    ];
    let mut refresh_tokens = std::collections::BTreeMap::new();
    for name in names {
        let login = sim.new_login(Style::Codex);
        refresh_tokens.insert(name, login.refresh_token.clone());
        add_login(
            &setup,
            ah_credentials::AgentSoftware::Codex,
            name,
            login.codex_auth_json(),
            Some(THIS_DEVICE),
        )
        .await;
    }
    // The default Codex key account of the setup is removed, so that only
    // held logins can serve an unnamed session.
    {
        let config = credentials_config(&setup);
        let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
        registry.accounts.retain(|account| account.name != HOST_CODEX_ACCOUNT);
        ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    }
    set_view(&setup, "served", ViewOf::served()).await;
    set_view(
        &setup,
        "elsewhere",
        ViewOf {
            holder: OTHER_DEVICE,
            ..ViewOf::served()
        },
    )
    .await;
    set_view(
        &setup,
        "handed-over",
        ViewOf {
            holder: OTHER_DEVICE,
            custody: HolderCustody::HandoverPending,
            ..ViewOf::served()
        },
    )
    .await;
    set_view(
        &setup,
        "retired",
        ViewOf {
            state: EntryState::Retired,
            ..ViewOf::served()
        },
    )
    .await;
    set_view(
        &setup,
        "mismatch",
        ViewOf {
            other_identity: true,
            ..ViewOf::served()
        },
    )
    .await;
    set_view(
        &setup,
        "device-only",
        ViewOf {
            serves: HolderServes::Device,
            ..ViewOf::served()
        },
    )
    .await;
    set_view(&setup, "missing", ViewOf::served()).await;
    set_view(&setup, "missing-journaled", ViewOf::served()).await;
    for name in ["missing", "missing-journaled"] {
        std::fs::remove_file(setup.credentials_dir.join(format!("keys/{name}/codex.json")))
            .expect("delete the key file");
    }
    std::fs::write(
        setup.credentials_dir.join("keys/missing-journaled/.codex.handover.json"),
        serde_json::json!({
            "format": "ah-handover-journal/v1",
            "credential_id": "c-0123456789ab",
            "target": OTHER_DEVICE,
            "started_at": "2026-10-27T08:00:00Z",
            "refresh_token_sha256": sha256_hex(&refresh_tokens["missing-journaled"]),
            "step": "uploaded",
            "retired_key_file": "codex.json.retired-20261027T080000Z",
        })
        .to_string(),
    )
    .expect("write the handover journal");

    let proxy = setup.start(&mut log, "view").await;
    let ca_pem = setup.ca_pem();
    let device = Device::new(VALID_TOKEN);
    let expected = [
        ("served", 201, ""),
        (
            "elsewhere",
            403,
            llm_api_proxy::remote::ROTATING_CREDENTIAL_UNSUPPORTED,
        ),
        (
            "handed-over",
            403,
            llm_api_proxy::remote::ROTATING_CREDENTIAL_UNSUPPORTED,
        ),
        ("retired", 403, "remote_proxy_account_inactive"),
        ("mismatch", 403, "remote_proxy_account_inactive"),
        (
            "device-only",
            403,
            llm_api_proxy::remote::ROTATING_CREDENTIAL_UNSUPPORTED,
        ),
        (
            "missing",
            403,
            llm_api_proxy::remote::HELD_CREDENTIAL_MISSING,
        ),
        ("missing-journaled", 403, "remote_proxy_account_inactive"),
    ];
    for (account, status, code) in expected {
        let answer = device.open_session(&proxy, &ca_pem, "codex", account).await;
        log.line(format!(
            "{account}: {} {}",
            answer.status,
            answer.body_text()
        ));
        log.check(
            answer.status == status && (status == 201 || error_code(&answer) == code),
            format!("{account}: {status} {code}"),
        );
    }
    // An unnamed session gets the one account that can be served.
    let unnamed = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "unnamed-view-session", "agent": "codex" }),
    )
    .await;
    log.line(format!(
        "unnamed: {} {}",
        unnamed.status,
        unnamed.body_text()
    ));
    log.check(
        unnamed.status == 201
            && serde_json::from_slice::<serde_json::Value>(&unnamed.body)
                .is_ok_and(|body| body["account"] == "served"),
        "an unnamed session is served by the account the view allows",
    );
    let presented: Vec<String> = sim.grants().into_iter().map(|grant| grant.presented).collect();
    log.check(
        refresh_tokens
            .iter()
            .filter(|(name, _)| **name != "served")
            .all(|(_, token)| !presented.contains(token)),
        "no refused login reached the token endpoint",
    );
    // The view is read at every connection, not once at start: the next
    // sync's record of a retire applies to the next session.
    set_view(
        &setup,
        "served",
        ViewOf {
            state: EntryState::Retired,
            ..ViewOf::served()
        },
    )
    .await;
    let after_retire = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({
            "ah_session_id": "after-retire-view-session",
            "agent": "codex",
            "account": "served",
        }),
    )
    .await;
    log.line(format!(
        "served after the view retired it: {} {}",
        after_retire.status,
        after_retire.body_text()
    ));
    log.check(
        after_retire.status == 403 && error_code(&after_retire) == "remote_proxy_account_inactive",
        "a retire the view records after the proxy started applies to the next connection",
    );
}
