// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Negative tests for the Remote Mode authentication boundaries. All network
//! traffic stays on ephemeral loopback listeners with synthetic credentials.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_rest_server::auth::{AuthConfig, auth_middleware};
use ah_rest_server::middleware::tenant::{
    TenantMiddlewareConfig, create_tenant_layer, tenant_middleware,
};
use ah_rest_server::tray_metrics::{LOCAL_DEVICE_NAME, MultiServerSubscriber, TokenRateAggregator};
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::{Router, middleware, routing::get};
use tower::ServiceExt;

#[cfg(unix)]
#[path = "common/isolated_home.rs"]
mod isolated_home;

struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The handler records access and returns a protected identifier so denial
/// checks cover both side effects and response disclosure behind real auth.
fn protected_router(auth: AuthConfig, tenant_layer: bool) -> (Router, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let handler_hits = hits.clone();
    let app = Router::new().route(
        "/api/v1/tasks",
        get(move || {
            handler_hits.fetch_add(1, Ordering::SeqCst);
            async { "protected-task-id protected-task-payload" }
        }),
    );
    let app = if tenant_layer {
        app.layer(middleware::from_fn_with_state(
            create_tenant_layer(TenantMiddlewareConfig {
                auth_config: auth,
                ..Default::default()
            }),
            tenant_middleware,
        ))
    } else {
        app.layer(middleware::from_fn(move |req, next| {
            auth_middleware(auth.clone(), req, next)
        }))
    };
    (app, hits)
}

/// Revoking the last per-user key must leave an empty allowlist, rather than
/// turn an authenticated deployment into an anonymous owner endpoint.
#[tokio::test]
async fn empty_api_key_allowlist_denies_anonymous_and_revoked_keys() {
    let mut log = TestLog::new("empty-api-key-allowlist");
    for tenant_layer in [true, false] {
        let (app, hits) = protected_router(AuthConfig::with_api_keys(HashMap::new()), tenant_layer);
        for authorization in [None, Some("ApiKey revoked-test-key")] {
            let mut request = Request::builder().uri("/api/v1/tasks").header("X-User-Id", "owner");
            if let Some(value) = authorization {
                request = request.header("Authorization", value);
            }
            let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            log.record(format!("tenant_layer={tenant_layer} authorization={authorization:?} status={status} body={body:?}"));
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert!(!String::from_utf8_lossy(&body).contains("protected-task"));
            assert_eq!(
                hits.load(Ordering::SeqCst),
                0,
                "protected handler must never run"
            );
        }
    }
}

/// Absence of an allowlist still means explicitly unconfigured authentication;
/// configuring an empty one must not disable other valid credential methods.
#[tokio::test]
async fn configured_key_and_unconfigured_auth_keep_working() {
    let mut log = TestLog::new("api-key-allowlist-controls");
    let shared_key = AuthConfig {
        api_keys: Some(HashMap::new()),
        ..AuthConfig::with_api_key("registered-key".to_string())
    };
    let per_user_key = AuthConfig::with_api_keys(HashMap::from([(
        "registered-key".to_string(),
        "registered-user".to_string(),
    )]));
    for tenant_layer in [true, false] {
        for (auth, authorization) in [
            (AuthConfig::default(), None),
            (shared_key.clone(), Some("ApiKey registered-key")),
            (per_user_key.clone(), Some("ApiKey registered-key")),
        ] {
            let (app, hits) = protected_router(auth, tenant_layer);
            let mut request = Request::builder().uri("/api/v1/tasks");
            if let Some(value) = authorization {
                request = request.header("Authorization", value);
            }
            let response = app.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            log.record(format!("tenant_layer={tenant_layer} authorization={authorization:?} status={status} body={body:?}"));
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body.as_ref(), b"protected-task-id protected-task-payload");
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
    }
}

/// Sets environment variables for the life of the guard.
#[cfg(unix)]
struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

#[cfg(unix)]
impl EnvGuard {
    fn set(values: &[(&'static str, &std::path::Path)]) -> Self {
        Self(
            values
                .iter()
                .map(|(key, value)| {
                    let previous = std::env::var_os(key);
                    // SAFETY: the tests that set it are serialized (`serial(env)`).
                    unsafe { std::env::set_var(key, value) };
                    (*key, previous)
                })
                .collect(),
        )
    }
}

#[cfg(unix)]
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, previous) in &self.0 {
            // SAFETY: as in `set`.
            unsafe {
                match previous {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// A process that stands in for a surface's display host. Killed on drop.
#[cfg(unix)]
struct HostProcess(std::process::Child);

#[cfg(unix)]
impl Drop for HostProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The `ah_audit` events this test binary has seen, each as its fields.
#[cfg(unix)]
fn audit_events() -> &'static std::sync::Mutex<Vec<BTreeMap<String, String>>> {
    static EVENTS: std::sync::OnceLock<std::sync::Mutex<Vec<BTreeMap<String, String>>>> =
        std::sync::OnceLock::new();
    EVENTS.get_or_init(|| {
        use tracing_subscriber::layer::SubscriberExt as _;
        let subscriber = tracing_subscriber::registry().with(AuditCapture);
        tracing::subscriber::set_global_default(subscriber).expect("install the capture");
        std::sync::Mutex::new(Vec::new())
    })
}

/// Collects the audit log into [`audit_events`].
#[cfg(unix)]
struct AuditCapture;

#[cfg(unix)]
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for AuditCapture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_string(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_string(), value.to_string());
            }
        }
        if event.metadata().target() != "ah_audit" {
            return;
        }
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        if let Ok(mut events) = audit_events().lock() {
            events.push(fields.0);
        }
    }
}

/// How often the audit log holds an event with each of these fields. No event
/// may hold `token`.
#[cfg(unix)]
fn logged(fields: &[(&str, &str)], token: &str) -> usize {
    // A copy: a failed assertion must not poison the lock for the other tests.
    let events = audit_events().lock().expect("events").clone();
    assert!(
        !events.iter().flat_map(BTreeMap::values).any(|value| value.contains(token)),
        "the audit log holds the token"
    );
    events
        .iter()
        .filter(|event| {
            fields
                .iter()
                .all(|(key, value)| event.get(*key).map(String::as_str) == Some(*value))
        })
        .count()
}

/// A login request with a live remote view, in a home and a surface registry
/// of its own. The view's upstream is a stand-in HTTP page, since no
/// compositor runs here.
#[cfg(unix)]
struct LiveRemoteView {
    view: String,
    hits: Arc<AtomicUsize>,
    client: reqwest::Client,
    log: TestLog,
    _upstream: MockServer,
    _host: HostProcess,
    // Restores the variable before its directory and the home are removed.
    _env: EnvGuard,
    _registry: tempfile::TempDir,
    _home: isolated_home::IsolatedHome,
}

#[cfg(unix)]
impl LiveRemoteView {
    async fn start() -> Self {
        use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceEntry, entry_path};
        use ah_domain_types::remote_view::{
            RemoteViewConfig, RemoteViewConnectionState, RemoteViewProvider, RemoteViewStatus,
        };

        const REQUEST: &str = "4242";
        audit_events();
        // By its full path, found before the test changes `PATH`.
        let sleep = which::which("sleep").expect("sleep is on PATH");
        let home = isolated_home::IsolatedHome::enter().expect("home");
        let registry = tempfile::tempdir().expect("registry");
        let env = EnvGuard::set(&[("AH_LOGIN_SURFACE_REGISTRY_DIR", registry.path())]);
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        let upstream = MockServer::start(Router::new().fallback(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            async { "remote-view-page" }
        }))
        .await;
        let host = HostProcess(
            std::process::Command::new(sleep)
                .arg("600")
                .spawn()
                .expect("start a stand-in host process"),
        );
        let live = host.0.id();
        let entry = LoginSurfaceEntry {
            request_id: REQUEST.to_string(),
            owner: None,
            surface: LoginSurface::remote_view(REQUEST, "login"),
            config: Some(RemoteViewConfig {
                provider: RemoteViewProvider::Wayvnc,
                server_endpoint: "127.0.0.1:9".to_string(),
                host_id: format!("login-{REQUEST}"),
                access_token: None,
                web_client_url: Some(upstream.base_url.trim_start_matches("http://").to_string()),
            }),
            status: Some(RemoteViewStatus {
                provider: RemoteViewProvider::Wayvnc,
                state: RemoteViewConnectionState::Connected,
                viewer_count: 0,
                host_pid: Some(live),
            }),
            pids: vec![live],
        };
        std::fs::write(
            entry_path(REQUEST).expect("a plain request id"),
            serde_json::to_string(&entry).expect("encode the surface"),
        )
        .expect("write the surface entry");
        Self {
            view: format!("/novnc/{REQUEST}/vnc.html"),
            hits,
            client: reqwest::Client::new(),
            log: TestLog::new("remote-view-credentials"),
            _upstream: upstream,
            _host: host,
            _env: env,
            _registry: registry,
            _home: home,
        }
    }

    /// `GET url` with that `Authorization`: the status, and whether the view's
    /// own page was answered.
    async fn open(&mut self, url: String, authorization: Option<&str>) -> (u16, bool) {
        let mut call = self.client.get(url);
        if let Some(value) = authorization {
            call = call.header("Authorization", value);
        }
        let answer = call.send().await.expect("an answer");
        let status = answer.status().as_u16();
        let body = answer.text().await.expect("a body");
        self.log.record(format!("status={status} body={body}"));
        (status, body.contains("remote-view-page"))
    }
}

/// A whole server on loopback, with its REST port and its session listener.
/// Stopped on drop.
#[cfg(unix)]
struct ViewServer {
    rest: String,
    sessions: String,
    state: ah_rest_server::state::AppState,
    serving: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl ViewServer {
    async fn start(api_key: Option<&str>, jwt_secret: Option<&str>) -> Self {
        use ah_rest_server::dependencies::DefaultServerDependencies;
        use ah_rest_server::{Server, ServerConfig};

        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
            database_path: ":memory:".to_string(),
            api_key: api_key.map(str::to_string),
            jwt_secret: jwt_secret.map(str::to_string),
            ..Default::default()
        };
        let state = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies")
            .into_state();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let rest = format!("http://{}", bound.local_addr());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let sessions = format!("http://{}", listener.local_addr().expect("an address"));
        let bound = bound.with_session_listener(listener);
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            rest,
            sessions,
            state,
            serving,
        }
    }
}

#[cfg(unix)]
impl Drop for ViewServer {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

/// Opens the live remote view of a login request with the credential `mint`
/// gives (its `Authorization` scheme and token) and requires `403`
/// (`specs/Interactive-Login-Requests.md`, the `/novnc/` proxy) and an audit
/// event. One test per kind of token calls it.
///
/// It covers a server with REST authentication off and one with it on, and on
/// each the session listener and the REST port. The view logs its refusal; a
/// session token never reaches it on the session listener, which admits that
/// token on its own routes only and logs the refusal itself.
#[cfg(unix)]
async fn a_remote_view_refuses(
    kind: &str,
    mint: fn(&ah_rest_server::sdk_auth::SdkTokenIssuer) -> (&'static str, String),
) {
    const KEY: &str = "synthetic-rest-key";
    let mut live = LiveRemoteView::start().await;
    let view = live.view.clone();
    for api_key in [None, Some(KEY)] {
        let server = ViewServer::start(api_key, None).await;
        let (rest, sessions) = (&server.rest, &server.sessions);
        let (scheme, token) = mint(&server.state.sdk_tokens);
        let agent = format!("{scheme} {token}");
        if api_key.is_some() {
            assert_eq!(
                live.open(format!("{rest}{view}"), None).await,
                (401, false),
                "vacuity: the view needs a credential"
            );
        }
        let person = api_key.map(|key| format!("ApiKey {key}"));
        assert_eq!(
            live.open(format!("{rest}{view}"), person.as_deref()).await,
            (200, true),
            "vacuity: the view is live"
        );
        assert_ne!(
            live.open(format!("{sessions}/api/v1/healthz"), Some(&agent)).await.0,
            401,
            "vacuity: the session listener takes the token"
        );
        let opened = live.hits.load(Ordering::SeqCst);
        for (port, base) in [("SESSION-LISTENER", sessions), ("REST-PORT", rest)] {
            let event = if scheme == "AhSessionToken" && base == sessions {
                vec![
                    ("event", "session_listener_refused"),
                    ("path", view.as_str()),
                ]
            } else {
                vec![
                    ("event", "remote_view_refused"),
                    ("method", "GET"),
                    ("path", view.as_str()),
                    ("credential", "agent_token"),
                ]
            };
            let before = logged(&event, &token);
            assert_eq!(
                live.open(format!("{base}{view}"), Some(&agent)).await,
                (403, false),
                "REMOTE-VIEW-CREDENTIAL on the {port}, {kind}, REST authentication: {}",
                api_key.is_some()
            );
            assert_eq!(
                logged(&event, &token),
                before + 1,
                "REMOTE-VIEW-AUDIT on the {port}, {kind}"
            );
        }
        assert_eq!(
            live.hits.load(Ordering::SeqCst),
            opened,
            "REMOTE-VIEW-CREDENTIAL: the request reached the view, {kind}"
        );
    }
}

/// A Manager session's `Bearer` token (`mint_manager_jwt_with`) is a valid REST
/// credential, but it does not open the view either. The view refuses it by its
/// signed claim, so the refusal does not rest on what the Manager's route
/// allowlist happens to hold; the audit event tells the two apart. An ordinary
/// token signed with the same secret opens the view. The session listener takes
/// no `Bearer` token at all (`401`).
///
/// Falsifying mutation: `refuse_agent_credential` does not look at the claim.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_a_managers_bearer_token() {
    use ah_rest_server::ServerConfig;
    use ah_rest_server::manager_consent::mint_manager_jwt_with;

    const SECRET: &str = "synthetic-jwt-secret-long-enough-for-hmac-256-bits";
    let mut live = LiveRemoteView::start().await;
    let view = live.view.clone();
    let server = ViewServer::start(None, Some(SECRET)).await;
    let (rest, sessions) = (&server.rest, &server.sessions);
    let token = mint_manager_jwt_with(
        &ServerConfig {
            jwt_secret: Some(SECRET.to_string()),
            ..Default::default()
        },
        "installer",
        &ah_local_db::TenantContext::default(),
        "session-1",
        Duration::from_secs(600),
    )
    .expect("mint");
    let person = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &serde_json::json!({ "sub": "installer", "exp": 4_102_444_800_u64, "roles": ["owner"] }),
        &jsonwebtoken::EncodingKey::from_secret(SECRET.as_bytes()),
    )
    .expect("sign");
    let (manager, person) = (format!("Bearer {token}"), format!("Bearer {person}"));
    assert_eq!(
        live.open(format!("{rest}{view}"), Some(&person)).await,
        (200, true),
        "vacuity: an ordinary token opens the live view"
    );
    assert_eq!(
        live.open(format!("{rest}/api/v1/sessions"), Some(&manager)).await.0,
        200,
        "vacuity: the server takes the Manager's token"
    );
    let opened = live.hits.load(Ordering::SeqCst);
    assert_eq!(
        live.open(format!("{rest}{view}"), Some(&manager)).await,
        (403, false),
        "REMOTE-VIEW-MANAGER on the REST port"
    );
    assert_eq!(
        logged(
            &[
                ("event", "remote_view_refused"),
                ("method", "GET"),
                ("path", view.as_str()),
                ("credential", "manager_token"),
                ("manager_session", "session-1"),
            ],
            &token
        ),
        1,
        "REMOTE-VIEW-MANAGER: the view itself refuses the token, and logs it"
    );
    // Counted before and after: a session token's refusal there reads the same.
    let event = [
        ("event", "session_listener_refused"),
        ("path", view.as_str()),
    ];
    let before = logged(&event, &token);
    assert_eq!(
        live.open(format!("{sessions}{view}"), Some(&manager)).await,
        (401, false),
        "REMOTE-VIEW-MANAGER on the session listener"
    );
    assert_eq!(
        logged(&event, &token),
        before + 1,
        "REMOTE-VIEW-MANAGER: the session listener logs its refusal"
    );
    assert_eq!(
        live.hits.load(Ordering::SeqCst),
        opened,
        "REMOTE-VIEW-MANAGER: the request reached the view"
    );
}

/// Falsifying mutation: `refuse_agent_credential` lets a task's SDK token through.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_an_sdk_token() {
    a_remote_view_refuses("a task's SDK token", |issuer| {
        let token = issuer.mint_token_for_role("task-1", "worker", None, None).expect("mint");
        ("AhSdkToken", token)
    })
    .await;
}

/// Falsifying mutation: `refuse_agent_credential` lets a Manager's token through.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_a_managers_token() {
    a_remote_view_refuses("a Manager's token", |issuer| {
        let token = issuer.mint_manager_token("task-1").expect("mint");
        ("AhSdkToken", token)
    })
    .await;
}

/// Falsifying mutation: `refuse_agent_credential` lets a session launch's token through.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_a_session_launch_token() {
    a_remote_view_refuses("a session launch's token", |issuer| {
        let token = issuer.mint_session_launch_token("task-1", None, "session-1").expect("mint");
        ("AhSdkToken", token)
    })
    .await;
}

/// Falsifying mutation: `refuse_agent_credential` lets an operation's token through.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_an_operations_token() {
    a_remote_view_refuses("an operation's token", |issuer| {
        let token = issuer
            .mint_operation_token("task-1", "manager", None, "operation-1")
            .expect("mint");
        ("AhSdkToken", token)
    })
    .await;
}

/// Falsifying mutation: `refuse_agent_credential` lets a session capability token through.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_a_session_capability_token() {
    a_remote_view_refuses("a session capability token", |issuer| {
        let token = issuer.mint_session_capability_token("session-1", &[]).expect("mint");
        ("AhSessionToken", token)
    })
    .await;
}

/// Falsifying mutation: `refuse_agent_credential` lets a limit-ingest token through.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(ah_home, env, login_surface_registry)]
async fn a_remote_view_does_not_open_for_a_limit_ingest_token() {
    a_remote_view_refuses("a limit-ingest token", |issuer| {
        let token = issuer
            .mint_limit_ingest_token(
                "session-1",
                &["codex:work".to_string()],
                ah_rest_server::sdk_auth::LimitIngestBinding::Detached,
            )
            .expect("mint")
            .token;
        ("AhSessionToken", token)
    })
    .await;
}

struct MockServer {
    base_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(app: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base_url, task }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Stop the subscriber on assertion failure too: its tasks otherwise retain an
/// Arc to their owner until explicitly removed from the catalog.
struct Subscription(Arc<MultiServerSubscriber>);

impl Drop for Subscription {
    fn drop(&mut self) {
        self.0.reconcile(&BTreeMap::new());
    }
}

/// A direct authenticated SSE response must still contribute to the tray after
/// redirect following is disabled.
#[tokio::test]
async fn metrics_subscription_accepts_authenticated_stream() {
    use axum::response::Sse;
    use axum::response::sse::Event;
    use futures::StreamExt;

    let mut log = TestLog::new("metrics-direct-authenticated-stream");
    let (headers_tx, mut headers_rx) = tokio::sync::mpsc::unbounded_channel();
    let server = MockServer::start(Router::new().route(
        "/api/v1/metrics/tokens",
        get(move |headers: HeaderMap| {
            let _ = headers_tx.send(headers);
            async {
                let event = Event::default()
                    .data(r#"{"activeAgents":2,"tokensPerSec":7.0,"targetTokensPerSec":10.0}"#);
                // Keep the connection alive until the fixture is dropped, so
                // the contribution remains online for the assertion.
                Sse::new(
                    futures::stream::once(async { Ok::<_, std::convert::Infallible>(event) })
                        .chain(futures::stream::pending()),
                )
            }
        }),
    ))
    .await;
    let subscription = Subscription(Arc::new(MultiServerSubscriber::new(LOCAL_DEVICE_NAME)));
    subscription.0.reconcile(&BTreeMap::from([(
        "direct-server".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: server.base_url.clone(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("synthetic-direct-test-key".to_string()),
            api_key_file: None,
            user_id: Some("test-user".to_string()),
            enabled: true,
            ca_cert_file: None,
        },
    )]));
    let headers = tokio::time::timeout(Duration::from_secs(5), headers_rx.recv())
        .await
        .unwrap()
        .unwrap();
    log.record(format!("direct server received headers: {headers:?}"));
    assert_eq!(headers["authorization"], "ApiKey synthetic-direct-test-key");
    assert_eq!(headers["x-user-id"], "test-user");
    let local = TokenRateAggregator::new(10.0).snapshot();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let merged = subscription.0.merged(local.clone()).unwrap();
            if merged.active_agents == 2 {
                log.record(format!("authenticated SSE contribution: {merged:?}"));
                assert_eq!(merged.tokens_per_sec, 7.0);
                assert_eq!(merged.degraded, None);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("direct SSE contribution arrives");
}

/// A redirect from the configured endpoint must never send its API key or
/// attribution header to a different origin. Exercise the production subscriber
/// with two real HTTP listeners, rather than a substitute HTTP client.
#[tokio::test]
async fn metrics_subscription_does_not_forward_credentials_on_redirect() {
    let mut log = TestLog::new("metrics-redirect-credentials");
    let (leaked_tx, mut leaked_rx) = tokio::sync::mpsc::unbounded_channel();
    let destination = MockServer::start(Router::new().route(
        "/capture",
        get(move |headers: HeaderMap| {
            let _ = leaked_tx.send(headers);
            async { StatusCode::NO_CONTENT }
        }),
    ))
    .await;
    let redirect_url = format!("{}/capture", destination.base_url);
    let (source_tx, mut source_rx) = tokio::sync::mpsc::unbounded_channel();
    let source = MockServer::start(Router::new().route(
        "/api/v1/metrics/tokens",
        get(move |headers: HeaderMap| {
            let _ = source_tx.send(headers);
            let redirect_url = redirect_url.clone();
            async move { axum::response::Redirect::temporary(&redirect_url) }
        }),
    ))
    .await;
    let subscription = Subscription(Arc::new(MultiServerSubscriber::new(LOCAL_DEVICE_NAME)));
    subscription.0.reconcile(&BTreeMap::from([(
        "test-server".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: source.base_url.clone(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("synthetic-redirect-test-key".to_string()),
            api_key_file: None,
            user_id: Some("test-user".to_string()),
            enabled: true,
            ca_cert_file: None,
        },
    )]));
    let original = tokio::time::timeout(Duration::from_secs(5), source_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        original["authorization"],
        "ApiKey synthetic-redirect-test-key"
    );
    assert_eq!(original["x-user-id"], "test-user");
    log.record("configured origin received the expected synthetic credentials");

    // A second attempt proves that the first redirect was processed and the
    // subscription returned to its configured endpoint. Bound every wait.
    tokio::select! {
        leaked = leaked_rx.recv() => {
            log.record(format!("redirect destination received headers: {leaked:?}"));
            panic!("subscription contacted the redirect destination with server credentials");
        }
        retry = tokio::time::timeout(Duration::from_secs(5), source_rx.recv()) => {
            assert!(retry.expect("subscription retries its configured origin").is_some());
        }
    }
    assert!(
        leaked_rx.try_recv().is_err(),
        "no headers or request may reach the redirect destination"
    );
    log.record("redirect rejected; retry remained on the configured origin");
}

/// A bearer header is one scheme word (`Bearer`, in any case), one space and
/// the credential. A credential after more than one scheme word or after two
/// spaces is refused `401` by the tenant layer (single-user and multi-tenant)
/// and by the authentication middleware, and the protected handler never
/// runs; an ordinary credential after `Bearer ` or `bearer ` is admitted (the
/// controls).
///
/// Mutation: let any one of the three readers strip every leading `Bearer `
/// and its refused rows are admitted (red).
#[tokio::test]
async fn a_bearer_credential_follows_exactly_one_scheme_word() {
    let mut log = TestLog::new("bearer-one-scheme-word");
    let secret = "one-scheme-word-test-secret";
    let auth = AuthConfig {
        jwt_secret: Some(secret.to_string()),
        ..AuthConfig::default()
    };
    let config = ah_rest_server::config::ServerConfig {
        jwt_secret: Some(secret.to_string()),
        ..ah_rest_server::config::ServerConfig::default()
    };
    let manager = ah_rest_server::manager_consent::mint_manager_jwt_with(
        &config,
        "owner",
        &ah_local_db::TenantContext::default(),
        "sess-manager",
        Duration::from_secs(300),
    )
    .expect("mint a Manager credential");
    let ordinary = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &ah_rest_server::auth::Claims {
            sub: "owner".to_string(),
            exp: usize::try_from(chrono::Utc::now().timestamp() + 300).unwrap_or(0),
            iss: None,
            aud: None,
            org_id: Some("11111111-1111-4111-8111-111111111111".to_string()),
            project_id: None,
            roles: vec!["owner".to_string()],
            active_team_id: None,
        },
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("encode an ordinary token");
    let multi_tenant = |auth: AuthConfig| {
        let hits = Arc::new(AtomicUsize::new(0));
        let handler_hits = hits.clone();
        let app = Router::new()
            .route(
                "/api/v1/tasks",
                get(move || {
                    handler_hits.fetch_add(1, Ordering::SeqCst);
                    async { "protected-task-id protected-task-payload" }
                }),
            )
            .layer(middleware::from_fn_with_state(
                create_tenant_layer(TenantMiddlewareConfig {
                    deployment_mode: ah_rest_server::config::DeploymentMode::MultiTenant,
                    auth_config: auth,
                    ..Default::default()
                }),
                tenant_middleware,
            ));
        (app, hits)
    };
    for layer in [
        "single-user tenant layer",
        "multi-tenant tenant layer",
        "auth middleware",
    ] {
        // The lower-case control is last: a mutant that reads one spelling
        // only fails on a refused row first.
        for (token, scheme, admitted) in [
            (&ordinary, "Bearer ", true),
            (&ordinary, "Bearer  ", false),
            (&ordinary, "Bearer Bearer ", false),
            (&manager, "Bearer Bearer ", false),
            (&manager, "Bearer Bearer Bearer ", false),
            (&ordinary, "bearer ", true),
        ] {
            let what = format!("a credential after {scheme:?}");
            let authorization = format!("{scheme}{token}");
            let (app, hits) = match layer {
                "single-user tenant layer" => protected_router(auth.clone(), true),
                "multi-tenant tenant layer" => multi_tenant(auth.clone()),
                _ => protected_router(auth.clone(), false),
            };
            let request = Request::builder()
                .uri("/api/v1/tasks")
                .header("Authorization", &authorization)
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            log.record(format!("{layer}: {what}: status={status} body={body:?}"));
            if admitted {
                assert_ne!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "vacuity: {layer} refuses {what}: {body:?}"
                );
            } else {
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{layer} admitted {what}: {body:?}"
                );
                assert_eq!(
                    hits.load(Ordering::SeqCst),
                    0,
                    "{layer}: the handler ran for {what}"
                );
            }
        }
    }
}
