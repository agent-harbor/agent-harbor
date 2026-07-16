// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the request-scoped, same-origin noVNC reverse proxy
//! auth boundary (Interactive-Login-Requests M2/M5/M6).
//!
//! The proxy is mounted at bare `/novnc/{request_id}/*` rather than under
//! `/api/v1` so the WebUI login-card iframe and VNC WebSocket remain same-origin.
//! That router is merged after the main app has already been wrapped in the
//! common middleware stack, so it must carry its own tenant/auth middleware
//! layer.
//!
//! **M6:** there is no globally reachable remote-view session. A request to the
//! un-scoped/global `/novnc/` path (no request id) is rejected — every surface
//! is reached only through a request-id-scoped, owner-authorized path.

#![cfg(unix)]

use std::fs::File;
use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceEntry};
use ah_domain_types::remote_view::{
    RemoteViewConfig, RemoteViewConnectionState, RemoteViewProvider, RemoteViewStatus,
};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use serial_test::serial;

const NOVNC_AUTH_API_KEY: &str = "novnc-auth-test-api-key-do-not-use-in-production";
/// The tenant an ApiKey-authenticated request resolves to (tenant zero). The
/// request-scoped proxy binds the surface `owner` to this authenticated tenant
/// id, so the owner-admitted cases below use it and the forbidden case uses a
/// different one.
const DEFAULT_TENANT_ID: &str = "00000000-0000-0000-0000-000000000000";
const OTHER_TENANT_ID: &str = "11111111-1111-1111-1111-111111111111";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ah-novnc-auth-{name}-{now}.log"));
        let file = File::create(&path).expect("create novnc auth test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write novnc auth test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// A per-test surface registry directory, pointed to by
/// `AH_LOGIN_SURFACE_REGISTRY_DIR`, so the server-side request-scoped proxy
/// resolves an isolated registry.
struct RegistryDir {
    dir: tempfile::TempDir,
    _env: EnvGuard,
}

impl RegistryDir {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("surface registry temp dir");
        let env = EnvGuard::set("AH_LOGIN_SURFACE_REGISTRY_DIR", dir.path());
        Self { dir, _env: env }
    }

    /// Write a request-scoped surface entry keyed by `request_id`, owned by
    /// `owner`, whose upstream noVNC bind is `web_client_url`. Uses this test
    /// process's own PID as the live host so the liveness gate passes.
    fn write_surface(&self, request_id: &str, owner: &str, web_client_url: &str) {
        let live_pid = std::process::id();
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "127.0.0.1:5900".to_string(),
            host_id: format!("login-{request_id}"),
            access_token: None,
            web_client_url: Some(web_client_url.to_string()),
        };
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(live_pid),
        };
        let entry = LoginSurfaceEntry {
            request_id: request_id.to_string(),
            owner: Some(owner.to_string()),
            surface: LoginSurface::remote_view(request_id, "gemini"),
            config: Some(config),
            status: Some(status),
            pids: vec![live_pid],
        };
        let path = self.dir.path().join(format!("login-surface-{request_id}.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&entry).unwrap())
            .expect("write surface entry");
    }
}

async fn spawn_server_with_api_key() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read ephemeral port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        api_key: Some(NOVNC_AUTH_API_KEY.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", bind);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server with api_key did not become healthy at {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    (bind, handle)
}

/// The request-scoped `/novnc/{id}/*` proxy still enforces the tenant/auth
/// boundary: an unauthenticated GET is rejected (401), and a correctly
/// authenticated one reaches the proxy (and fails downstream at the unreachable
/// upstream). The surface is owned by the authenticated (default) tenant so the
/// owner check admits it.
#[tokio::test]
#[serial(remote_view_state)]
async fn novnc_proxy_requires_auth_when_configured() {
    let mut log = TestLog::new("requires-auth");
    let registry = RegistryDir::new();
    // Port 1 should be unreachable, so an authorized request reaches the proxy
    // and fails downstream (502).
    registry.write_surface("req-auth", DEFAULT_TENANT_ID, "127.0.0.1:1");

    let (bind, handle) = spawn_server_with_api_key().await;
    let client = Client::new();

    let response = client
        .get(format!("{}/novnc/req-auth/vnc.html", bind))
        .send()
        .await
        .expect("unauthenticated novnc request");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "unauthenticated status={status} body={:?}",
        body.chars().take(200).collect::<String>()
    ));

    assert_eq!(
        status.as_u16(),
        401,
        "noVNC proxy must reject unauthenticated GET when api_key is configured; body: {}",
        body.chars().take(200).collect::<String>()
    );
    assert!(
        body.contains("unauthorized") || body.contains("Missing") || body.contains("Invalid"),
        "401 body should come from tenant middleware; got: {body}"
    );

    let response = client
        .get(format!("{}/novnc/req-auth/vnc.html", bind))
        .header("Authorization", format!("ApiKey {NOVNC_AUTH_API_KEY}"))
        .send()
        .await
        .expect("authenticated novnc request");
    let status = response.status();
    log.record(format!("authenticated status={status}"));

    assert_ne!(
        status.as_u16(),
        401,
        "correct ApiKey credential must be accepted for /novnc/{{id}}/*"
    );
    assert!(
        status.as_u16() == 502 || status.as_u16() == 503,
        "authenticated request should reach the proxy and surface upstream failure; got {status}"
    );

    handle.abort();
}

/// M6 acceptance: there is NO globally reachable remote-view session. A request
/// to the un-scoped/global `/novnc/` path (no request id) is rejected, and a
/// first path segment that names no live request surface is likewise
/// unavailable — the legacy global fallthrough is gone. Only a request-scoped,
/// owner-authorized path reaches a surface.
#[tokio::test]
#[serial(remote_view_state)]
async fn e2e_no_globally_reachable_remote_view() {
    let mut log = TestLog::new("no-global");
    let registry = RegistryDir::new();
    // A real, live, owner-authorized surface exists for one request id — but it
    // must ONLY be reachable through its own request-scoped path.
    registry.write_surface("live-req", DEFAULT_TENANT_ID, "127.0.0.1:1");

    let (bind, handle) = spawn_server_with_api_key().await;
    let client = Client::new();
    let auth = format!("ApiKey {NOVNC_AUTH_API_KEY}");

    // 1. The bare, un-scoped global path (the legacy `/novnc/vnc.html`) has no
    //    request id and no global session to fall back to → 503, never a proxied
    //    surface. This is the exact request the pre-M6 global fallthrough served.
    for global_path in ["/novnc/vnc.html", "/novnc/websockify", "/novnc/", "/novnc"] {
        let response = client
            .get(format!("{bind}{global_path}"))
            .header("Authorization", &auth)
            .send()
            .await
            .expect("global novnc request");
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        log.record(format!("global {global_path} → {status} body={body:?}"));
        assert_eq!(
            status.as_u16(),
            503,
            "the global/un-scoped {global_path} must NOT reach any surface (no global session \
             since M6); got {status} body={body}"
        );
    }

    // 2. An unknown request id (no live surface) is unavailable — again no global
    //    fallthrough.
    let response = client
        .get(format!("{bind}/novnc/no-such-request/vnc.html"))
        .header("Authorization", &auth)
        .send()
        .await
        .expect("unknown-request novnc request");
    assert_eq!(
        response.status().as_u16(),
        503,
        "an unknown request id must be unavailable, not fall through to a global session"
    );

    // 3. The request-scoped, owner-authorized path DOES reach the surface (it
    //    reaches the proxy and fails at the unreachable upstream → 502), proving
    //    surfaces are reachable ONLY through their request-scoped endpoint.
    let response = client
        .get(format!("{bind}/novnc/live-req/vnc.html"))
        .header("Authorization", &auth)
        .send()
        .await
        .expect("request-scoped novnc request");
    let status = response.status();
    log.record(format!("request-scoped live-req → {status}"));
    assert_eq!(
        status.as_u16(),
        502,
        "the owner-authorized request-scoped path must reach the proxy (then fail at the \
         unreachable upstream); got {status}"
    );

    handle.abort();
}

/// Per-request authorization (M5): a caller who is not the request owner cannot
/// reach the surface even by its request-scoped path. Here the surface is owned
/// by a DIFFERENT tenant than the authenticated (default) caller, so the owner
/// check forbids it (403) — a live surface is indistinguishable from a missing
/// one across the tenant boundary.
#[tokio::test]
#[serial(remote_view_state)]
async fn novnc_proxy_forbids_non_owner_request_scoped_access() {
    let mut log = TestLog::new("non-owner");
    let registry = RegistryDir::new();
    registry.write_surface("owned-elsewhere", OTHER_TENANT_ID, "127.0.0.1:1");

    let (bind, handle) = spawn_server_with_api_key().await;
    let client = Client::new();

    let response = client
        .get(format!("{bind}/novnc/owned-elsewhere/vnc.html"))
        .header("Authorization", format!("ApiKey {NOVNC_AUTH_API_KEY}"))
        .send()
        .await
        .expect("non-owner novnc request");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("non-owner → {status} body={body:?}"));
    assert_eq!(
        status.as_u16(),
        403,
        "a non-owner tenant must be forbidden from another request's surface; got {status}"
    );

    handle.abort();
}

/// SSRF guard, request-scoped: if a surface entry's `web_client_url` is not a
/// loopback bind, the proxy refuses to forward (503, its own reject branch)
/// rather than becoming an outbound HTTP client, even for the owner. The
/// discriminator is 503 (rejected before any outbound attempt) vs 502 (upstream
/// connect attempted and failed).
#[tokio::test]
#[serial(remote_view_state)]
async fn novnc_proxy_rejects_non_loopback_upstream() {
    let mut log = TestLog::new("non-loopback");
    let registry = RegistryDir::new();
    // TEST-NET-3 (RFC 5737) documentation range; stands in for the AWS metadata
    // endpoint as an SSRF target without requiring network egress.
    registry.write_surface("ssrf-req", DEFAULT_TENANT_ID, "203.0.113.1:80");

    let (bind, handle) = spawn_server_with_api_key().await;
    let client = Client::new();

    let response = client
        .get(format!("{bind}/novnc/ssrf-req/vnc.html"))
        .header("Authorization", format!("ApiKey {NOVNC_AUTH_API_KEY}"))
        .send()
        .await
        .expect("authenticated novnc request");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "status={status} body={:?}",
        body.chars().take(200).collect::<String>()
    ));

    assert_eq!(
        status.as_u16(),
        503,
        "noVNC proxy must refuse to forward to a non-loopback upstream (SSRF guard); \
         a 502 or 200 here means an outbound connection was attempted. body: {body}"
    );

    handle.abort();
}

/// SSRF regression via URL authority smuggling, request-scoped: a
/// `web_client_url` such as `"127.0.0.1:6080@203.0.113.1"` splits at the last
/// colon with an apparent loopback host but is parsed per RFC 3986 as
/// `userinfo="127.0.0.1:6080"` + `host="203.0.113.1"`. The proxy must reject it
/// (503, its own reject branch) rather than parse it into an outbound request.
#[tokio::test]
#[serial(remote_view_state)]
async fn novnc_proxy_rejects_userinfo_smuggling_ssrf() {
    let mut log = TestLog::new("userinfo-smuggling");
    let registry = RegistryDir::new();
    registry.write_surface(
        "smuggle-req",
        DEFAULT_TENANT_ID,
        "127.0.0.1:6080@203.0.113.1",
    );

    let (bind, handle) = spawn_server_with_api_key().await;
    let client = Client::new();

    let response = client
        .get(format!("{bind}/novnc/smuggle-req/vnc.html"))
        .header("Authorization", format!("ApiKey {NOVNC_AUTH_API_KEY}"))
        .send()
        .await
        .expect("authenticated novnc request");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "status={status} body={:?}",
        body.chars().take(200).collect::<String>()
    ));

    assert_eq!(
        status.as_u16(),
        503,
        "noVNC proxy must refuse to forward when the surface authority hides a userinfo@target \
         payload (SSRF guard); a 502 or 200 here means the outbound URL was parsed as \
         userinfo + attacker host. body: {body}"
    );

    handle.abort();
}
