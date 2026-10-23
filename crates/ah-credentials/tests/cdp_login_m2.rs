// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 verification of `CdpLoginTransport`: the provider login adapters driven
//! through a REAL Chromium (headless, over a real DevTools WebSocket) against
//! the vendor fixtures of `ah-cred-test-server`.
//!
//! # What runs for real
//!
//! The real adapter, the real transport, a real Chromium started on a throw-away
//! user-data directory, and the fixture vendor served in-process on loopback.
//! A missing browser fails the test with a message (the milestone asserts the
//! real-browser path), it does not skip. The product-level tests, through the
//! `ah` binary, are `crates/ah-cli/tests/credentials_login_m2.rs`.
//!
//! # What is stand-in, and why
//!
//! * The vendor is the hermetic fixture, because a real provider needs a real
//!   subscription and must never be contacted from CI.
//! * `localhost` and `127.0.0.1` stand in for "the vendor host" and "an
//!   unrelated host" in the cookie-scope test: both reach the same loopback
//!   fixture, but a browser keeps their cookies apart.
//! * `--no-sandbox` and friends: the Nix/CI sandbox cannot run Chromium's own
//!   sandbox.
//!
//! # Platform
//!
//! Linux only, like the other real-browser tests: the Nix dev shell provisions
//! a launchable Chromium there and deliberately not on macOS.

#![cfg(target_os = "linux")]

use std::net::SocketAddr;
use std::path::PathBuf;

use ah_cred_test_server::vendor::{FIXTURE_EMAIL, FIXTURE_PASSWORD, VendorConfig, VendorReport};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::cdp_login::{CdpLoginOptions, CdpLoginTransport};
use ah_credentials::cdp_mint::BrowserLaunch;
use ah_credentials::login_driver::{DeferredChallengeHook, LoginTransport};
use ah_credentials::login_posture::LoginBrowserPosture;
use ah_credentials::provider_login::{CursorApiKeyAdapter, Identity, ProviderLoginAdapter};
use url::Url;

fn chromium() -> PathBuf {
    for var in ["AH_TEST_CHROMIUM", "PLAYWRIGHT_CHROMIUM_EXECUTABLE"] {
        if let Some(path) = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_file()) {
            return path;
        }
    }
    which::which("chromium").unwrap_or_else(|_| {
        panic!(
            "no Chromium found: run inside the Nix dev shell, or set AH_TEST_CHROMIUM (this test \
             asserts the real-browser path and does not skip)"
        )
    })
}

struct Fixture {
    base: String,
    port: u16,
    http: reqwest::Client,
    _server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let (local, handle) = serve(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            AppState::new(ServerConfig::default()),
        )
        .await
        .expect("spawn the vendor fixtures");
        Self {
            base: format!("http://127.0.0.1:{}", local.port()),
            port: local.port(),
            http: reqwest::Client::new(),
            _server: handle,
        }
    }

    async fn configure(&self, config: VendorConfig) {
        let response = self
            .http
            .post(format!("{}/api/vendor/config", self.base))
            .json(&config)
            .send()
            .await
            .expect("vendor config");
        assert!(response.status().is_success());
    }

    async fn report(&self) -> VendorReport {
        self.http
            .get(format!("{}/api/vendor/report", self.base))
            .send()
            .await
            .expect("report")
            .json()
            .await
            .expect("report json")
    }
}

async fn launch(
    base: &str,
    posture: &LoginBrowserPosture,
    profile: &tempfile::TempDir,
) -> CdpLoginTransport {
    let mut launch = BrowserLaunch::new(chromium(), profile.path().to_path_buf());
    launch.headless = true;
    launch.extra_args = [
        "--no-sandbox",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--no-zygote",
    ]
    .map(String::from)
    .to_vec();
    let options = CdpLoginOptions::for_vendor_base(&Url::parse(base).unwrap()).unwrap();
    CdpLoginTransport::launch(launch, posture, options)
        .await
        .expect("start the login browser")
}

fn cursor(name: &str) -> CursorApiKeyAdapter {
    CursorApiKeyAdapter::new(Identity::new(FIXTURE_EMAIL, FIXTURE_PASSWORD), name)
}

/// The posture a browser without any of the suppressions would have.
fn no_posture() -> LoginBrowserPosture {
    LoginBrowserPosture {
        chromium_args: Vec::new(),
        ignored_default_args: Vec::new(),
        forbidden_user_agent_tokens: Vec::new(),
        proxy_bypass_login_origins: false,
    }
}

/// The adapter signs in to the Cursor fixture by typing into its pages, and the
/// vendor's key is read from the page. Cookies are captured for the vendor host
/// only: a cookie the browser also holds for `localhost` (the same fixture, a
/// different host) is never returned, and scoping to `localhost` instead returns
/// that host's cookie and not the first one (the mutation check).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cdp_transport_signs_in_by_typing_and_scopes_cookies_to_the_vendor_host() {
    let fixture = Fixture::start().await;
    let profile = tempfile::tempdir().unwrap();
    let transport = launch(&fixture.base, &LoginBrowserPosture::standard(), &profile).await;

    // Sign in at the vendor host.
    let captures = cursor("vendor-host")
        .drive(&transport, &fixture.base, &DeferredChallengeHook)
        .await
        .expect("login at the vendor host");
    assert_eq!(captures.len(), 1);
    assert_eq!(transport.typed_fields(), ["email", "password", "name"]);

    // The same browser also signs in at a different host of the same machine.
    let other = format!("http://localhost:{}", fixture.port);
    cursor("other-host")
        .drive(&transport, &other, &DeferredChallengeHook)
        .await
        .expect("login at the other host");

    let hosts: Vec<String> = transport.session_cookies().iter().map(|c| c.domain.clone()).collect();
    assert!(!hosts.is_empty(), "the vendor session cookie is captured");
    assert!(
        hosts.iter().all(|d| d == "127.0.0.1"),
        "only the vendor host's cookies are returned: {hosts:?}"
    );
    transport.close().await;

    // Mutation check: the same browser, scoped to the other host, returns that
    // host's cookie and none of the first.
    let profile = tempfile::tempdir().unwrap();
    let mut launch_args = BrowserLaunch::new(chromium(), profile.path().to_path_buf());
    launch_args.headless = true;
    launch_args.extra_args = [
        "--no-sandbox",
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--no-zygote",
    ]
    .map(String::from)
    .to_vec();
    let options = CdpLoginOptions::for_vendor_base(&Url::parse(&other).unwrap()).unwrap();
    let scoped = CdpLoginTransport::launch(launch_args, &LoginBrowserPosture::standard(), options)
        .await
        .expect("start the second browser");
    for base in [&fixture.base, &other] {
        cursor("both")
            .drive(&scoped, base, &DeferredChallengeHook)
            .await
            .expect("login");
    }
    let domains: Vec<String> = scoped.session_cookies().iter().map(|c| c.domain.clone()).collect();
    assert!(
        !domains.is_empty() && domains.iter().all(|d| d == "localhost"),
        "{domains:?}"
    );
    scoped.close().await;
}

/// The transport submits only forms the page offers. A request for any other
/// address (here, a credential-shaped form to an address no form posts to) is
/// refused and never reaches the vendor; only an OAuth token request goes over
/// the back channel, and only to the scoped origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cdp_transport_refuses_a_form_the_page_does_not_offer() {
    let fixture = Fixture::start().await;
    let profile = tempfile::tempdir().unwrap();
    let transport = launch(&fixture.base, &LoginBrowserPosture::standard(), &profile).await;

    let page = transport
        .navigate(&format!(
            "{}/vendor/cursor/dashboard/api-keys",
            fixture.base
        ))
        .await
        .expect("the sign-in page");
    assert!(page.has_testid("signin-title"));

    let before = fixture.report().await;
    let elsewhere = format!("{}/vendor/cursor/elsewhere", fixture.base);
    let error = transport
        .submit_form(
            &elsewhere,
            &[("email", FIXTURE_EMAIL), ("password", "not-typed")],
        )
        .await
        .expect_err("a form the page does not post to is refused");
    assert!(error.to_string().contains("no form that posts"), "{error}");
    // A token request to an origin the run was not scoped to is refused too.
    let foreign = transport
        .submit_form(
            "http://127.0.0.2:9/token",
            &[("grant_type", "authorization_code")],
        )
        .await
        .expect_err("a foreign token endpoint is refused");
    assert!(
        foreign.to_string().contains("no form that posts"),
        "{foreign}"
    );
    assert_eq!(fixture.report().await, before, "nothing reached the vendor");
    assert!(
        transport.typed_fields().is_empty(),
        "nothing was typed either"
    );
    transport.close().await;
}

/// The login posture matters: against a vendor that refuses automated browsers
/// the standard posture is accepted, and a browser launched with no posture is
/// refused (so the first result is the posture's doing).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cdp_transport_posture_is_what_keeps_the_vendor_from_flagging_the_browser() {
    let fixture = Fixture::start().await;
    fixture
        .configure(VendorConfig {
            flag_automation: true,
            ..VendorConfig::default()
        })
        .await;

    let profile = tempfile::tempdir().unwrap();
    let hardened = launch(&fixture.base, &LoginBrowserPosture::standard(), &profile).await;
    assert!(
        !hardened.user_agent().contains("HeadlessChrome"),
        "{}",
        hardened.user_agent()
    );
    cursor("hardened")
        .drive(&hardened, &fixture.base, &DeferredChallengeHook)
        .await
        .expect("the hardened browser is not flagged");
    hardened.close().await;
    assert_eq!(fixture.report().await.flagged_blocks, 0);

    let profile = tempfile::tempdir().unwrap();
    let bare = launch(&fixture.base, &no_posture(), &profile).await;
    let error = cursor("bare")
        .drive(&bare, &fixture.base, &DeferredChallengeHook)
        .await
        .expect_err("a browser with no posture is flagged");
    assert!(error.to_string().contains("flagged"), "{error}");
    bare.close().await;
    assert!(fixture.report().await.flagged_blocks >= 1);
}
