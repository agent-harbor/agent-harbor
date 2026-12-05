// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every `ah` client that talks to a configured server must trust that server's
//! catalog `ca_cert_file` (specs/One-Click-Cloud-Launchers.md, Automatic TLS
//! Provisioning; milestone M2, item 0), through the ONE shared helper
//! [`ah_rest_client::trust`]. A hub with an internal CA has a root no system
//! store knows, so a client that builds its own plain `reqwest::Client` fails
//! the handshake against it.
//!
//! No mock is used: each test starts a real HTTPS server behind a throwaway CA
//! ([`ah_rest_client::trust::test_tls`]) and calls the production function of
//! the client under test with that server's address.
//! [`assert_trusts_catalog_ca`] asserts that the TLS handshake is refused
//! before the CA is registered (the way `ah login --bootstrap-token` and the
//! daemon register a catalog entry's `ca_cert_file`), completes after, and
//! stays refused for a second server with another root. The canned answer is
//! not what the client expects on purpose: what is under test is the trust
//! decision, not each client's response handling (their own tests cover it).
//!
//! Clients of third parties (OAuth providers, LLM APIs, a loopback daemon over
//! plain http) are deliberately not covered: a catalog CA must not widen their
//! trust.

use ah_rest_client::trust::test_tls::assert_trusts_catalog_ca;
use ah_rest_client::{AuthConfig, RestClient};

#[tokio::test]
async fn logout_signout_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::logout::best_effort_remote_signout(&url, Some("refresh")).await;
    })
    .await;
}

#[tokio::test]
async fn device_flow_raw_post_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let client = RestClient::from_url(&url, AuthConfig::default()).unwrap();
        let _ = crate::login::device_flow::post_json_raw(
            &client,
            "/api/v1/auth/device/token",
            &serde_json::json!({}),
        )
        .await;
    })
    .await;
}

#[tokio::test]
async fn browser_flow_token_exchange_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::login::browser_flow::exchange_code(&url, "code", "verifier", "http://x/cb")
            .await;
    })
    .await;
}

#[tokio::test]
async fn bootstrap_token_redemption_without_a_pin_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::login::bootstrap_token::redeem(&url, "token", "device", None).await;
    })
    .await;
}

#[tokio::test]
async fn enrollment_share_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::enroll::post_share(&url, "bearer", "executor", "team").await;
    })
    .await;
}

#[tokio::test]
async fn team_directory_query_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ =
            crate::credentials::share::fetch_team_directory(&url, "bearer", "team", "member").await;
    })
    .await;
}

#[tokio::test]
async fn login_mailbox_client_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let client = crate::credentials::email_forwarding::LoginMailboxClient::new(
            &url,
            crate::credentials::email_forwarding::ServerAuth::Bearer("t".into()),
        )
        .unwrap();
        let _ = client.list().await;
    })
    .await;
}

#[tokio::test]
async fn executor_refresh_endpoint_trusts_the_catalog_ca() {
    use crate::credentials::refresh_adapter::RefreshMode;
    use crate::credentials::remote_refresh::{ExecutorRefreshEndpoint, HttpExecutorEndpoint};
    assert_trusts_catalog_ca("{}", |url| async move {
        let endpoint = HttpExecutorEndpoint::new("executor", url, None);
        let _ = endpoint.launch("account", "claude", RefreshMode::Native).await;
    })
    .await;
}

#[tokio::test]
async fn vm_session_launch_trusts_the_catalog_ca() {
    use crate::agent::vm_provisioning::{VmSessionLaunchRestRequest, launch_vm_session_via_rest};
    assert_trusts_catalog_ca("{}", |url| async move {
        let request = VmSessionLaunchRestRequest {
            vm_orchestrator: "devcontainer",
            vm_name: "vm",
            allow_kvm: None,
            base_image: None,
            starting_point_selection: None,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            agent: "claude",
            prompt: None,
            task_label: None,
            task_id: None,
            parent_session_id: None,
            cwd: None,
            model: None,
            acp_agent_cmd: None,
            fs_snapshots: None,
            owner_rest_base_url: None,
            server_url: "https://127.0.0.1:1",
            fleet_url: None,
            server_ca_pin_sha256: "",
            org_id: None,
            project_id: None,
            enrollment_timeout_ms: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            runtime_env: Default::default(),
            output_files: Vec::new(),
        };
        let _ = launch_vm_session_via_rest(&url, &request).await;
    })
    .await;
}

fn session_context(server: &str) -> crate::agent::command::SessionContext {
    crate::agent::command::SessionContext {
        session_id: "session-1".into(),
        executor_id: None,
        remote_server: Some(server.to_string()),
    }
}

#[tokio::test]
async fn switch_os_handoff_trusts_the_catalog_ca() {
    use crate::agent::command::{HttpSwitchOsHandoff, SwitchOsHandoff};
    assert_trusts_catalog_ca("{}", |url| async move {
        let request =
            serde_json::from_value(serde_json::json!({ "target_os": "linux", "flushed_seq": 0 }))
                .unwrap();
        let _ = HttpSwitchOsHandoff::new(url.clone())
            .request_handoff(&session_context(&url), &request)
            .await;
    })
    .await;
}

#[tokio::test]
async fn cross_agent_message_dispatch_trusts_the_catalog_ca() {
    use crate::agent::command::{HttpMessageDispatcher, MessageDispatcher};
    assert_trusts_catalog_ca("{}", |url| async move {
        let recipient =
            ah_rest_api_contract::cross_agent_messaging::parse_recipient("id:peer").unwrap();
        let request = ah_rest_api_contract::CrossAgentRequest::new("session-1", recipient, "hi");
        let _ = HttpMessageDispatcher::new(url.clone())
            .dispatch(&session_context(&url), &request)
            .await;
    })
    .await;
}

#[tokio::test]
async fn host_sse_session_events_trust_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::agent::start::render_host_sse_session_events(&url, "session-1").await;
    })
    .await;
}

#[tokio::test]
async fn enrollment_http_client_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let client =
            crate::server::enrollment_pool::production_connector::enrollment_http_client(&url)
                .unwrap();
        let _ = client.get(&url).send().await;
    })
    .await;
}

#[tokio::test]
async fn set_password_sign_in_probe_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::server::set_password::sign_in_required(&url).await;
    })
    .await;
}

#[tokio::test]
async fn session_fork_readiness_probe_trusts_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let _ = crate::session_fork::session_readiness(&url, &AuthConfig::default(), "s").await;
    })
    .await;
}

#[tokio::test]
async fn rest_target_raw_requests_trust_the_catalog_ca() {
    assert_trusts_catalog_ca("{}", |url| async move {
        let target =
            crate::rest_cli::RestTarget::from_base_url(&url, AuthConfig::default()).unwrap();
        let _ = target.get_json_optional::<serde_json::Value>("/api/v1/healthz").await;
    })
    .await;
}

/// The attach tunnel dials `wss://` at the address the catalog names. The
/// server completes TLS and then drops the connection, so the WebSocket
/// upgrade itself fails either way; the handshake count is what differs.
#[tokio::test]
async fn attach_tunnel_websocket_trusts_the_catalog_ca() {
    // `main` installs the process-level crypto provider before any dial; the
    // default (no-CA) connector needs it, as in production.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    assert_trusts_catalog_ca("{}", |url| async move {
        let wss = url.replacen("https://", "wss://", 1);
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            crate::session_attach::open(&format!("{wss}/attach"), None),
        )
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn platform_entitlement_lookup_trusts_the_catalog_ca() {
    use crate::agent::extensions_entitlement::PlatformEntitlementSource;
    use ah_rest_client::trust::test_tls::assert_trusts_catalog_ca;
    assert_trusts_catalog_ca("{}", |url| async move {
        // ureq is blocking: keep it off the runtime that drives the server.
        let _ = tokio::task::spawn_blocking(move || {
            let source = PlatformEntitlementSource::new(Some(url), None);
            let _ =
                ah_extensions::entitlement::EntitlementSource::is_entitled(&source, "org", "sku");
        })
        .await;
    })
    .await;
}

// ---------------------------------------------------------------------------
// The retired `AH_INSECURE_TLS` toggle (operator decision D, 2026-11-21).
//
// The enrollment-pool HTTP client and the agent host session stream used to
// turn certificate verification off entirely when `AH_INSECURE_TLS` was set.
// Trust for an internal or self-signed hub goes ONLY through the server's
// `ca_cert_file` now. These tests keep the variable set in the process
// environment and assert that an untrusted certificate is still refused, while
// the registered CA still works (a real HTTPS server behind a throwaway CA, no
// mock). Without the removal the first assertion fails.
// ---------------------------------------------------------------------------

use ah_rest_client::trust::test_tls::TestTlsServer;
use std::sync::atomic::Ordering;

/// Sets `AH_INSECURE_TLS=1` for the scope of a test and restores the previous
/// state. The environment is process-wide, so the guard also holds a lock that
/// serialises the tests using it.
struct InsecureTlsEnv {
    previous: Option<std::ffi::OsString>,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl InsecureTlsEnv {
    async fn set() -> Self {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let lock = LOCK.lock().await;
        let previous = std::env::var_os("AH_INSECURE_TLS");
        std::env::set_var("AH_INSECURE_TLS", "1");
        Self {
            previous,
            _lock: lock,
        }
    }
}

impl Drop for InsecureTlsEnv {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var("AH_INSECURE_TLS", value),
            None => std::env::remove_var("AH_INSECURE_TLS"),
        }
    }
}

/// With `AH_INSECURE_TLS=1` set, `call` must still be refused by a server whose
/// CA is not registered and must succeed once the CA is.
async fn assert_insecure_env_does_not_bypass_verification<F, Fut>(call: F)
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let _env = InsecureTlsEnv::set().await;
    let server = TestTlsServer::start("{}").await;
    let dir = tempfile::tempdir().expect("temporary directory");

    call(server.url.clone()).await;
    assert_eq!(
        server.handshakes.load(Ordering::SeqCst),
        0,
        "AH_INSECURE_TLS must not make the client accept an untrusted certificate"
    );

    server.register_catalog_ca(dir.path(), "hub");
    call(server.url.clone()).await;
    assert!(
        server.handshakes.load(Ordering::SeqCst) >= 1,
        "the server's ca_cert_file must still make the connection succeed"
    );
}

#[tokio::test]
async fn host_sse_session_events_ignore_ah_insecure_tls() {
    assert_insecure_env_does_not_bypass_verification(|url| async move {
        let _ = crate::agent::start::render_host_sse_session_events(&url, "session-1").await;
    })
    .await;
}

#[tokio::test]
async fn enrollment_http_client_ignores_ah_insecure_tls() {
    assert_insecure_env_does_not_bypass_verification(|url| async move {
        let client =
            crate::server::enrollment_pool::production_connector::enrollment_http_client(&url)
                .unwrap();
        let _ = client.get(&url).send().await;
    })
    .await;
}
