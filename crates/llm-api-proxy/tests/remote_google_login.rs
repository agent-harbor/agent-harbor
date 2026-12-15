// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! agy's Google login on the remote proxy (`specs/Remote-LLM-Proxy-Google-Logins.md`
//! § Google OAuth logins (agy), decision Q32; the per-host CA rule of Q26 as
//! amended).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port, with its own state directory and a real
//! temporary `ah-credentials` registry (`--credentials-dir`) holding an agy
//! Google login. Devices are test clients with a device token: TLS to the
//! listener, a capture session, then `CONNECT` tunnels carrying agy-shaped
//! requests with the placeholder credential.
//!
//! # Mocks
//!
//! - **Google simulator** (`support/rotating_provider.rs`, Google style): a
//!   loopback HTTPS server reached through `--route` for
//!   `oauth2.googleapis.com` (the token endpoint, agy's form-encoded grant
//!   with agy's client), `www.googleapis.com` (user info) and the Cloud Code
//!   hosts, trusted through `--upstream-ca-cert`. Google refresh tokens do
//!   not rotate, so a refresh answers a new short-lived access token only.
//!   Cloud Code and user-info requests succeed only with a current access
//!   token. Justification: no test may present a token to Google, and the
//!   real endpoint cannot be made to reject a refresh, fail or expire tokens
//!   on demand.
//! - **Static device-token verifier** (`--device-tokens`), as in the other
//!   remote-proxy tests.
//!
//! Every token, account and address here is a fake test value.

#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use rotating_provider::*;
use support::*;

const AGY_ACCOUNT: &str = "agy-work";
const CLOUD_CODE_HOST: &str = "daily-cloudcode-pa.googleapis.com";
const IDENTITY_HOST: &str = "www.googleapis.com";
const TOKEN_HOST: &str = "oauth2.googleapis.com";
/// A fake OAuth client secret: not Google's installed-app secret shape, so
/// no real-looking secret appears in the repository. The proxy reads it from
/// the account's recorded `google_oauth_client`, and the simulator accepts
/// it.
const FAKE_CLIENT_SECRET: &str = "fake-agy-oauth-client-secret";
const PLACEHOLDER: &str = "ah-proxy-managed";
/// The vault device id of the simulated proxy host (for the held Codex
/// login of the CA test).
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

fn credentials_config(setup: &ProxySetup) -> ah_credentials::CredentialsConfig {
    ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    }
}

/// A proxy setup routed to `sim` for agy's Google hosts (and the Codex and
/// Grok hosts), with `login` stored as [`AGY_ACCOUNT`]. The account is
/// recorded `rotating-token`, as releases before decision Q32 recorded agy
/// imports, to show the provider's semantics decide, not the recorded kind.
async fn google_setup(
    work: &Path,
    sim: &RotatingProviderSim,
    login: serde_json::Value,
) -> ProxySetup {
    let mut setup = ProxySetup::new(work).await;
    setup.routes.extend(sim.route_args());
    setup.routes.extend(sim.google_route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    sim.set_google_client(
        ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
        std::slice::from_ref(&FAKE_CLIENT_SECRET.to_string()),
    );
    setup
        .add_account(
            ah_credentials::AgentSoftware::AntiGravity,
            AGY_ACCOUNT,
            login,
        )
        .await;
    let config = credentials_config(&setup);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for entry in &mut registry.accounts {
        if entry.name == AGY_ACCOUNT {
            entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
        }
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    setup
}

/// `login` (an agy `StoredToken`) with the fake OAuth client recorded, as
/// `ah credentials add/import agy` records it on a proxy store.
fn with_fake_client(mut login: serde_json::Value) -> serde_json::Value {
    login["google_oauth_client"] = serde_json::json!({
        "client_id": ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
        "client_secret": FAKE_CLIENT_SECRET,
    });
    login
}

/// The stored payload of `name`.
async fn stored(setup: &ProxySetup, name: &str) -> serde_json::Value {
    let config = credentials_config(setup);
    let account = ah_credentials::storage::load_registry(&config)
        .await
        .expect("registry")
        .accounts
        .into_iter()
        .find(|account| account.name == name)
        .expect("entry");
    ah_credentials::storage::read_account_credentials(&config, &account, None)
        .await
        .expect("key file")
}

/// A device: its token and every byte the proxy sent it.
struct Device {
    received: Vec<u8>,
}

impl Device {
    fn new() -> Self {
        Self {
            received: Vec::new(),
        }
    }

    async fn open_session(
        &mut self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        agent: &str,
        account: &str,
    ) -> HttpResponse {
        let response = open_capture_session(
            proxy.addr(),
            ca_pem,
            VALID_TOKEN,
            &serde_json::json!({ "ah_session_id": "test-ah-session", "agent": agent, "account": account }),
        )
        .await;
        self.received.extend_from_slice(response.head.as_bytes());
        self.received.extend_from_slice(&response.body);
        response
    }

    /// `request` through a new tunnel to `host`; the answer, or the refusal
    /// of the `CONNECT` (its head only).
    async fn tunnel(
        &mut self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        host: &str,
        auth: &str,
        request: &str,
    ) -> HttpResponse {
        let (status, head, tunnel) =
            connect_tunnel(proxy.addr(), ca_pem, &format!("{host}:443"), Some(auth)).await;
        self.received.extend_from_slice(head.as_bytes());
        let Some(tunnel) = tunnel else {
            return HttpResponse {
                status,
                head,
                body: Vec::new(),
            };
        };
        let mut inner = tunnel_tls(tunnel, ca_pem, host).await.expect("TLS inside the tunnel");
        let response = exchange(&mut inner, request.as_bytes()).await;
        self.received.extend_from_slice(response.head.as_bytes());
        self.received.extend_from_slice(&response.body);
        response
    }

    /// One Cloud Code request carrying the placeholder, as the device's agy
    /// sends it.
    async fn cloud_code(&mut self, proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
        let body = r#"{"metadata":{"ideType":"ANTIGRAVITY"}}"#;
        let request = format!(
            "POST /v1internal:loadCodeAssist HTTP/1.1\r\nHost: {CLOUD_CODE_HOST}\r\ncontent-type: application/json\r\nauthorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        self.tunnel(proxy, ca_pem, CLOUD_CODE_HOST, auth, &request).await
    }

    /// A `GET` on the identity host.
    async fn identity_get(
        &mut self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        auth: &str,
        target: &str,
    ) -> HttpResponse {
        let request = format!(
            "GET {target} HTTP/1.1\r\nHost: {IDENTITY_HOST}\r\nauthorization: Bearer {PLACEHOLDER}\r\n\r\n"
        );
        self.tunnel(proxy, ca_pem, IDENTITY_HOST, auth, &request).await
    }

    /// A form-encoded `POST` to the token endpoint host.
    async fn token_post(
        &mut self,
        proxy: &ProxyProcess,
        ca_pem: &str,
        auth: &str,
        target: &str,
        form: &str,
    ) -> HttpResponse {
        let request = format!(
            "POST {target} HTTP/1.1\r\nHost: {TOKEN_HOST}\r\ncontent-type: application/x-www-form-urlencoded\r\ncontent-length: {}\r\n\r\n{form}",
            form.len()
        );
        self.tunnel(proxy, ca_pem, TOKEN_HOST, auth, &request).await
    }

    fn received_text(&self) -> String {
        String::from_utf8_lossy(&self.received).into_owned()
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
        format!("{label}: no issued access or refresh token"),
    );
}

/// The Google grants the simulator received.
fn google_grants(sim: &RotatingProviderSim) -> Vec<GrantRecord> {
    sim.grants().into_iter().filter(|grant| grant.style == Style::Google).collect()
}

/// The Google requests (Cloud Code, user info) the simulator received.
fn google_inferences(sim: &RotatingProviderSim) -> Vec<InferenceRecord> {
    sim.inferences()
        .into_iter()
        .filter(|record| record.style == Style::Google)
        .collect()
}

/// Spec § Google OAuth logins (agy): the capture session of an agy Google
/// account carries the `agy-google` descriptor; Cloud Code requests carry the
/// access token the proxy holds, never the placeholder; the access token is
/// refreshed on the proxy host once per expiry with agy's grant (the stored,
/// unchanged refresh token), and after an upstream `401`; the key file is
/// never rewritten; only the user-info lookup is forwarded to the identity
/// host; the device's own refresh with the placeholder is answered by the
/// proxy and reaches no simulator, and one with another refresh token is
/// refused; the device receives no token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agy_google_login_is_served_and_refreshed_on_the_proxy_host() {
    let mut log = TestLog::new("agy_google_login_is_served_and_refreshed_on_the_proxy_host");
    let work = tempfile::tempdir().expect("tempdir");
    // Access tokens fall due two seconds after they are issued (the proxy
    // refreshes five minutes before expiry; they live five minutes and two
    // seconds).
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(2)).await;
    let login = sim.new_login(Style::Google);
    let setup = google_setup(
        work.path(),
        &sim,
        with_fake_client(login.agy_stored_token()),
    )
    .await;
    let before = stored(&setup, AGY_ACCOUNT).await;
    let proxy = setup.start(&mut log, "google").await;
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();

    let opened = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!(
            "capture session for the agy account: {}",
            opened.body_text()
        ),
    );
    let issued: serde_json::Value = serde_json::from_slice(&opened.body).expect("201 JSON");
    log.check(
        issued["placeholder"]
            == serde_json::json!({ "shape": "agy-google", "auth_method": "consumer" }),
        format!(
            "the session carries the agy-google descriptor: {}",
            issued["placeholder"]
        ),
    );
    let auth = basic(&capture_session_id(&opened), VALID_TOKEN);

    // Several expiry cycles: every request is served with a current token.
    let cycles = 4;
    for cycle in 0..=cycles {
        let response = device.cloud_code(&proxy, &ca_pem, &auth).await;
        log.check(
            response.status == 200,
            format!(
                "Cloud Code request {cycle}: {} {}",
                response.status,
                response.body_text()
            ),
        );
        if cycle < cycles {
            sleep(Duration::from_millis(2_300)).await;
        }
    }
    let grants = google_grants(&sim);
    log.line(format!(
        "grants: {:?}",
        grants.iter().map(|grant| grant.outcome).collect::<Vec<_>>()
    ));
    log.check(
        grants.len() >= cycles && grants.len() <= cycles + 1,
        format!(
            "about one refresh per expiry ({} for {cycles} cycles)",
            grants.len()
        ),
    );
    log.check(
        grants
            .iter()
            .all(|grant| grant.presented == login.refresh_token && grant.outcome == "refreshed"),
        "every grant presented the stored refresh token with agy's client, and Google refreshed it",
    );
    log.check(
        google_inferences(&sim)
            .iter()
            .all(|record| record.status == 200 && !record.authorization.contains(PLACEHOLDER)),
        "every Cloud Code request upstream carried a current access token, never the placeholder",
    );

    // An upstream 401 refreshes the token before it is passed on.
    let grants_before = google_grants(&sim).len();
    sim.force_401(Style::Google);
    let rejected = device.cloud_code(&proxy, &ca_pem, &auth).await;
    log.check(
        rejected.status == 401,
        "the forced 401 is passed to the device",
    );
    log.check(
        google_grants(&sim).len() == grants_before + 1,
        "the proxy refreshed after the upstream 401",
    );
    let retried = device.cloud_code(&proxy, &ca_pem, &auth).await;
    log.check(
        retried.status == 200,
        "the retry is served with the new token",
    );

    // The identity host serves the user info and nothing else.
    let info = device
        .identity_get(&proxy, &ca_pem, &auth, "/oauth2/v2/userinfo?alt=json")
        .await;
    log.check(
        info.status == 200 && info.body_text().contains(GOOGLE_EMAIL),
        format!(
            "user info is forwarded with the login's token: {}",
            info.status
        ),
    );
    let inferences_before = google_inferences(&sim).len();
    let other = device.identity_get(&proxy, &ca_pem, &auth, "/drive/v3/files").await;
    log.check(
        other.status == 403 && error_code(&other) == "remote_proxy_identity_path_refused",
        format!(
            "another Google API on the identity host is refused: {}",
            other.status
        ),
    );
    log.check(
        google_inferences(&sim).len() == inferences_before,
        "the refused request reached no simulator",
    );

    // The device's own refresh: answered with a placeholder, never forwarded.
    let grants_before = google_grants(&sim).len();
    let form = format!(
        "grant_type=refresh_token&refresh_token={PLACEHOLDER}&client_id={}&client_secret=fake",
        ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID
    );
    let answered = device.token_post(&proxy, &ca_pem, &auth, "/token", &form).await;
    let answer: serde_json::Value = serde_json::from_slice(&answered.body).unwrap_or_default();
    log.check(
        answered.status == 200
            && answer["refresh_token"] == PLACEHOLDER
            && answer["access_token"]
                .as_str()
                .is_some_and(ah_credentials::held_placeholder::is_placeholder_token),
        format!(
            "the placeholder refresh is answered with a placeholder: {}",
            answered.status
        ),
    );
    let real = device
        .token_post(
            &proxy,
            &ca_pem,
            &auth,
            "/token",
            "grant_type=refresh_token&refresh_token=fake-device-own-refresh&client_id=x",
        )
        .await;
    log.check(
        real.status == 403 && error_code(&real) == "remote_proxy_device_refresh_token_refused",
        format!(
            "a refresh with another refresh token is refused: {}",
            real.status
        ),
    );
    let device_code = device
        .token_post(
            &proxy,
            &ca_pem,
            &auth,
            "/device/code",
            "client_id=x&scope=openid",
        )
        .await;
    log.check(
        device_code.status == 403 && error_code(&device_code) == "remote_proxy_auth_host_refused",
        "a device-code request is refused",
    );
    log.check(
        google_grants(&sim).len() == grants_before,
        "no device refresh reached the simulated Google token endpoint",
    );
    log.check(
        sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "the simulator never saw the placeholder refresh token",
    );

    // Nothing written back; nothing leaked to the device.
    log.check(
        stored(&setup, AGY_ACCOUNT).await == before,
        "the key file is unchanged (the refreshed access token lives in memory)",
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
    log.check(
        !proxy.output().contains(&login.refresh_token),
        "the proxy log names no refresh token",
    );
}

/// Write a CA into `state_dir` as a proxy rotated for decision Q26 (before
/// Q32) generated it: name-constrained to the provider hosts, the public
/// name, `auth.openai.com` and `auth.x.ai`, without `oauth2.googleapis.com`
/// and `www.googleapis.com`.
fn write_q26_ca(state_dir: &Path) -> String {
    use llm_api_proxy::remote::ca;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    let public: ca::PublicName = PUBLIC_NAME.parse().expect("public name");
    let mut constraints = ca::name_constraints_for(std::slice::from_ref(&public));
    constraints
        .permitted_dns
        .retain(|host| host != TOKEN_HOST && host != IDENTITY_HOST);
    let generated = ca::generate_with_constraints("q26-remote-proxy-ca", &constraints, 3650)
        .expect("generate CA");
    let inspected = ca::inspect(&generated.cert_pem).expect("inspect CA");
    let metadata = llm_api_proxy::remote::CaMetadata {
        sha256: inspected.sha256.clone(),
        not_after: inspected.not_after,
        rotated_at: chrono::Utc::now() - chrono::Duration::days(1),
        name_constraints: inspected.name_constraints.expect("constraints").constraints,
    };
    std::fs::create_dir_all(state_dir).expect("state dir");
    #[cfg(unix)]
    std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let key = state_dir.join("ca-key.pem");
    std::fs::write(&key, &generated.key_pem).expect("key");
    #[cfg(unix)]
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod key");
    std::fs::write(state_dir.join("ca.pem"), &generated.cert_pem).expect("cert");
    std::fs::write(
        state_dir.join("ca.json"),
        serde_json::to_vec_pretty(&metadata).expect("metadata"),
    )
    .expect("metadata");
    inspected.sha256
}

/// Failures: a refresh Google rejects is `remote_proxy_google_login_needs_login`
/// at the capture session and is not retried until the login changes; a
/// `5xx` is `..._refresh_unavailable` with `Retry-After`; a `gcp` login is
/// not served. And Q26 per host: under a CA rotated for the Codex and grok
/// auth hosts only, an agy Google session is refused with
/// `remote_proxy_ca_rotation_required` while a held Codex login is served,
/// and both are served after `rotate-ca`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn google_login_failures_and_the_per_host_ca_rule() {
    let mut log = TestLog::new("google_login_failures_and_the_per_host_ca_rule");
    let work = tempfile::tempdir().expect("tempdir");
    // Lifetime zero: a stored access token is already inside the refresh
    // margin, so the capture session refreshes.
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(0)).await;
    let rejected_login = sim.new_login(Style::Google);
    let mut setup = google_setup(
        work.path(),
        &sim,
        with_fake_client(rejected_login.agy_stored_token()),
    )
    .await;
    let transient_login = sim.new_login(Style::Google);
    setup
        .add_account(
            ah_credentials::AgentSoftware::AntiGravity,
            "agy-transient",
            with_fake_client(transient_login.agy_stored_token()),
        )
        .await;
    setup
        .add_account(
            ah_credentials::AgentSoftware::AntiGravity,
            "agy-ok",
            with_fake_client(sim.new_login(Style::Google).agy_stored_token()),
        )
        .await;
    // A recorded client whose first secret candidate is wrong: the refresher
    // tries the next one (a wrong secret is `invalid_client`).
    let mut candidates = sim.new_login(Style::Google).agy_stored_token();
    candidates["google_oauth_client"] = serde_json::json!({
        "client_id": ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
        "client_secret": ["fake-wrong-candidate-secret", FAKE_CLIENT_SECRET],
    });
    setup
        .add_account(
            ah_credentials::AgentSoftware::AntiGravity,
            "agy-candidates",
            candidates,
        )
        .await;
    // No recorded client: the login cannot be refreshed.
    setup
        .add_account(
            ah_credentials::AgentSoftware::AntiGravity,
            "agy-no-client",
            sim.new_login(Style::Google).agy_stored_token(),
        )
        .await;
    let mut gcp = with_fake_client(sim.new_login(Style::Google).agy_stored_token());
    gcp["auth_method"] = serde_json::json!("gcp");
    setup
        .add_account(ah_credentials::AgentSoftware::AntiGravity, "agy-gcp", gcp)
        .await;
    // A held Codex login, for the per-host CA check.
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        serde_json::json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
    )
    .expect("this-device.json");
    setup
        .add_account(
            ah_credentials::AgentSoftware::Codex,
            "held-codex",
            sim.new_login(Style::Codex).codex_auth_json(),
        )
        .await;
    let config = credentials_config(&setup);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for entry in &mut registry.accounts {
        if entry.name == "held-codex" {
            entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
            entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
        }
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    setup.set_default_account("codex", "held-codex");
    let q26_sha = write_q26_ca(&setup.state_dir);
    let proxy = setup.start(&mut log, "google-failures").await;
    log.check(proxy.ca_sha256 == q26_sha, "the proxy starts on the Q26 CA");
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();

    // Q26 per host: the held Codex login is served, the Google one is not.
    let codex = device.open_session(&proxy, &ca_pem, "codex", "held-codex").await;
    log.check(
        codex.status == 201,
        format!(
            "a held Codex login is served under the Q26 CA: {}",
            codex.body_text()
        ),
    );
    let agy = device.open_session(&proxy, &ca_pem, "agy", "agy-transient").await;
    log.check(
        agy.status == 502 && error_code(&agy) == "remote_proxy_ca_rotation_required",
        format!(
            "the agy Google login needs the rotation: {} {}",
            agy.status,
            error_code(&agy)
        ),
    );
    let codex_auth = basic(&capture_session_id(&codex), VALID_TOKEN);
    let (status, head, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{TOKEN_HOST}:443"),
        Some(&codex_auth),
    )
    .await;
    log.check(
        status == 502,
        format!(
            "the Google token host is refused under the Q26 CA (remote_proxy_ca_rotation_required \
             stays 502, Q111): {head:?}"
        ),
    );
    let (status, _, _) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        "auth.openai.com:443",
        Some(&codex_auth),
    )
    .await;
    log.check(status == 200, "the Codex auth host is still intercepted");

    setup.rotate_ca(&mut log);
    let ca_pem = setup.ca_pem();
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    let served = loop {
        let response = device.open_session(&proxy, &ca_pem, "agy", "agy-ok").await;
        if response.status == 201 || tokio::time::Instant::now() >= deadline {
            break response;
        }
        sleep(Duration::from_millis(200)).await;
    };
    log.check(
        served.status == 201,
        format!(
            "after rotate-ca the agy Google login is served: {}",
            served.body_text()
        ),
    );

    // Secret candidates: the wrong one is refused as `invalid_client` before
    // the refresh token is looked at, and the next one is accepted.
    let grants_before = google_grants(&sim).len();
    let candidates = device.open_session(&proxy, &ca_pem, "agy", "agy-candidates").await;
    log.check(
        candidates.status == 201,
        format!(
            "a login whose first secret candidate is wrong is served: {} {}",
            candidates.status,
            candidates.body_text()
        ),
    );
    log.check(
        google_grants(&sim).len() == grants_before + 1,
        "exactly one grant reached the token endpoint with an accepted client",
    );
    let grants_before = google_grants(&sim).len();
    let no_client = device.open_session(&proxy, &ca_pem, "agy", "agy-no-client").await;
    log.check(
        no_client.status == 502
            && error_code(&no_client) == "remote_proxy_google_login_needs_login"
            && no_client.body_text().contains("oauth_client_unavailable"),
        format!(
            "a login without a recorded OAuth client needs a login: {} {}",
            no_client.status,
            no_client.body_text()
        ),
    );
    // Decision Q51: the message says what is missing, never that Google
    // rejected a refresh that was not attempted.
    log.check(
        no_client.body_text().contains("has no Google OAuth client recorded")
            && no_client.body_text().contains("no refresh was attempted")
            && !no_client.body_text().contains("Google rejected"),
        format!(
            "the missing client is named as such: {}",
            no_client.body_text()
        ),
    );
    log.check(
        google_grants(&sim).len() == grants_before,
        "a login without a client sends no grant",
    );

    // A transient failure answers 503 with Retry-After.
    sim.inject(Style::Google, Inject::ServerError);
    let transient = device.open_session(&proxy, &ca_pem, "agy", "agy-transient").await;
    log.check(
        transient.status == 503
            && error_code(&transient) == "remote_proxy_google_login_refresh_unavailable"
            && transient.head.to_ascii_lowercase().contains("retry-after:"),
        format!(
            "a 5xx is refresh_unavailable with Retry-After: {} {}",
            transient.status,
            error_code(&transient)
        ),
    );

    sim.inject(Style::Google, Inject::InvalidGrant);
    let rejected = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        rejected.status == 502 && error_code(&rejected) == "remote_proxy_google_login_needs_login",
        format!(
            "a rejected refresh needs a login: {} {}",
            rejected.status,
            error_code(&rejected)
        ),
    );
    log.check(
        rejected.body_text().contains("ah credentials import agy"),
        "the refusal names the fix",
    );
    log.check(
        rejected.body_text().contains("Google rejected the refresh")
            && !rejected.body_text().contains("no refresh was attempted"),
        format!("a real rejection says so: {}", rejected.body_text()),
    );
    let grants = google_grants(&sim).len();
    let again = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        error_code(&again) == "remote_proxy_google_login_needs_login"
            && google_grants(&sim).len() == grants,
        "the rejection is remembered: no second grant for the same refresh token",
    );

    let gcp = device.open_session(&proxy, &ca_pem, "agy", "agy-gcp").await;
    log.check(
        gcp.status == 403 && error_code(&gcp) == "remote_proxy_unsupported_credential",
        format!("a gcp login is not served: {}", error_code(&gcp)),
    );
    log.check(
        proxy.output().contains("remote_proxy_google_login_needs_login"),
        "the proxy log names the failure",
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

// ---------------------------------------------------------------------------
// Gemini CLI (decision Q48)
// ---------------------------------------------------------------------------

const GEMINI_LOGIN_ACCOUNT: &str = "gemini-google";
const GEMINI_KEY_ACCOUNT: &str = "gemini-key";
/// The Gemini API key the proxy host stores (a fake test value the
/// simulated Gemini API accepts).
const GEMINI_KEY: &str = "fake-proxy-host-gemini-api-key";
const CODE_ASSIST_HOST: &str = "cloudcode-pa.googleapis.com";
const GEMINI_API_HOST: &str = "generativelanguage.googleapis.com";

/// One request on `host` through a new tunnel.
async fn request_on(
    device: &mut Device,
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    host: &str,
    head_and_body: String,
) -> HttpResponse {
    device.tunnel(proxy, ca_pem, host, auth, &head_and_body).await
}

/// A Code Assist request as Gemini CLI sends it with its (placeholder)
/// access token.
fn code_assist_request(bearer: &str) -> String {
    let body = r#"{"metadata":{"ideType":"IDE_UNSPECIFIED","pluginType":"GEMINI"}}"#;
    format!(
        "POST /v1internal:loadCodeAssist HTTP/1.1\r\nHost: {CODE_ASSIST_HOST}\r\ncontent-type: application/json\r\nauthorization: Bearer {bearer}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A Gemini API request as Gemini CLI sends it with an API key (the
/// remote-mode placeholder, in the header and the query).
fn gemini_api_request() -> String {
    let body = r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
    format!(
        "POST /v1beta/models/gemini-test:generateContent?key={PLACEHOLDER} HTTP/1.1\r\nHost: {GEMINI_API_HOST}\r\ncontent-type: application/json\r\nx-goog-api-key: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Spec § Gemini CLI (decision Q48): a Gemini CLI Google login is served
/// without custody like agy's. Its capture session carries the
/// `gemini-google` descriptor; Code Assist requests on
/// `cloudcode-pa.googleapis.com` carry the access token the proxy refreshes
/// with Gemini CLI's client (the stored refresh token, unchanged), never the
/// placeholder; Gemini CLI's token-info lookup of its placeholder and its
/// placeholder refresh are answered on `oauth2.googleapis.com` without
/// reaching the simulator (zero placeholder grants upstream), and a lookup
/// of any other token is refused; the login's token never reaches the Gemini
/// API. A Gemini API-key account is presented on the Gemini API only, in
/// `x-goog-api-key` in place of the device's placeholder (the query key is
/// removed). The device receives no token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gemini_google_login_and_api_key_are_served_on_their_own_hosts() {
    let mut log = TestLog::new("gemini_google_login_and_api_key_are_served_on_their_own_hosts");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(2)).await;
    let mut setup = ProxySetup::new(work.path()).await;
    setup.routes.extend(sim.route_args());
    setup.routes.extend(sim.google_route_args());
    setup.routes.extend(sim.gemini_route_args());
    setup.upstream_ca = Some(sim.ca_path.clone());
    sim.set_google_client(
        ah_credentials::google_login::GEMINI_CLIENT_ID,
        std::slice::from_ref(&FAKE_CLIENT_SECRET.to_string()),
    );
    sim.add_gemini_key(GEMINI_KEY);
    let login = sim.new_login(Style::Google);
    let mut stored_login = login.gemini_stored_login();
    // As `ah credentials import gemini` records the client on a proxy store
    // (the id defaults to Gemini CLI's).
    stored_login["google_oauth_client"] =
        serde_json::json!({ "client_secret": FAKE_CLIENT_SECRET });
    setup
        .add_account(
            ah_credentials::AgentSoftware::Gemini,
            GEMINI_LOGIN_ACCOUNT,
            stored_login,
        )
        .await;
    setup
        .add_account(
            ah_credentials::AgentSoftware::Gemini,
            GEMINI_KEY_ACCOUNT,
            serde_json::json!({ "GEMINI_API_KEY": GEMINI_KEY }),
        )
        .await;
    // Recorded `rotating-token`, as releases before Q48 recorded a Gemini
    // login: the provider's semantics decide, not the recorded kind.
    let config = credentials_config(&setup);
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    for entry in &mut registry.accounts {
        if entry.name == GEMINI_LOGIN_ACCOUNT {
            entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
        }
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    let before = stored(&setup, GEMINI_LOGIN_ACCOUNT).await;
    let proxy = setup.start(&mut log, "gemini").await;
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();

    // --- The Google login.
    let opened = device.open_session(&proxy, &ca_pem, "gemini", GEMINI_LOGIN_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!(
            "capture session for the Gemini CLI login: {}",
            opened.body_text()
        ),
    );
    let issued: serde_json::Value = serde_json::from_slice(&opened.body).expect("201 JSON");
    log.check(
        issued["placeholder"] == serde_json::json!({ "shape": "gemini-google" }),
        format!(
            "the session carries the gemini-google descriptor: {}",
            issued["placeholder"]
        ),
    );
    let auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    let placeholder_access =
        ah_credentials::held_placeholder::placeholder_access_token(chrono::Utc::now());
    for cycle in 0..=2 {
        let response = request_on(
            &mut device,
            &proxy,
            &ca_pem,
            &auth,
            CODE_ASSIST_HOST,
            code_assist_request(&placeholder_access),
        )
        .await;
        log.check(
            response.status == 200,
            format!(
                "Code Assist request {cycle}: {} {}",
                response.status,
                response.body_text()
            ),
        );
        if cycle < 2 {
            sleep(Duration::from_millis(2_300)).await;
        }
    }
    let grants = google_grants(&sim);
    log.check(
        grants.len() >= 2
            && grants.iter().all(|grant| {
                grant.presented == login.refresh_token && grant.outcome == "refreshed"
            }),
        format!(
            "the proxy refreshed on expiry with Gemini CLI's client and the stored refresh token \
             ({} grants)",
            grants.len()
        ),
    );
    let code_assist: Vec<InferenceRecord> = google_inferences(&sim)
        .into_iter()
        .filter(|record| record.path.starts_with("/v1internal:"))
        .collect();
    log.check(
        code_assist.len() == 3
            && code_assist.iter().all(|record| {
                record.status == 200
                    && record.authorization.starts_with("Bearer google-at-")
                    && !record.authorization.contains("agent-harbor-llm-proxy-placeholder")
            }),
        format!(
            "every Code Assist request upstream carried the proxy's access token: {:?}",
            code_assist.iter().map(|record| record.status).collect::<Vec<_>>()
        ),
    );
    let info = device.identity_get(&proxy, &ca_pem, &auth, "/oauth2/v2/userinfo").await;
    log.check(
        info.status == 200 && info.body_text().contains(GOOGLE_EMAIL),
        format!(
            "Gemini CLI's user-info lookup is forwarded: {}",
            info.status
        ),
    );

    // Gemini CLI's token-info check of its stored login, answered from the
    // placeholder; any other token is refused; neither is forwarded.
    let inferences_before = sim.inferences().len();
    let token_info = |bearer: &str| {
        format!(
            "POST /tokeninfo HTTP/1.1\r\nHost: {TOKEN_HOST}\r\ncontent-type: application/x-www-form-urlencoded\r\nauthorization: Bearer {bearer}\r\ncontent-length: 0\r\n\r\n"
        )
    };
    let answered = request_on(
        &mut device,
        &proxy,
        &ca_pem,
        &auth,
        TOKEN_HOST,
        token_info(&placeholder_access),
    )
    .await;
    let answer: serde_json::Value = serde_json::from_slice(&answered.body).unwrap_or_default();
    log.check(
        answered.status == 200
            && answer["scope"] == ah_credentials::google_login::GEMINI_OAUTH_SCOPES
            && answer["aud"] == ah_credentials::google_login::GEMINI_CLIENT_ID
            && answer["expires_in"].as_i64().is_some_and(|secs| secs > 3600),
        format!(
            "the placeholder's token-info lookup is answered: {} {answer}",
            answered.status
        ),
    );
    let other = request_on(
        &mut device,
        &proxy,
        &ca_pem,
        &auth,
        TOKEN_HOST,
        token_info("fake-device-own-access-token"),
    )
    .await;
    log.check(
        other.status == 403 && error_code(&other) == "remote_proxy_auth_host_refused",
        format!(
            "a token-info lookup of another token is refused: {}",
            other.status
        ),
    );
    log.check(
        sim.inferences().len() == inferences_before,
        "no token-info lookup reached the simulator",
    );

    // Gemini CLI's own refresh of its placeholder.
    let grants_before = google_grants(&sim).len();
    let form = format!(
        "refresh_token={PLACEHOLDER}&client_id={}&client_secret=fake&grant_type=refresh_token",
        ah_credentials::google_login::GEMINI_CLIENT_ID
    );
    let refreshed = device.token_post(&proxy, &ca_pem, &auth, "/token", &form).await;
    let answer: serde_json::Value = serde_json::from_slice(&refreshed.body).unwrap_or_default();
    log.check(
        refreshed.status == 200
            && answer["refresh_token"] == PLACEHOLDER
            && answer["access_token"]
                .as_str()
                .is_some_and(ah_credentials::held_placeholder::is_placeholder_token),
        format!(
            "the placeholder refresh is answered with a placeholder: {}",
            refreshed.status
        ),
    );
    log.check(
        google_grants(&sim).len() == grants_before
            && sim.grants().iter().all(|grant| grant.presented != PLACEHOLDER),
        "zero placeholder grants reached the simulated Google token endpoint",
    );

    // The login's token never reaches the Gemini API.
    let refused = request_on(
        &mut device,
        &proxy,
        &ca_pem,
        &auth,
        GEMINI_API_HOST,
        gemini_api_request(),
    )
    .await;
    log.check(
        refused.status != 200 && sim.gemini_api_requests().is_empty(),
        format!(
            "a Gemini API request on the Google-login session is refused before upstream: {}",
            refused.status
        ),
    );

    // --- The API key.
    let opened = device.open_session(&proxy, &ca_pem, "gemini", GEMINI_KEY_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!(
            "capture session for the Gemini API key: {}",
            opened.body_text()
        ),
    );
    let issued: serde_json::Value = serde_json::from_slice(&opened.body).expect("201 JSON");
    log.check(
        issued.get("placeholder").is_none_or(serde_json::Value::is_null),
        format!("an API key has no placeholder login: {issued}"),
    );
    let key_auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    let served = request_on(
        &mut device,
        &proxy,
        &ca_pem,
        &key_auth,
        GEMINI_API_HOST,
        gemini_api_request(),
    )
    .await;
    let requests = sim.gemini_api_requests();
    log.check(
        served.status == 200
            && served.body_text().contains(SIM_ANSWER_TEXT)
            && requests.len() == 1
            && requests[0].key == GEMINI_KEY
            && requests[0].path == "/v1beta/models/gemini-test:generateContent",
        format!(
            "the API key is presented on the Gemini API in place of the placeholder: {} {:?}",
            served.status,
            requests.iter().map(|record| (&record.path, record.status)).collect::<Vec<_>>()
        ),
    );
    let code_assist_before = google_inferences(&sim).len();
    let not_served = request_on(
        &mut device,
        &proxy,
        &ca_pem,
        &key_auth,
        CODE_ASSIST_HOST,
        code_assist_request(PLACEHOLDER),
    )
    .await;
    log.check(
        not_served.status != 200 && google_inferences(&sim).len() == code_assist_before,
        format!(
            "Code Assist on the API-key session is refused before upstream: {}",
            not_served.status
        ),
    );

    log.check(
        stored(&setup, GEMINI_LOGIN_ACCOUNT).await == before,
        "the key file is unchanged (the refreshed access token lives in memory)",
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
    log.check(
        !device.received_text().contains(GEMINI_KEY),
        "the device never received the API key",
    );
    log.check(
        !proxy.output().contains(&login.refresh_token) && !proxy.output().contains(GEMINI_KEY),
        "the proxy log names no refresh token or key",
    );
}

// ---------------------------------------------------------------------------
// agy's cloud Remote Agents on `aicode.googleapis.com` (RLP-AREQ9)
// ---------------------------------------------------------------------------

const AICODE_HOST: &str = "aicode.googleapis.com";
const JETSKI: &str = "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService";

/// One gRPC call the simulated `aicode.googleapis.com` received.
#[derive(Debug, Clone)]
struct GrpcCall {
    path: String,
    authorization: String,
    te: String,
    content_type: String,
    /// The request messages, unframed.
    messages: Vec<Vec<u8>>,
}

/// A gRPC length-prefixed message: uncompressed flag, big-endian length,
/// payload (<https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md>,
/// "Length-Prefixed-Message").
fn grpc_frame(payload: &[u8]) -> bytes::Bytes {
    let mut framed = Vec::with_capacity(5 + payload.len());
    framed.push(0);
    framed.extend_from_slice(&u32::try_from(payload.len()).expect("small").to_be_bytes());
    framed.extend_from_slice(payload);
    framed.into()
}

/// The messages of a gRPC body.
fn grpc_messages(mut body: &[u8]) -> Vec<Vec<u8>> {
    let mut messages = Vec::new();
    while body.len() >= 5 {
        let len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if body.len() < 5 + len {
            break;
        }
        messages.push(body[5..5 + len].to_vec());
        body = &body[5 + len..];
    }
    messages
}

/// The simulated `aicode.googleapis.com`: a loopback gRPC server over TLS
/// with ALPN `h2` only, as Google's frontends serve gRPC, which records every
/// call and answers by method:
///
/// - `CreateProject` (unary): one message, then trailers `grpc-status: 0`
///   and a custom `x-sim-trailer`;
/// - `StreamAgentStateUpdates` (server streaming): three messages sent as
///   separate DATA frames with a pause between them, then `grpc-status: 0`;
/// - `GetConversation`: no message, trailers `grpc-status: 5`
///   (`NOT_FOUND`) with a `grpc-message`;
/// - any call carrying the placeholder bearer: `grpc-status: 16`
///   (`UNAUTHENTICATED`), as Google answers the placeholder;
/// - the bidirectional methods (`StreamVoice`, `StreamAudioTranscription`,
///   `BidiGenerateContent`), full duplex ([`AicodeSim::answer_bidi`]): the
///   answer to the first message is sent before the request stream ends,
///   and each call is recorded as a [`BidiCall`].
struct AicodeSim {
    addr: SocketAddr,
    ca_pem: String,
    calls: Arc<std::sync::Mutex<Vec<GrpcCall>>>,
    bidi: Arc<std::sync::Mutex<Vec<BidiCall>>>,
    task: tokio::task::JoinHandle<()>,
}

/// The bidirectional methods of agy 1.5.18 on `aicode.googleapis.com`.
const BIDI_METHODS: [&str; 3] = [
    "StreamVoice",
    "StreamAudioTranscription",
    "BidiGenerateContent",
];

/// One bidirectional call the simulated `aicode.googleapis.com` served.
#[derive(Debug, Clone)]
struct BidiCall {
    path: String,
    authorization: String,
    te: String,
    /// The request messages received, unframed.
    messages: Vec<Vec<u8>>,
    /// The request stream was still open when the first message arrived:
    /// the proxy forwarded it before the agent ended its request.
    first_message_while_open: bool,
    /// How the request stream ended after the first answer: `"end"` (its
    /// end of stream after the second message), `"reset"`, or `"eof"` (an
    /// end of stream with no second message).
    ended: &'static str,
}

/// The next gRPC message of `body`, unframed, reading DATA frames (and
/// releasing their flow-control capacity) into `buf` until one is whole;
/// `None` at the end of the stream.
async fn next_grpc_message(
    body: &mut h2::RecvStream,
    buf: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, h2::Error> {
    loop {
        if buf.len() >= 5 {
            let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
            if buf.len() >= 5 + len {
                let message = buf[5..5 + len].to_vec();
                buf.drain(..5 + len);
                return Ok(Some(message));
            }
        }
        match body.data().await {
            Some(chunk) => {
                let chunk = chunk?;
                let _ = body.flow_control().release_capacity(chunk.len());
                buf.extend_from_slice(&chunk);
            }
            None => return Ok(None),
        }
    }
}

impl Drop for AicodeSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl AicodeSim {
    async fn start() -> Self {
        let ca = generate_ca("agent-harbor-test-aicode-ca").expect("aicode CA");
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["localhost".to_string()])
            .expect("aicode leaf");
        let mut tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("aicode TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(leaf.cert_der),
                    CertificateDer::from(ca.cert_der),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("aicode TLS config");
        // gRPC is HTTP/2 only: a client that cannot negotiate h2 fails the
        // handshake rather than falling back to HTTP/1.1.
        tls.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind aicode sim");
        let addr = listener.local_addr().expect("aicode sim addr");
        let calls: Arc<std::sync::Mutex<Vec<GrpcCall>>> = Arc::default();
        let bidi: Arc<std::sync::Mutex<Vec<BidiCall>>> = Arc::default();
        let recorded = calls.clone();
        let recorded_bidi = bidi.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let recorded = recorded.clone();
                let recorded_bidi = recorded_bidi.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Ok(mut connection) = h2::server::handshake(tls).await else {
                        return;
                    };
                    while let Some(Ok((request, respond))) = connection.accept().await {
                        let recorded = recorded.clone();
                        let recorded_bidi = recorded_bidi.clone();
                        tokio::spawn(async move {
                            let method = request.uri().path().rsplit('/').next().unwrap_or("");
                            if BIDI_METHODS.contains(&method) {
                                let _ = Self::answer_bidi(request, respond, recorded_bidi).await;
                            } else {
                                let _ = Self::answer(request, respond, recorded).await;
                            }
                        });
                    }
                });
            }
        });
        Self {
            addr,
            ca_pem: ca.cert_pem,
            calls,
            bidi,
            task,
        }
    }

    /// A bidirectional call, full duplex as Google's voice methods are: read
    /// the first message, answer it (`<method>:reply-1`) with the request
    /// stream still open, then read on. A second message is answered by
    /// `<method>:reply-2` and, once the request stream ends, the trailers
    /// `grpc-status: 0`, `grpc-message` and a custom `x-sim-trailer`. The
    /// call is recorded when its request stream has ended or been reset.
    async fn answer_bidi(
        request: http::Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<bytes::Bytes>,
        recorded: Arc<std::sync::Mutex<Vec<BidiCall>>>,
    ) -> Result<(), h2::Error> {
        let (parts, mut body) = request.into_parts();
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        let path = parts.uri.path().to_string();
        let method = path.rsplit('/').next().unwrap_or_default().to_string();
        let mut buf = Vec::new();
        let mut messages: Vec<Vec<u8>> =
            next_grpc_message(&mut body, &mut buf).await?.into_iter().collect();
        let first_message_while_open = !messages.is_empty() && !body.is_end_stream();
        let mut call = BidiCall {
            path,
            authorization: header("authorization"),
            te: header("te"),
            messages: Vec::new(),
            first_message_while_open,
            ended: "eof",
        };
        let head = http::Response::builder()
            .status(200)
            .header("content-type", "application/grpc")
            .body(())
            .expect("head");
        let mut stream = respond.send_response(head, false)?;
        if call.authorization.contains(PLACEHOLDER) {
            call.messages = messages;
            recorded.lock().expect("bidi calls").push(call);
            let mut map = http::HeaderMap::new();
            map.insert("grpc-status", "16".parse().expect("status"));
            return stream.send_trailers(map);
        }
        stream.send_data(grpc_frame(format!("{method}:reply-1").as_bytes()), false)?;
        let second = next_grpc_message(&mut body, &mut buf).await;
        call.ended = match second {
            Ok(Some(message)) => {
                messages.push(message);
                // The request stream must end after the second message.
                match next_grpc_message(&mut body, &mut buf).await {
                    Ok(None) => "end",
                    Ok(Some(_)) => "more",
                    Err(_) => "reset",
                }
            }
            Ok(None) => "eof",
            Err(_) => "reset",
        };
        call.messages = messages;
        let ended = call.ended;
        recorded.lock().expect("bidi calls").push(call);
        if ended != "end" {
            return Ok(());
        }
        stream.send_data(grpc_frame(format!("{method}:reply-2").as_bytes()), false)?;
        let mut map = http::HeaderMap::new();
        map.insert("grpc-status", "0".parse().expect("status"));
        map.insert("grpc-message", "voice ok".parse().expect("message"));
        map.insert("x-sim-trailer", "bidi-ok".parse().expect("trailer"));
        stream.send_trailers(map)
    }

    async fn answer(
        request: http::Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<bytes::Bytes>,
        recorded: Arc<std::sync::Mutex<Vec<GrpcCall>>>,
    ) -> Result<(), h2::Error> {
        let (parts, mut body) = request.into_parts();
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        let mut bytes = Vec::new();
        while let Some(chunk) = body.data().await {
            let chunk = chunk?;
            body.flow_control().release_capacity(chunk.len())?;
            bytes.extend_from_slice(&chunk);
        }
        let call = GrpcCall {
            path: parts.uri.path().to_string(),
            authorization: header("authorization"),
            te: header("te"),
            content_type: header("content-type"),
            messages: grpc_messages(&bytes),
        };
        recorded.lock().expect("calls").push(call.clone());
        let head = http::Response::builder()
            .status(200)
            .header("content-type", "application/grpc")
            .body(())
            .expect("head");
        let mut stream = respond.send_response(head, false)?;
        let trailers = |status: &str, message: Option<&str>| {
            let mut map = http::HeaderMap::new();
            map.insert("grpc-status", status.parse().expect("status"));
            if let Some(message) = message {
                map.insert("grpc-message", message.parse().expect("message"));
            }
            map
        };
        if call.authorization.contains(PLACEHOLDER) {
            return stream.send_trailers(trailers("16", Some("placeholder credential")));
        }
        let method = call.path.rsplit('/').next().unwrap_or_default();
        match method {
            "CreateProject" => {
                stream.send_data(grpc_frame(b"project:cli-project-m4"), false)?;
                let mut map = trailers("0", None);
                map.insert("x-sim-trailer", "unary-ok".parse().expect("trailer"));
                stream.send_trailers(map)
            }
            "StreamAgentStateUpdates" => {
                for update in ["state:1", "state:2", "state:3"] {
                    stream.send_data(grpc_frame(update.as_bytes()), false)?;
                    sleep(Duration::from_millis(50)).await;
                }
                stream.send_trailers(trailers("0", None))
            }
            "GetConversation" => {
                stream.send_trailers(trailers("5", Some("conversation not found")))
            }
            _ => stream.send_trailers(trailers("12", Some("unimplemented in the simulator"))),
        }
    }

    fn route_arg(&self) -> String {
        format!("{AICODE_HOST}=https://localhost:{}", self.addr.port())
    }

    fn calls(&self) -> Vec<GrpcCall> {
        self.calls.lock().expect("calls").clone()
    }

    fn bidi_calls(&self) -> Vec<BidiCall> {
        self.bidi.lock().expect("bidi calls").clone()
    }

    /// The bidirectional calls, once `count` have been recorded (a call is
    /// recorded when its request stream ends, which can follow the answer
    /// the device read), or what was recorded by [`STEP_TIMEOUT`].
    async fn bidi_calls_when(&self, count: usize) -> Vec<BidiCall> {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let calls = self.bidi_calls();
            if calls.len() >= count || tokio::time::Instant::now() >= deadline {
                return calls;
            }
            sleep(Duration::from_millis(20)).await;
        }
    }
}

/// What a gRPC call through the relay returned.
#[derive(Debug, Default)]
struct GrpcAnswer {
    status: u16,
    content_type: String,
    messages: Vec<Vec<u8>>,
    /// When each DATA frame arrived, relative to the response head.
    frame_times: Vec<Duration>,
    trailers: http::HeaderMap,
    body: Vec<u8>,
}

impl GrpcAnswer {
    fn trailer(&self, name: &str) -> &str {
        self.trailers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }
}

/// An HTTP/2 connection to `aicode.googleapis.com` as agy opens it: a
/// `CONNECT` to the device relay at `relay` (the agent's `HTTPS_PROXY`), TLS
/// inside the tunnel trusting only the proxy CA and offering `h2` alone, and
/// an HTTP/2 client on it.
async fn aicode_h2_through_relay(
    relay: SocketAddr,
    ca_pem: &str,
) -> h2::client::SendRequest<bytes::Bytes> {
    let mut tcp = TcpStream::connect(relay).await.expect("connect to the relay");
    tcp.write_all(
        format!("CONNECT {AICODE_HOST}:443 HTTP/1.1\r\nHost: {AICODE_HOST}:443\r\n\r\n").as_bytes(),
    )
    .await
    .expect("write CONNECT");
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match timeout(STEP_TIMEOUT, tcp.read(&mut byte)).await.expect("CONNECT answer") {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    assert!(
        head.starts_with("HTTP/1.1 200"),
        "the relay opened the aicode tunnel: {head:?}"
    );
    let tls = TlsConnector::from(client_config_with_alpn(ca_pem, b"h2"))
        .connect(
            ServerName::try_from(AICODE_HOST.to_string()).expect("server name"),
            tcp,
        )
        .await
        .expect("TLS inside the aicode tunnel");
    assert_eq!(
        tls.get_ref().1.alpn_protocol(),
        Some(&b"h2"[..]),
        "the proxy negotiates h2 for aicode"
    );
    let (send, connection) = h2::client::handshake(tls).await.expect("h2 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    send
}

/// One gRPC call as agy's Go client sends it: `POST`, `application/grpc`,
/// `te: trailers`, the placeholder bearer, one length-prefixed message.
async fn grpc_call(
    send: &mut h2::client::SendRequest<bytes::Bytes>,
    path: &str,
    message: &[u8],
) -> GrpcAnswer {
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{AICODE_HOST}{path}"))
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("authorization", format!("Bearer {PLACEHOLDER}"))
        .header("grpc-accept-encoding", "identity")
        .body(())
        .expect("request");
    let ready = timeout(STEP_TIMEOUT, send.clone().ready())
        .await
        .expect("h2 ready timed out")
        .expect("h2 ready");
    *send = ready;
    let (response, mut body) = send.send_request(request, false).expect("send request head");
    body.send_data(grpc_frame(message), true).expect("send request message");
    let response = timeout(STEP_TIMEOUT, response)
        .await
        .expect("response head timed out")
        .expect("response head");
    let started = tokio::time::Instant::now();
    let mut answer = GrpcAnswer {
        status: response.status().as_u16(),
        content_type: response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string(),
        ..GrpcAnswer::default()
    };
    // A trailers-only answer carries the status in its head.
    answer.trailers = response.headers().clone();
    let mut stream = response.into_body();
    while let Some(chunk) = timeout(STEP_TIMEOUT, stream.data()).await.expect("data timed out") {
        let chunk = chunk.expect("response data");
        let _ = stream.flow_control().release_capacity(chunk.len());
        answer.frame_times.push(started.elapsed());
        answer.body.extend_from_slice(&chunk);
    }
    if let Some(trailers) = timeout(STEP_TIMEOUT, stream.trailers())
        .await
        .expect("trailers timed out")
        .expect("response trailers")
    {
        answer.trailers = trailers;
    }
    answer.messages = grpc_messages(&answer.body);
    answer
}

/// `CONNECT target` on the listener with `auth`; the full answer of a refusal.
async fn connect_answer(addr: SocketAddr, ca_pem: &str, target: &str, auth: &str) -> HttpResponse {
    let mut tls = listener_tls(addr, ca_pem).await.expect("TLS to listener");
    tls.write_all(
        format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: {auth}\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .expect("write CONNECT");
    tls.flush().await.expect("flush CONNECT");
    let mut raw = Vec::new();
    let _ = timeout(STEP_TIMEOUT, tls.read_to_end(&mut raw)).await;
    parse_response(&raw)
}

/// A proxy setup for the aicode tests: [`google_setup`] plus the simulated
/// `aicode.googleapis.com`, whose CA joins the upstream bundle.
async fn aicode_setup(
    work: &Path,
    sim: &RotatingProviderSim,
    aicode: &AicodeSim,
    login: serde_json::Value,
) -> ProxySetup {
    let mut setup = google_setup(work, sim, login).await;
    setup.routes.push(aicode.route_arg());
    let bundle = work.join("upstream-ca-bundle.pem");
    let mut pem = std::fs::read_to_string(&sim.ca_path).expect("sim CA");
    pem.push_str(&aicode.ca_pem);
    std::fs::write(&bundle, pem).expect("write upstream CA bundle");
    setup.upstream_ca = Some(bundle);
    setup
}

/// RLP-AREQ9 end to end: agy's Remote Agents gRPC traffic, sent with the
/// held-login placeholder over HTTP/2 through the real device relay
/// (`DeviceRelay`, in-process as `ah` binds it) and the real `serve-remote`,
/// reaches `aicode.googleapis.com` with the login's real access token; the
/// device receives each answer intact: unary and server-streaming messages
/// (streamed, not held until the end), the gRPC status and custom trailers,
/// and a non-zero status with its message. A path outside the allowlist is
/// refused `403 remote_proxy_path_refused` before anything is forwarded, and
/// a session on another agent's account is refused the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_aicode_grpc_http2_injection() {
    use llm_api_proxy::remote::relay::{DeviceRelay, RelayCredential, RelayTarget};
    let mut log = TestLog::new("e2e_remote_proxy_aicode_grpc_http2_injection");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let aicode = AicodeSim::start().await;
    let login = sim.new_login(Style::Google);
    let setup = aicode_setup(
        work.path(),
        &sim,
        &aicode,
        with_fake_client(login.agy_stored_token()),
    )
    .await;
    let proxy = setup.start(&mut log, "aicode").await;
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();
    let opened = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!(
            "capture session for the agy account: {}",
            opened.body_text()
        ),
    );
    let url = ah_config_types::llm_proxy::LlmProxyUrl::parse(&format!(
        "https://{PUBLIC_NAME}:{}",
        proxy.addr().port()
    ))
    .expect("proxy URL");
    // The agy session's relay, as `ah` binds it for an `agy-google`
    // placeholder: the Google token and identity hosts are its session hosts.
    let relay = DeviceRelay::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        RelayTarget {
            url,
            ca_pem: ca_pem.clone(),
            credential: RelayCredential::new(capture_session_id(&opened), VALID_TOKEN.to_string())
                .expect("credential"),
            dial: None,
        },
        &[TOKEN_HOST, IDENTITY_HOST],
    )
    .await
    .expect("bind the device relay");
    let relay_addr = relay.local_addr().expect("relay address");
    let _relay = relay.spawn().expect("serve the device relay");

    let mut send = aicode_h2_through_relay(relay_addr, &ca_pem).await;

    // Unary.
    let created = grpc_call(
        &mut send,
        &format!("{JETSKI}/CreateProject"),
        b"CLI Project (m4)",
    )
    .await;
    log.line(format!("CreateProject: {created:?}"));
    log.check(
        created.status == 200
            && created.content_type == "application/grpc"
            && created.messages == vec![b"project:cli-project-m4".to_vec()],
        "the unary answer's message reaches the device intact",
    );
    log.check(
        created.trailer("grpc-status") == "0" && created.trailer("x-sim-trailer") == "unary-ok",
        format!(
            "the unary call's trailers reach the device: {:?}",
            created.trailers
        ),
    );

    // Server streaming, on the same HTTP/2 connection.
    let streamed = grpc_call(
        &mut send,
        &format!("{JETSKI}/StreamAgentStateUpdates"),
        b"agent-1",
    )
    .await;
    log.line(format!("StreamAgentStateUpdates: {streamed:?}"));
    log.check(
        streamed.messages
            == vec![
                b"state:1".to_vec(),
                b"state:2".to_vec(),
                b"state:3".to_vec(),
            ]
            && streamed.trailer("grpc-status") == "0",
        "every streamed message and the final status reach the device",
    );
    log.check(
        streamed.frame_times.len() >= 2
            && streamed
                .frame_times
                .last()
                .zip(streamed.frame_times.first())
                .is_some_and(|(last, first)| *last - *first >= Duration::from_millis(60)),
        format!(
            "the stream is forwarded as it arrives, not held to its end: {:?}",
            streamed.frame_times
        ),
    );

    // A non-zero gRPC status travels in the trailers.
    let missing = grpc_call(&mut send, &format!("{JETSKI}/GetConversation"), b"c-404").await;
    log.check(
        missing.status == 200
            && missing.trailer("grpc-status") == "5"
            && missing.trailer("grpc-message") == "conversation not found",
        format!(
            "a gRPC error status reaches the device: {:?}",
            missing.trailers
        ),
    );

    // Every call upstream carried the login's access token, never the
    // placeholder, and kept its gRPC framing headers.
    let calls = aicode.calls();
    let issued = sim.issued_tokens();
    log.check(
        calls.len() == 3,
        format!("three calls reached aicode: {calls:?}"),
    );
    log.check(
        calls.iter().all(|call| {
            call.authorization.strip_prefix("Bearer ").is_some_and(|token| {
                token == login.access_token || issued.iter().any(|t| t == token)
            })
        }),
        "every aicode call carried the agy login's real access token",
    );
    log.check(
        calls.iter().all(|call| !call.authorization.contains(PLACEHOLDER)),
        "no aicode call carried the placeholder",
    );
    log.check(
        calls
            .iter()
            .all(|call| call.te == "trailers" && call.content_type == "application/grpc"),
        "te: trailers and the gRPC content type reach the upstream",
    );
    log.check(
        calls
            .first()
            .is_some_and(|call| call.messages == vec![b"CLI Project (m4)".to_vec()]),
        "the request message reaches the upstream intact",
    );

    // A path the allowlist does not name is refused, and not forwarded.
    let refused = grpc_call(
        &mut send,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/GeneratePluginAccessToken",
        b"plugin",
    )
    .await;
    log.check(
        refused.status == 403
            && String::from_utf8_lossy(&refused.body).contains("remote_proxy_path_refused"),
        format!(
            "a minting method is refused: {} {}",
            refused.status,
            String::from_utf8_lossy(&refused.body)
        ),
    );
    log.check(
        aicode.calls().len() == 3,
        "the refused call reached no upstream",
    );

    // A session on another agent's account is not served the host.
    let claude = proxy.session_auth_for(&ca_pem, "claude").await;
    let other = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{AICODE_HOST}:443"),
        &claude,
    )
    .await;
    log.check(
        other.status == 403 && error_code(&other) == "remote_proxy_host_not_served_by_account",
        format!(
            "a Claude session is refused aicode: {} {}",
            other.status,
            other.body_text()
        ),
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

/// How long the device waits for the answer to its first message while its
/// request stream is still open. A proxy that forwards a request only once
/// its body has ended never answers, so this bounds that failure.
const BIDI_FIRST_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Open a bidirectional gRPC call as agy's Go client does (`POST`,
/// `application/grpc`, `te: trailers`, the placeholder bearer) and send
/// `first` WITHOUT ending the request stream: the call stays open for the
/// messages the device sends after reading answers.
async fn open_bidi_call(
    send: &mut h2::client::SendRequest<bytes::Bytes>,
    path: &str,
    first: &[u8],
) -> (h2::client::ResponseFuture, h2::SendStream<bytes::Bytes>) {
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{AICODE_HOST}{path}"))
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("authorization", format!("Bearer {PLACEHOLDER}"))
        .header("grpc-accept-encoding", "identity")
        .body(())
        .expect("request");
    let ready = timeout(STEP_TIMEOUT, send.clone().ready())
        .await
        .expect("h2 ready timed out")
        .expect("h2 ready");
    *send = ready;
    let (response, mut body) = send.send_request(request, false).expect("send request head");
    body.send_data(grpc_frame(first), false).expect("send the first message");
    (response, body)
}

/// The status and whole body of the answer to a call whose request stream
/// is still open (a refusal, which the proxy sends on the request head).
async fn answer_while_open(response: h2::client::ResponseFuture) -> (u16, Vec<u8>) {
    let answer = timeout(BIDI_FIRST_REPLY_TIMEOUT, response)
        .await
        .expect("the answer arrives while the request is open")
        .expect("answer head");
    let status = answer.status().as_u16();
    let mut body = answer.into_body();
    let mut bytes = Vec::new();
    while let Some(chunk) = timeout(STEP_TIMEOUT, body.data()).await.expect("answer body") {
        bytes.extend_from_slice(&chunk.expect("answer data"));
    }
    (status, bytes)
}

/// What a full-duplex call returned to the device.
#[derive(Debug, Default)]
struct FullDuplex {
    status: u16,
    /// The answer to the first message, read while the device's request
    /// stream was still open; `None` when none came within
    /// [`BIDI_FIRST_REPLY_TIMEOUT`].
    reply_while_open: Option<Vec<u8>>,
    /// The messages that came after the device ended its request stream.
    replies_after_close: Vec<Vec<u8>>,
    trailers: http::HeaderMap,
}

impl FullDuplex {
    fn trailer(&self, name: &str) -> &str {
        self.trailers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }
}

/// A full-duplex call: send `first` with the request stream open, read the
/// answer to it, only then send `second` and end the request stream, and
/// read the rest of the answer and its trailers.
async fn full_duplex_call(
    send: &mut h2::client::SendRequest<bytes::Bytes>,
    path: &str,
    first: &[u8],
    second: &[u8],
) -> FullDuplex {
    let (response, mut request) = open_bidi_call(send, path, first).await;
    let mut answer = FullDuplex::default();
    let Ok(Ok(response)) = timeout(BIDI_FIRST_REPLY_TIMEOUT, response).await else {
        return answer;
    };
    answer.status = response.status().as_u16();
    let mut body = response.into_body();
    let mut buf = Vec::new();
    let Ok(Ok(Some(reply))) = timeout(
        BIDI_FIRST_REPLY_TIMEOUT,
        next_grpc_message(&mut body, &mut buf),
    )
    .await
    else {
        return answer;
    };
    answer.reply_while_open = Some(reply);
    request.send_data(grpc_frame(second), true).expect("send the second message");
    while let Some(reply) = timeout(STEP_TIMEOUT, next_grpc_message(&mut body, &mut buf))
        .await
        .expect("reply timed out")
        .expect("reply")
    {
        answer.replies_after_close.push(reply);
    }
    if let Some(trailers) = timeout(STEP_TIMEOUT, body.trailers())
        .await
        .expect("trailers timed out")
        .expect("response trailers")
    {
        answer.trailers = trailers;
    }
    answer
}

/// RLP-AREQ9, M3: agy's bidirectional voice and live-input calls through the
/// real device relay and the real `serve-remote`, full duplex. The device
/// sends its first message without ending the request stream and receives
/// the answer to it while the stream is still open (a proxy that held the
/// request until its end would never answer); only then does it send the
/// second message and end the stream, and the second answer and the
/// trailers (`grpc-status`, `grpc-message`, a custom trailer) reach it
/// intact. Upstream receives the login's real access token, `te: trailers`
/// and both messages, the first while the request was open. A device's
/// reset of an open call resets the upstream call. A minting method is
/// still refused `403` on its request head, with its stream open, before
/// anything is forwarded, and a session on another agent's account is
/// refused the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_remote_proxy_aicode_grpc_bidirectional_streaming() {
    use llm_api_proxy::remote::relay::{DeviceRelay, RelayCredential, RelayTarget};
    let mut log = TestLog::new("e2e_remote_proxy_aicode_grpc_bidirectional_streaming");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let aicode = AicodeSim::start().await;
    let login = sim.new_login(Style::Google);
    let setup = aicode_setup(
        work.path(),
        &sim,
        &aicode,
        with_fake_client(login.agy_stored_token()),
    )
    .await;
    let proxy = setup.start(&mut log, "aicode-bidi").await;
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();
    let opened = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!(
            "capture session for the agy account: {}",
            opened.body_text()
        ),
    );
    let url = ah_config_types::llm_proxy::LlmProxyUrl::parse(&format!(
        "https://{PUBLIC_NAME}:{}",
        proxy.addr().port()
    ))
    .expect("proxy URL");
    let relay = DeviceRelay::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        RelayTarget {
            url,
            ca_pem: ca_pem.clone(),
            credential: RelayCredential::new(capture_session_id(&opened), VALID_TOKEN.to_string())
                .expect("credential"),
            dial: None,
        },
        &[TOKEN_HOST, IDENTITY_HOST],
    )
    .await
    .expect("bind the device relay");
    let relay_addr = relay.local_addr().expect("relay address");
    let _relay = relay.spawn().expect("serve the device relay");
    let mut send = aicode_h2_through_relay(relay_addr, &ca_pem).await;

    // Full duplex: StreamVoice.
    let voice = full_duplex_call(
        &mut send,
        &format!("{JETSKI}/StreamVoice"),
        b"voice:frame-1",
        b"voice:frame-2",
    )
    .await;
    log.line(format!("StreamVoice: {voice:?}"));
    log.check(
        voice.status == 200
            && voice.reply_while_open.as_deref() == Some(&b"StreamVoice:reply-1"[..]),
        "the answer to the first message reaches the device while its request stream is open",
    );
    log.check(
        voice.replies_after_close == vec![b"StreamVoice:reply-2".to_vec()],
        "the answer to the second message reaches the device after it ended its request",
    );
    log.check(
        voice.trailer("grpc-status") == "0"
            && voice.trailer("grpc-message") == "voice ok"
            && voice.trailer("x-sim-trailer") == "bidi-ok",
        format!("the call's trailers reach the device: {:?}", voice.trailers),
    );

    // Full duplex: PredictionService/BidiGenerateContent, on the same
    // connection.
    let live = full_duplex_call(
        &mut send,
        "/google.gca.aicode.v1main.PredictionService/BidiGenerateContent",
        b"live:frame-1",
        b"live:frame-2",
    )
    .await;
    log.line(format!("BidiGenerateContent: {live:?}"));
    log.check(
        live.reply_while_open.as_deref() == Some(&b"BidiGenerateContent:reply-1"[..])
            && live.replies_after_close == vec![b"BidiGenerateContent:reply-2".to_vec()]
            && live.trailer("grpc-status") == "0",
        "BidiGenerateContent is served full duplex",
    );

    // The device resets an open call: the upstream call is reset too, not
    // left open nor ended as if the request were whole.
    let (response, mut request) = open_bidi_call(
        &mut send,
        &format!("{JETSKI}/StreamAudioTranscription"),
        b"audio:frame-1",
    )
    .await;
    let response = timeout(BIDI_FIRST_REPLY_TIMEOUT, response).await.ok().and_then(Result::ok);
    log.check(
        response.as_ref().is_some_and(|response| response.status() == 200),
        "StreamAudioTranscription is answered while its request stream is open",
    );
    if let Some(response) = response {
        let mut body = response.into_body();
        let mut buf = Vec::new();
        let reply = timeout(
            BIDI_FIRST_REPLY_TIMEOUT,
            next_grpc_message(&mut body, &mut buf),
        )
        .await;
        log.check(
            matches!(&reply, Ok(Ok(Some(reply))) if reply == b"StreamAudioTranscription:reply-1"),
            format!("the transcription's first answer reaches the device: {reply:?}"),
        );
    }
    request.send_reset(h2::Reason::CANCEL);

    // What upstream received: three bidirectional calls, each with the
    // login's real token and `te: trailers`, each first message forwarded
    // while its request was open.
    let calls = aicode.bidi_calls_when(3).await;
    log.line(format!("bidirectional calls upstream: {calls:?}"));
    log.check(
        calls.len() == 3,
        format!("three bidirectional calls reached aicode: {}", calls.len()),
    );
    let issued = sim.issued_tokens();
    log.check(
        calls.iter().all(|call| {
            call.authorization.strip_prefix("Bearer ").is_some_and(|token| {
                token == login.access_token || issued.iter().any(|t| t == token)
            }) && !call.authorization.contains(PLACEHOLDER)
        }),
        "every bidirectional call carried the agy login's real access token",
    );
    log.check(
        calls.iter().all(|call| call.te == "trailers" && call.first_message_while_open),
        "te: trailers reached the upstream and every first message was forwarded before the \
         device ended its request",
    );
    let by_path = |method: &str| calls.iter().find(|call| call.path.ends_with(method));
    log.check(
        by_path("/StreamVoice").is_some_and(|call| {
            call.messages == vec![b"voice:frame-1".to_vec(), b"voice:frame-2".to_vec()]
                && call.ended == "end"
        }),
        "StreamVoice's two messages and its end of stream reached the upstream",
    );
    log.check(
        by_path("/BidiGenerateContent").is_some_and(|call| {
            call.messages == vec![b"live:frame-1".to_vec(), b"live:frame-2".to_vec()]
                && call.ended == "end"
        }),
        "BidiGenerateContent's two messages and its end of stream reached the upstream",
    );
    log.check(
        by_path("/StreamAudioTranscription").is_some_and(|call| {
            call.messages == vec![b"audio:frame-1".to_vec()] && call.ended == "reset"
        }),
        "the device's reset of StreamAudioTranscription reset the upstream call",
    );

    // Negative control: a minting method is refused on its request head,
    // with its request stream still open, and is not forwarded.
    let (response, _request) = open_bidi_call(
        &mut send,
        &format!("{JETSKI}/GeneratePluginAccessToken"),
        b"plugin",
    )
    .await;
    let (status, refusal) = answer_while_open(response).await;
    log.check(
        status == 403 && String::from_utf8_lossy(&refusal).contains("remote_proxy_path_refused"),
        format!(
            "a minting method is refused: {status} {}",
            String::from_utf8_lossy(&refusal)
        ),
    );
    log.check(
        aicode.calls().is_empty() && aicode.bidi_calls().len() == 3,
        "the refused call reached no upstream",
    );

    // Negative control: a session on another agent's account is not served
    // the host.
    let claude = proxy.session_auth_for(&ca_pem, "claude").await;
    let other = connect_answer(
        proxy.addr(),
        &ca_pem,
        &format!("{AICODE_HOST}:443"),
        &claude,
    )
    .await;
    log.check(
        other.status == 403 && error_code(&other) == "remote_proxy_host_not_served_by_account",
        format!(
            "a Claude session is refused aicode: {} {}",
            other.status,
            other.body_text()
        ),
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}

/// RLP-AREQ9 and the per-host CA rule (Q26): a CA from before
/// `aicode.googleapis.com` joined the intercepted set keeps serving agy's
/// Cloud Code requests, refuses a `CONNECT` to aicode with
/// `remote_proxy_ca_rotation_required` (so the device's agy sees why), and
/// serves aicode after `rotate-ca`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ca_from_before_aicode_keeps_serving_cloud_code_and_names_the_rotation() {
    use llm_api_proxy::remote::ca;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    let mut log =
        TestLog::new("a_ca_from_before_aicode_keeps_serving_cloud_code_and_names_the_rotation");
    let work = tempfile::tempdir().expect("tempdir");
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
    let aicode = AicodeSim::start().await;
    let login = sim.new_login(Style::Google);
    let setup = aicode_setup(
        work.path(),
        &sim,
        &aicode,
        with_fake_client(login.agy_stored_token()),
    )
    .await;
    // The CA as a proxy generated it before RLP-AREQ9: every current host
    // but aicode.
    let public: ca::PublicName = PUBLIC_NAME.parse().expect("public name");
    let mut constraints = ca::name_constraints_for(std::slice::from_ref(&public));
    constraints.permitted_dns.retain(|host| host != AICODE_HOST);
    let generated = ca::generate_with_constraints("pre-areq9-remote-proxy-ca", &constraints, 3650)
        .expect("generate CA");
    let inspected = ca::inspect(&generated.cert_pem).expect("inspect CA");
    let metadata = llm_api_proxy::remote::CaMetadata {
        sha256: inspected.sha256.clone(),
        not_after: inspected.not_after,
        rotated_at: chrono::Utc::now() - chrono::Duration::days(1),
        name_constraints: inspected.name_constraints.expect("constraints").constraints,
    };
    std::fs::create_dir_all(&setup.state_dir).expect("state dir");
    #[cfg(unix)]
    std::fs::set_permissions(&setup.state_dir, std::fs::Permissions::from_mode(0o700))
        .expect("chmod");
    let key = setup.state_dir.join("ca-key.pem");
    std::fs::write(&key, &generated.key_pem).expect("key");
    #[cfg(unix)]
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod key");
    std::fs::write(setup.state_dir.join("ca.pem"), &generated.cert_pem).expect("cert");
    std::fs::write(
        setup.state_dir.join("ca.json"),
        serde_json::to_vec_pretty(&metadata).expect("metadata"),
    )
    .expect("metadata");

    let proxy = setup.start(&mut log, "pre-areq9").await;
    log.check(
        proxy.ca_sha256 == inspected.sha256,
        "the proxy starts on the pre-RLP-AREQ9 CA",
    );
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();
    let opened = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!(
            "an ordinary agy launch is served under the old CA: {}",
            opened.body_text()
        ),
    );
    let auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    let cloud_code = device.cloud_code(&proxy, &ca_pem, &auth).await;
    log.check(
        cloud_code.status == 200,
        format!(
            "Cloud Code is served under the old CA: {}",
            cloud_code.status
        ),
    );
    let refused = connect_answer(proxy.addr(), &ca_pem, &format!("{AICODE_HOST}:443"), &auth).await;
    log.check(
        refused.status == 502
            && error_code(&refused) == "remote_proxy_ca_rotation_required"
            && refused.body_text().contains(AICODE_HOST)
            && refused.body_text().contains("rotate-ca"),
        format!(
            "aicode under the old CA names the rotation: {} {}",
            refused.status,
            refused.body_text()
        ),
    );
    log.check(aicode.calls().is_empty(), "nothing reached aicode");

    setup.rotate_ca(&mut log);
    let ca_pem = setup.ca_pem();
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    let served = loop {
        let opened = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
        let auth = basic(&capture_session_id(&opened), VALID_TOKEN);
        let (status, _, _) = connect_tunnel(
            proxy.addr(),
            &ca_pem,
            &format!("{AICODE_HOST}:443"),
            Some(&auth),
        )
        .await;
        if status == 200 || tokio::time::Instant::now() >= deadline {
            break status;
        }
        sleep(Duration::from_millis(200)).await;
    };
    log.check(
        served == 200,
        format!("after rotate-ca aicode is routed: {served}"),
    );
}

/// An HTTP/2 connection to `aicode.googleapis.com` through a `CONNECT` on
/// the listener itself (no relay), under the capture session `auth`.
async fn aicode_h2_direct(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
) -> h2::client::SendRequest<bytes::Bytes> {
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        ca_pem,
        &format!("{AICODE_HOST}:443"),
        Some(auth),
    )
    .await;
    let tunnel = tunnel.unwrap_or_else(|| panic!("aicode CONNECT refused: {status} {head:?}"));
    let tls = TlsConnector::from(client_config_with_alpn(ca_pem, b"h2"))
        .connect(
            ServerName::try_from(AICODE_HOST.to_string()).expect("server name"),
            tunnel,
        )
        .await
        .expect("TLS inside the aicode tunnel");
    let (send, connection) = h2::client::handshake(tls).await.expect("h2 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    send
}

/// RLP-AREQ9, M2: an agy login Google granted no `auth/aicode` scope (one
/// signed in before agy asked for it) keeps serving Cloud Code, and its
/// Remote Agents calls are refused `403 remote_proxy_google_login_scope_missing`
/// with the fix, before anything is forwarded, instead of reaching Google's
/// refusal (which agy answers by signing its placeholder login out). The
/// proxy log names the account and the missing scope at the refresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agy_login_without_the_aicode_scope_is_refused_aicode_with_the_fix() {
    let mut log =
        TestLog::new("an_agy_login_without_the_aicode_scope_is_refused_aicode_with_the_fix");
    let work = tempfile::tempdir().expect("tempdir");
    // Lifetime zero: the capture session refreshes, so Google's answer names
    // the granted scopes.
    let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(0)).await;
    sim.set_google_scopes("https://www.googleapis.com/auth/cloud-platform openid");
    let aicode = AicodeSim::start().await;
    let login = sim.new_login(Style::Google);
    let setup = aicode_setup(
        work.path(),
        &sim,
        &aicode,
        with_fake_client(login.agy_stored_token()),
    )
    .await;
    let proxy = setup.start(&mut log, "aicode-scope").await;
    let ca_pem = setup.ca_pem();
    let mut device = Device::new();
    let opened = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        opened.status == 201,
        format!("the agy login is served: {}", opened.body_text()),
    );
    let auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    let cloud_code = device.cloud_code(&proxy, &ca_pem, &auth).await;
    log.check(
        cloud_code.status == 200,
        format!("Cloud Code is still served: {}", cloud_code.status),
    );
    let mut send = aicode_h2_direct(&proxy, &ca_pem, &auth).await;
    let refused = grpc_call(
        &mut send,
        &format!("{JETSKI}/CreateProject"),
        b"CLI Project",
    )
    .await;
    let body: serde_json::Value = serde_json::from_slice(&refused.body).unwrap_or_default();
    log.line(format!(
        "aicode without the scope: {} {body}",
        refused.status
    ));
    log.check(
        refused.status == 403 && body["error"] == "remote_proxy_google_login_scope_missing",
        "the Remote Agents call is refused with the scope code",
    );
    let message = body["message"].as_str().unwrap_or_default();
    log.check(
        message.contains("https://www.googleapis.com/auth/aicode")
            && message.contains(AGY_ACCOUNT)
            && message.contains("ah credentials import agy"),
        format!("the refusal names the scope, the account and the fix: {message}"),
    );
    // The voice methods are refused the same way, on the request head of a
    // call whose request stream is still open (M3).
    let (response, _voice) = open_bidi_call(
        &mut send,
        &format!("{JETSKI}/StreamVoice"),
        b"voice:frame-1",
    )
    .await;
    let (status, voice) = answer_while_open(response).await;
    let voice: serde_json::Value = serde_json::from_slice(&voice).unwrap_or_default();
    log.check(
        status == 403 && voice["error"] == "remote_proxy_google_login_scope_missing",
        format!("a voice call without the scope is refused: {status} {voice}"),
    );
    log.check(
        aicode.calls().is_empty() && aicode.bidi_calls().is_empty(),
        "nothing reached aicode",
    );
    log.check(
        proxy.output().contains("remote_proxy_google_login_scope_missing"),
        "the proxy log names the missing scope at the refresh",
    );

    // Negative control: once Google grants the scope (a new login), the
    // same call is served.
    sim.set_google_scopes(GOOGLE_SCOPES);
    let fresh = sim.new_login(Style::Google);
    setup
        .add_account(
            ah_credentials::AgentSoftware::AntiGravity,
            "agy-rescoped",
            with_fake_client(fresh.agy_stored_token()),
        )
        .await;
    let opened = device.open_session(&proxy, &ca_pem, "agy", "agy-rescoped").await;
    log.check(
        opened.status == 201,
        format!("the re-imported login is served: {}", opened.body_text()),
    );
    let auth = basic(&capture_session_id(&opened), VALID_TOKEN);
    let mut send = aicode_h2_direct(&proxy, &ca_pem, &auth).await;
    let served = grpc_call(
        &mut send,
        &format!("{JETSKI}/CreateProject"),
        b"CLI Project",
    )
    .await;
    log.check(
        served.status == 200 && served.trailer("grpc-status") == "0",
        format!(
            "a login with the scope is served aicode: {} {:?}",
            served.status, served.trailers
        ),
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}
