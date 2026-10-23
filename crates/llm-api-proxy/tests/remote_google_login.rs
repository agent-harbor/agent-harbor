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
    std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let key = state_dir.join("ca-key.pem");
    std::fs::write(&key, &generated.key_pem).expect("key");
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
        format!("the Google token host is refused: {head:?}"),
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
    let grants = google_grants(&sim).len();
    let again = device.open_session(&proxy, &ca_pem, "agy", AGY_ACCOUNT).await;
    log.check(
        error_code(&again) == "remote_proxy_google_login_needs_login"
            && google_grants(&sim).len() == grants,
        "the rejection is remembered: no second grant for the same refresh token",
    );

    let gcp = device.open_session(&proxy, &ca_pem, "agy", "agy-gcp").await;
    log.check(
        gcp.status == 502 && error_code(&gcp) == "remote_proxy_unsupported_credential",
        format!("a gcp login is not served: {}", error_code(&gcp)),
    );
    log.check(
        proxy.output().contains("remote_proxy_google_login_needs_login"),
        "the proxy log names the failure",
    );
    assert_no_issued_token(&mut log, "device", &device.received_text(), &sim);
}
