// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The test log's path is printed when a test fails (AGENTS.md, test logs).
#![allow(clippy::disallowed_methods)]

//! Daemons on separate machines spend through the organization's server
//! ledger (`specs/Browser-Automation/Browser-Command.md` § "Solving a
//! captcha", "The organization's server ledger"; milestone AQ13).
//!
//! # What is real
//!
//! The hub is a real `ah-rest-server` on loopback with a database of its own
//! and per-user API keys. Each daemon is a real `ah-rest-server` with a
//! database of its own and its real connection to the hub: a
//! `ServerConnectionPool` over a `[servers.hub]` entry with that user's key,
//! and the `UpstreamBroker` the daemon installs, naming the daemon's device.
//! A browser helper's call to its daemon is made as `ah browser
//! internal-run` makes it (registered with the daemon, attested with that
//! registration's key). Each daemon's session is mirrored on the hub through
//! the hub's own `PUT /api/v1/sessions/{id}/direct`, with that daemon's key
//! and device id, as the daemon's session mirror registers it. The
//! organization's configuration is a fragment of each server's own
//! organization layer.
//!
//! # What is not
//!
//! The person's grant of the captcha capability is the grant record a
//! person's `POST /capability-grants` writes. No captcha provider is called:
//! these tests stop at the ledger.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CaptchaLedgerStore, ConfigFragmentsStore, FragmentScope, NewConfigFragment, TenantContext,
};
use ah_rest_api_contract::{
    Capability, CapabilityGrantDocument, CapabilityLimits, CreateTaskRequest, GrantSpec,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::captcha_ledger::{
    HELPER_ID_HEADER, HELPER_MAC_HEADER, RESERVATIONS_PATH, ReservationAnswer, ledger_month,
    request_message, resolve_ledger_server_reporting,
};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use ah_server::upstream::UpstreamBroker;
use serde_json::{Value, json};

const SITE: &str = "captcha.example.invalid";
const PROVIDER: &str = "fixture-solver";
const MAX_COST: u64 = 100;

fn org_id() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

/// A log file per test; its path is printed on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-captcha-ledger-hub-{name}-{}.log",
            uuid::Uuid::new_v4().simple()
        ));
        let file = std::fs::File::create(&path).expect("the test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl std::fmt::Display) {
        let _ = writeln!(self.file, "{line}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("test log: {}", self.path.display());
        }
    }
}

/// A real server on loopback, serving until the test ends.
struct Running {
    base: String,
    state: AppState,
}

async fn start_server(config: ServerConfig) -> Running {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let mut config = config;
    config.bind_addr = listener.local_addr().expect("addr");
    let state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("deps")
        .into_state();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind_with_listener(listener).await.expect("bind server");
    let base = format!("http://{}", bound.local_addr());
    tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !http
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not start"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Running { base, state }
}

/// The network between the daemons and the hub: a loopback TCP relay to
/// the hub. Stopping it closes every connection it carries and refuses new
/// ones, as an outage would; stopping the hub's server alone would leave the
/// connections the daemons' pools keep alive answering.
struct Relay {
    base: String,
    tasks: Arc<std::sync::Mutex<tokio::task::JoinSet<()>>>,
    accept: tokio::task::JoinHandle<()>,
}

impl Relay {
    async fn start(target: &str) -> Self {
        let target = target.trim_start_matches("http://").to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let tasks: Arc<std::sync::Mutex<tokio::task::JoinSet<()>>> = Arc::default();
        let carried = Arc::clone(&tasks);
        let accept = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                let target = target.clone();
                carried.lock().expect("relay tasks").spawn(async move {
                    if let Ok(mut outbound) = tokio::net::TcpStream::connect(&target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
            }
        });
        Self {
            base,
            tasks,
            accept,
        }
    }

    fn stop(&self) {
        self.accept.abort();
        self.tasks.lock().expect("relay tasks").abort_all();
    }
}

/// `document` as the organization's layer of `state`'s database.
async fn organization_layer(state: &AppState, document: Value) {
    ConfigFragmentsStore::new(state.db.pool())
        .upsert_fragment(
            &org_id(),
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "organization".to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("the organization's layer");
}

/// The hub: the organization's ledger, its provider and caps, and a key for
/// each user.
async fn start_hub(dir: &Path, caps: Value) -> Running {
    let keys: HashMap<String, String> = [
        ("key-user-a".to_string(), "user-a".to_string()),
        ("key-user-b".to_string(), "user-b".to_string()),
    ]
    .into_iter()
    .collect();
    let hub = start_server(ServerConfig {
        database_path: dir.join("hub.sqlite").to_string_lossy().to_string(),
        // A single-owner hub with a key for each user; the daemons exchange
        // their key for a session, which needs the session secret.
        api_key: Some(format!("owner-{}", uuid::Uuid::new_v4().simple())),
        api_keys: Some(keys),
        jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: ah_rest_server::config::DeploymentMode::SingleUser,
        ..ServerConfig::default()
    })
    .await;
    let mut section = json!({
        "provider": PROVIDER,
        "adapter": "http",
        "url": "http://127.0.0.1:9/solve",
        "currency": "USD",
        "max-cost-per-solve-minor": MAX_COST,
    });
    for (key, value) in caps.as_object().expect("caps") {
        section[key] = value.clone();
    }
    organization_layer(&hub.state, json!({ "captcha-solver": section })).await;
    hub
}

/// One machine's daemon: its own database, its connection to the hub with
/// `key`, its device id.
struct Daemon {
    running: Running,
    pool: ServerConnectionPool,
    device: String,
    key: String,
    hub_base: String,
    http: reqwest::Client,
}

impl Daemon {
    async fn start(
        dir: &Path,
        name: &str,
        hub: &Running,
        key: &str,
        user_toml: Option<&str>,
    ) -> Self {
        Self::start_via(dir, name, &hub.base, key, user_toml).await
    }

    /// [`Self::start`], reaching the hub at `hub_base`.
    async fn start_via(
        dir: &Path,
        name: &str,
        hub_base: &str,
        key: &str,
        user_toml: Option<&str>,
    ) -> Self {
        let user_config = user_toml.map(|toml| {
            let path = dir.join(format!("{name}-user.toml"));
            std::fs::write(&path, toml).expect("the user's configuration");
            path
        });
        let pool = ServerConnectionPool::new(
            ServerPoolConfig {
                probe_interval: Duration::from_millis(200),
                stability_window: Duration::from_millis(100),
                // The hub serves its fleet token stream only to its owner,
                // and these daemons authenticate as their users: on a path
                // the hub does not serve (404), the pool keeps the hub by its
                // health probes alone, as it does for any server without the
                // stream. The ledger calls are ordinary requests either way.
                stream_path: "/api/v1/captcha-ledger-test-no-stream".to_string(),
                ..ServerPoolConfig::default()
            },
            Arc::new(CatalogOnlyResolver),
        );
        let catalog: BTreeMap<String, ServerEntry> = [(
            "hub".to_string(),
            ServerEntry {
                fallback_urls: Vec::new(),
                url: hub_base.to_string(),
                auth_mode: ServerAuthMode::ApiKey,
                api_key: Some(key.to_string()),
                api_key_file: None,
                user_id: None,
                enabled: true,
                ca_cert_file: None,
            },
        )]
        .into_iter()
        .collect();
        pool.reconcile(&catalog);
        let device = format!("device-{name}");
        let config = ServerConfig {
            database_path: dir.join(format!("{name}.sqlite")).to_string_lossy().to_string(),
            user_config_path: user_config,
            ..ServerConfig::default()
        };
        config.fleet_upstream.install(Arc::new(
            UpstreamBroker::start(pool.clone()).with_device_id(device.clone()),
        ));
        let running = start_server(config).await;
        // The organization's layer of this daemon names the hub's ledger.
        organization_layer(
            &running.state,
            json!({ "captcha-solver": { "ledger-server": "hub" } }),
        )
        .await;
        let daemon = Self {
            running,
            pool,
            device,
            key: key.to_string(),
            hub_base: hub_base.to_string(),
            http: reqwest::Client::new(),
        };
        daemon.wait_connected().await;
        daemon
    }

    async fn wait_connected(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while self.pool.client("hub").is_none() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the daemon did not reach the hub: {:?}",
                self.pool.status_of("hub")
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A session of this daemon holding the captcha capability, mirrored on
    /// the hub from `mirror_device` (this daemon's own device normally).
    async fn session(&self, mirror_device: Option<&str>) -> String {
        let state = &self.running.state;
        let tenant = TenantContext::default();
        let task = format!("task-{}", uuid::Uuid::new_v4().simple());
        ah_local_db::TaskStore::new(state.db.pool(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(task.clone())),
                prompt: "acquire servers".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("the task");
        let store = &state.session_store;
        let seed = store.create_session(&task_request()).await.expect("create session");
        let mut internal = store.get_session(&seed[0]).await.unwrap().expect("seed session");
        internal.session.id = format!("ses-{}", uuid::Uuid::new_v4().simple());
        let session = internal.session.id.clone();
        store
            .insert_session(internal, Some(task), None)
            .await
            .expect("insert the session");
        let document = CapabilityGrantDocument {
            spec: GrantSpec {
                capability: Capability::SolveCaptcha,
                limits: CapabilityLimits {
                    sites: vec![SITE.to_string()],
                    ..CapabilityLimits::default()
                },
                cancel_window_seconds: Some(0),
                expires_at: None,
                duration_seconds: None,
                deny: false,
            },
            granted_by: "fixture-person".to_string(),
            source: None,
            uses: Vec::new(),
            audit: Vec::new(),
        };
        ah_local_db::LoginRequestStore::new(state.db.as_ref(), &tenant)
            .create_approval(&ah_local_db::CreateApprovalRequestParams {
                kind: ah_local_db::RequestKind::CapabilityGrant,
                task_id: None,
                session_id: Some(session.clone()),
                owner: Some("fixture-person".to_string()),
                approval: serde_json::to_value(&document).expect("grant"),
                expires_at: None,
            })
            .await
            .expect("the grant");
        if let Some(device) = mirror_device {
            self.mirror(&session, device).await;
        }
        session
    }

    /// Register `session`'s mirror on the hub from `device`, with this
    /// daemon's key, as the daemon's session mirror does.
    async fn mirror(&self, session: &str, device: &str) {
        let response = self
            .http
            .put(format!(
                "{}/api/v1/sessions/{session}/direct",
                self.hub_base
            ))
            .header("Authorization", format!("ApiKey {}", self.key))
            .header("x-ah-device-id", device)
            .json(&json!({ "status": "running" }))
            .send()
            .await
            .expect("the hub answers");
        assert!(
            response.status().is_success(),
            "mirror: {}",
            response.status()
        );
    }

    /// A helper of `session` reserves a solve, as `ah browser internal-run`.
    async fn reserve(&self, session: &str) -> ReservationAnswer {
        let registration = self.running.state.handoff_hosts.register_helper(&org_id(), session);
        let key = hex::decode(registration.key_hex.as_str()).expect("key");
        let body = serde_json::to_vec(&json!({
            "site": SITE, "attemptId": format!("captcha-{}", uuid::Uuid::new_v4())
        }))
        .expect("body");
        let mac = ah_notification_routing::session_handoff::host_attestation(
            &key,
            &org_id(),
            session,
            &request_message(RESERVATIONS_PATH, &body),
        );
        let response = self
            .http
            .post(format!("{}{RESERVATIONS_PATH}", self.running.base))
            .header(HELPER_ID_HEADER, &registration.id)
            .header(HELPER_MAC_HEADER, mac)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .expect("the daemon answers");
        assert!(
            response.status().is_success(),
            "reserve: {}",
            response.status()
        );
        response.json().await.expect("the answer")
    }
}

async fn spend(state: &AppState, user: Option<&str>) -> ah_local_db::CaptchaSpend {
    CaptchaLedgerStore::new(state.db.pool())
        .spend(
            &org_id(),
            PROVIDER,
            "USD",
            &ledger_month(chrono::Utc::now()),
            user,
        )
        .await
        .expect("the ledger")
}

fn reason(answer: &ReservationAnswer) -> Option<&str> {
    match answer {
        ReservationAnswer::Refused { reason, .. } => Some(reason),
        ReservationAnswer::Reserved { .. } => None,
    }
}

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "initial".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// Two daemons, each with its own database, of two users of one
/// organization, reserve at once through the hub. The organization allows
/// 1000 a month and each member 600; a solve reserves 100. Exactly 10 are
/// reserved whatever the order; the hub's sums pass neither cap and are
/// counted under each mirror's user; the daemons' own ledgers stay empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn captcha_daemons_on_separate_machines_share_the_organization_cap() {
    let mut log = TestLog::new("share-the-cap");
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = start_hub(
        dir.path(),
        json!({ "monthly-cap-minor": 1000, "monthly-cap-per-user-minor": 600 }),
    )
    .await;
    let a = Arc::new(Daemon::start(dir.path(), "a", &hub, "key-user-a", None).await);
    let b = Arc::new(Daemon::start(dir.path(), "b", &hub, "key-user-b", None).await);
    let session_a = a.session(Some(&a.device)).await;
    let session_b = b.session(Some(&b.device)).await;

    let mut tasks = Vec::new();
    for index in 0..24 {
        let (daemon, session) = if index % 2 == 0 {
            (a.clone(), session_a.clone())
        } else {
            (b.clone(), session_b.clone())
        };
        tasks.push(tokio::spawn(async move { daemon.reserve(&session).await }));
    }
    let mut reserved = 0;
    for task in tasks {
        let answer = task.await.expect("task");
        log.record(format_args!("{answer:?}"));
        match reason(&answer) {
            None => reserved += 1,
            Some(refused) => assert_eq!(refused, "cap_reached", "{answer:?}"),
        }
    }
    let organization = spend(&hub.state, None).await;
    let user_a = spend(&hub.state, Some("user-a")).await;
    let user_b = spend(&hub.state, Some("user-b")).await;
    log.record(format_args!("hub: {organization:?} {user_a:?} {user_b:?}"));
    assert_eq!(
        reserved, 10,
        "exactly the organization's cap, whatever the order"
    );
    assert_eq!(organization.spent_minor, 1000);
    assert!(user_a.spent_minor <= 600 && user_b.spent_minor <= 600);
    assert_eq!(
        organization.spent_minor,
        user_a.spent_minor + user_b.spent_minor
    );
    for daemon in [&a, &b] {
        assert_eq!(
            spend(&daemon.running.state, None).await.attempts,
            0,
            "nothing is reserved in a daemon's own ledger"
        );
    }
}

/// With the hub stopped, both daemons refuse `cap_unavailable`, and nothing
/// is reserved in their own ledgers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn captcha_forwarded_reservation_refuses_when_the_ledger_server_is_unreachable() {
    let mut log = TestLog::new("hub-stopped");
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = start_hub(dir.path(), json!({ "monthly-cap-minor": 1000 })).await;
    let relay = Relay::start(&hub.base).await;
    let a = Daemon::start_via(dir.path(), "a", &relay.base, "key-user-a", None).await;
    let b = Daemon::start_via(dir.path(), "b", &relay.base, "key-user-b", None).await;
    let session_a = a.session(Some(&a.device)).await;
    let session_b = b.session(Some(&b.device)).await;
    // Reachable, a reservation goes through; then the hub is cut off.
    assert!(matches!(
        a.reserve(&session_a).await,
        ReservationAnswer::Reserved { .. }
    ));
    relay.stop();
    for (daemon, session) in [(&a, &session_a), (&b, &session_b)] {
        let answer = daemon.reserve(session).await;
        log.record(format_args!("{answer:?}"));
        assert_eq!(reason(&answer), Some("cap_unavailable"), "{answer:?}");
        assert_eq!(spend(&daemon.running.state, None).await.attempts, 0);
    }
    assert_eq!(
        spend(&hub.state, None).await.attempts,
        1,
        "only the reachable one"
    );
}

/// A daemon cannot reserve on the hub for a session the hub mirrors from
/// another device, nor for one it does not mirror: both are refused, and
/// the hub's ledger records nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn captcha_ledger_server_refuses_a_session_another_device_mirrors() {
    let mut log = TestLog::new("other-device");
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = start_hub(dir.path(), json!({ "monthly-cap-minor": 1000 })).await;
    let a = Daemon::start(dir.path(), "a", &hub, "key-user-a", None).await;
    let b = Daemon::start(dir.path(), "b", &hub, "key-user-b", None).await;
    // b's session, mirrored as if a's device had registered it.
    let misattributed = b.session(Some(&a.device)).await;
    let unmirrored = b.session(None).await;
    for session in [&misattributed, &unmirrored] {
        let answer = b.reserve(session).await;
        log.record(format_args!("{answer:?}"));
        assert_eq!(reason(&answer), Some("cap_unavailable"), "{answer:?}");
    }
    assert_eq!(spend(&hub.state, None).await.attempts, 0);
}

/// The organization's layer names the hub. A user layer that names another
/// server, or names none, does not take the daemon off it: reservations
/// still go to the hub, and the user's value is reported as ignored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn captcha_ledger_server_named_by_the_organization_cannot_be_overridden_by_a_user() {
    let mut log = TestLog::new("organization-pins");
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = start_hub(dir.path(), json!({ "monthly-cap-minor": 1000 })).await;
    let elsewhere = Daemon::start(
        dir.path(),
        "a",
        &hub,
        "key-user-a",
        Some("[captcha-solver]\nledger-server = \"elsewhere\"\n"),
    )
    .await;
    let silent = Daemon::start(
        dir.path(),
        "b",
        &hub,
        "key-user-b",
        Some("[captcha-solver]\nmonthly-cap-minor = 500\n"),
    )
    .await;
    let (server, ignored) = resolve_ledger_server_reporting(&elsewhere.running.state, &org_id())
        .await
        .expect("the ledger server");
    log.record(format_args!("{server:?} {ignored:?}"));
    assert_eq!(server.as_deref(), Some("hub"));
    assert!(
        ignored.iter().any(|m| m.contains("\"elsewhere\" in the user layer is ignored")),
        "{ignored:?}"
    );
    for daemon in [&elsewhere, &silent] {
        let session = daemon.session(Some(&daemon.device)).await;
        let answer = daemon.reserve(&session).await;
        log.record(format_args!("{answer:?}"));
        assert!(
            matches!(answer, ReservationAnswer::Reserved { .. }),
            "{answer:?}"
        );
        assert_eq!(spend(&daemon.running.state, None).await.attempts, 0);
    }
    assert_eq!(spend(&hub.state, None).await.attempts, 2);
}
