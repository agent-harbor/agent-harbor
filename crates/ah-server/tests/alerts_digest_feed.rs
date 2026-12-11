// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An `AlertsDigest` published from outside the substrate reaches the session
//! holding its responsibility as **one standing entry** in that session's
//! queue, and never a person (`specs/Agent-Notification-Channel.md`
//! ANC-AREQ3 and § "4. Duties the operator assigned to a responsibility";
//! `specs/Notification-Routing.md` § Publish from outside the substrate, "How
//! it reaches the session" and "When nobody reads it").
//!
//! Each test runs a real hub (the REST server in this process, over its own
//! SQLite file) and a real daemon upstream (`DirectUpstream`) for the machine
//! `m4`, which registers the machine's sessions with the hub and holds the
//! reverse stream the hub reaches it by. The daemon's sessions are a fixed
//! [`LocalSessions`] whose queue writes go through the production
//! [`standing_digest_answer`] into the daemon's own notification store, the
//! file the session's readers (`ah agent notifications`, the hooks, the proxy note)
//! drain; no monitor is attached in any test. A producer outside every session
//! publishes with an operator-issued source token over HTTP, as the alert
//! digest timer does.
//!
//! Each test writes its tracing output to its own log file and prints the path
//! and size only on failure.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, NotificationEvent, NotificationStore,
    RESPONSIBILITY_DUTY_SOURCE, SupersessionKind, alerts_digest_kind, digest_correlation_id,
};
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, SessionEvent, SessionStatus,
};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, outbox_path, standing_digest_answer,
};
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use serde_json::{Value, json};

/// The machine whose daemon holds the sessions.
const DEVICE: &str = "device-m4";
/// The responsibility's holder, `m4:main-manager`.
const HOLDER: &str = "s-main-manager";
/// Another session of the same machine, holding no responsibility.
const OTHER: &str = "s-other-agent";
/// The responsibility the operator bound, and its reference.
const LABEL: &str = "main-manager";
const REFERENCE: &str = "responsibility:main-manager";
/// The source token the producer publishes with.
const TOKEN: &str = "alert-digest";

fn org() -> String {
    ah_local_db::TenantContext::default().org_id().as_str().to_string()
}

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-alerts-digest-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            _guard: guard,
        }
    }

    fn line(&self, text: &str) {
        tracing::info!(target: "test", "{text}");
    }

    fn hint(&self) -> String {
        format!("test log: {}", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The daemon's sessions: each always running on `m4` under its name, and a
/// standing digest written into the daemon's own notification store.
struct Holders {
    names: Vec<(String, String)>,
    store: Arc<NotificationStore>,
}

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for Holders {
    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration> {
        let name = self.names.iter().find(|(id, _)| id == session_id)?.1.clone();
        Some(registration(&name))
    }
    async fn diff(&self, _session_id: &str) -> DaemonDiffAnswer {
        not_found()
    }
    async fn logs(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn files(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_metadata(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_content(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_diff(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        Err("no terminal".to_string())
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
    async fn standing_digest(
        &self,
        session_id: &str,
        digest: &ah_notification_routing::StandingDigest,
    ) -> DaemonDiffAnswer {
        standing_digest_answer(&self.store, session_id, digest).await
    }
}

fn registration(name: &str) -> DirectSessionRegistration {
    DirectSessionRegistration {
        agent: Some("claude".to_string()),
        host: Some("m4".to_string()),
        name: Some(name.to_string()),
        ..DirectSessionRegistration::bare(SessionStatus::Running)
    }
}

fn write_events(recordings: &Path, session_id: &str) {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    for i in 0..2u32 {
        let event = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("line {i}"),
            None,
            1_700_000_000_000 + u64::from(i),
        );
        registry.write_event(session_id, &event, i).expect("write an event");
    }
    registry.flush_session(session_id);
}

fn pool_for(url: &str) -> ServerConnectionPool {
    let config = ServerPoolConfig {
        probe_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    };
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let mut catalog = std::collections::BTreeMap::new();
    catalog.insert(
        "hub".to_string(),
        ah_config_types::server::ServerEntry {
            fallback_urls: Vec::new(),
            url: url.to_string(),
            auth_mode: ah_config_types::server::ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        },
    );
    pool.reconcile(&catalog);
    pool
}

fn fast_config() -> DirectUpstreamConfig {
    DirectUpstreamConfig {
        poll_interval: Duration::from_millis(50),
        max_backoff: Duration::from_millis(200),
        ..DirectUpstreamConfig::default()
    }
}

/// Poll `probe` every 50 ms until it yields a value or `timeout` passes.
async fn eventually<T, F, Fut>(timeout: Duration, mut probe: F) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(value) = probe().await {
            return Some(value);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A real hub over its own database.
struct Hub {
    url: String,
    client: reqwest::Client,
    store: Arc<NotificationStore>,
    channels: Arc<ah_rest_server::daemon_channel::DaemonChannels>,
    operator_token: String,
    task: tokio::task::JoinHandle<()>,
    background: Vec<tokio::task::AbortHandle>,
}

impl Hub {
    async fn start(dir: &Path) -> Self {
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: dir.join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.join("recordings")),
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..ah_rest_server::config::AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        };
        let (state, background) =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("the hub's state")
                .into_state_with_abort_handles();
        let store = state.notification_routes.clone().expect("the notification store is wired");
        let channels = state.daemon_channels.clone();
        let operator_token = state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
        let bound = Box::pin(ah_rest_server::Server::with_state(config, state))
            .await
            .expect("the hub")
            .bind()
            .await
            .expect("bind the hub");
        let url = format!("http://{}", bound.local_addr());
        let task = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            url,
            client: reqwest::Client::new(),
            store,
            channels,
            operator_token,
            task,
            background,
        }
    }

    async fn send(&self, log: &TestLog, request: reqwest::RequestBuilder) -> (u16, Value) {
        let response = request.send().await.expect("the hub answers");
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        log.line(&format!("  -> {status} {text}"));
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn get(&self, log: &TestLog, path: &str) -> (u16, Value) {
        log.line(&format!("GET {path}"));
        self.send(log, self.client.get(format!("{}{path}", self.url))).await
    }

    async fn post(&self, log: &TestLog, path: &str, body: Value) -> (u16, Value) {
        log.line(&format!("POST {path} {body}"));
        self.send(
            log,
            self.client.post(format!("{}{path}", self.url)).json(&body),
        )
        .await
    }

    /// Register `session_id` as `m4`'s daemon does, under `name`.
    async fn register(&self, log: &TestLog, session_id: &str, name: &str) {
        let path = format!("/api/v1/sessions/{session_id}/direct");
        log.line(&format!("PUT {path} {name}"));
        let request = self
            .client
            .put(format!("{}{path}", self.url))
            .header(ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER, DEVICE)
            .json(&registration(name));
        let (status, body) = self.send(log, request).await;
        assert!(
            (200..300).contains(&status),
            "register {session_id}: {status} {body}; {}",
            log.hint()
        );
    }

    async fn bind(&self, log: &TestLog, label: &str, handle: &str) {
        let path = format!("/api/v1/responsibilities/{label}");
        log.line(&format!("PUT {path} {handle}"));
        let request = self
            .client
            .put(format!("{}{path}", self.url))
            .json(&json!({ "handle": handle }));
        let (status, body) = self.send(log, request).await;
        assert_eq!(status, 200, "bind {label}: {body}; {}", log.hint());
    }

    async fn unbind(&self, log: &TestLog, label: &str) {
        let path = format!("/api/v1/responsibilities/{label}");
        log.line(&format!("DELETE {path}"));
        let request = self.client.delete(format!("{}{path}", self.url));
        let (status, body) = self.send(log, request).await;
        assert_eq!(status, 204, "unbind {label}: {body}; {}", log.hint());
    }

    /// Issue a source token for `AlertsDigest` to `reference`; its secret.
    async fn issue(&self, log: &TestLog, name: &str, reference: &str) -> String {
        let path = "/api/v1/notification-source-tokens";
        let body = json!({ "name": name, "kinds": ["AlertsDigest"], "recipients": [reference] });
        log.line(&format!("POST {path} {body} (operator)"));
        let request = self
            .client
            .post(format!("{}{path}", self.url))
            .header(
                "authorization",
                format!("AhUiToken {}", self.operator_token),
            )
            .json(&body);
        let (status, created) = self.send(log, request).await;
        assert_eq!(status, 201, "issue {name}: {created}; {}", log.hint());
        created["secret"].as_str().expect("the secret is shown once").to_string()
    }

    /// Publish a digest to `reference` with `secret` under `key`; its id.
    async fn publish(&self, log: &TestLog, secret: &str, reference: &str, key: &str) -> String {
        self.publish_with(log, secret, reference, key, None).await
    }

    /// Publish a digest to [`REFERENCE`] that expires at `expires_at`; its id.
    async fn publish_expiring(
        &self,
        log: &TestLog,
        secret: &str,
        key: &str,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> String {
        self.publish_with(log, secret, REFERENCE, key, Some(expires_at)).await
    }

    async fn publish_with(
        &self,
        log: &TestLog,
        secret: &str,
        reference: &str,
        key: &str,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> String {
        let mut body = json!({
            "recipient": { "kind": "session", "id": { "reference": reference } },
            "kind": "AlertsDigest",
            "urgency": "High",
            // What the body claims as its source is never kept: the hub
            // stores the token's name.
            "source": { "kind": "infrastructure", "component": "claimed-by-the-body" },
            "idempotency_key": key,
            "payload": {
                "title": "2 new actionable alerts",
                "body": "disk 91% on m4\nbackup failed on nas",
                "body_format": "text",
            },
        });
        if let Some(at) = expires_at {
            body["expires_at"] = json!(at.to_rfc3339());
        }
        log.line(&format!("POST /api/v1/notifications {body} (token)"));
        let request = self
            .client
            .post(format!("{}/api/v1/notifications", self.url))
            .header(ah_notification_routing::SOURCE_TOKEN_HEADER, secret)
            .json(&body);
        let (status, created) = self.send(log, request).await;
        assert_eq!(status, 201, "publish {key}: {created}; {}", log.hint());
        created["id"].as_str().expect("the notification's id").to_string()
    }

    /// The notification's state and its deliveries.
    async fn notification(&self, log: &TestLog, id: &str) -> (String, Vec<Value>) {
        let (status, body) = self.get(log, &format!("/api/v1/notifications/{id}")).await;
        assert_eq!(status, 200, "GET {id}: {body}; {}", log.hint());
        (
            body["state"].as_str().unwrap_or_default().to_string(),
            body["deliveries"].as_array().cloned().unwrap_or_default(),
        )
    }

    /// Every delivery the hub's router made, to any sink.
    async fn deliveries(&self, log: &TestLog) -> i64 {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notification_deliveries")
            .fetch_one(self.store.pool())
            .await
            .expect("count deliveries");
        log.line(&format!("hub deliveries: {count}"));
        count
    }

    fn connected(&self) -> bool {
        self.channels.is_connected(&org(), DEVICE)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
        for handle in &self.background {
            handle.abort();
        }
    }
}

/// A hub, `m4`'s daemon holding [`HOLDER`] and [`OTHER`], the responsibility
/// bound to the holder's handle, and the producer's token.
struct Fleet {
    log: TestLog,
    hub: Hub,
    daemon_dir: tempfile::TempDir,
    daemon_store: Arc<NotificationStore>,
    pool: ServerConnectionPool,
    sessions: Arc<Holders>,
    upstream: Option<DirectUpstream>,
    secret: String,
    _hub_dir: tempfile::TempDir,
}

impl Fleet {
    async fn start(name: &str) -> Self {
        let log = TestLog::new(name);
        let hub_dir = tempfile::tempdir().unwrap();
        let daemon_dir = tempfile::tempdir().unwrap();
        let hub = Hub::start(hub_dir.path()).await;
        let daemon_store = Arc::new(
            NotificationStore::open_at_url(
                &daemon_dir.path().join("daemon.sqlite").to_string_lossy(),
            )
            .await
            .expect("the daemon's notification store"),
        );
        let recordings = daemon_dir.path().join("recordings");
        let sessions = Arc::new(Holders {
            names: vec![
                (HOLDER.to_string(), LABEL.to_string()),
                (OTHER.to_string(), "other-agent".to_string()),
            ],
            store: daemon_store.clone(),
        });
        for (session, name) in &sessions.names {
            write_events(&recordings, session);
            hub.register(&log, session, name).await;
        }
        let pool = pool_for(&hub.url);
        let mut fleet = Self {
            log,
            hub,
            daemon_dir,
            daemon_store,
            pool,
            sessions,
            upstream: None,
            secret: String::new(),
            _hub_dir: hub_dir,
        };
        fleet.start_daemon().await;
        for session in [HOLDER, OTHER] {
            fleet.upstream.as_ref().unwrap().session_started(session);
        }
        let recordings = fleet.recordings();
        let sent = eventually(Duration::from_secs(20), || {
            let recordings = recordings.clone();
            async move {
                [HOLDER, OTHER]
                    .iter()
                    .all(|session| outbox_path(&recordings, session, "hub").is_file())
                    .then_some(())
            }
        })
        .await;
        assert!(
            sent.is_some(),
            "premise: the daemon sends the hub both sessions; {}",
            fleet.log.hint()
        );
        fleet.hub.bind(&fleet.log, LABEL, "m4:main-manager").await;
        fleet.secret = fleet.hub.issue(&fleet.log, TOKEN, REFERENCE).await;
        fleet
    }

    fn recordings(&self) -> PathBuf {
        self.daemon_dir.path().join("recordings")
    }

    /// Start `m4`'s daemon upstream and wait for its reverse stream.
    async fn start_daemon(&mut self) {
        self.upstream = Some(DirectUpstream::start(
            self.pool.clone(),
            self.recordings(),
            DEVICE.to_string(),
            self.sessions.clone(),
            fast_config(),
        ));
        let hub = &self.hub;
        let connected = eventually(Duration::from_secs(20), || async {
            hub.connected().then_some(())
        })
        .await;
        assert!(
            connected.is_some(),
            "premise: the daemon's reverse stream is open; {}",
            self.log.hint()
        );
    }

    /// Stop `m4`'s daemon upstream and wait until the hub sees its reverse
    /// stream gone.
    async fn stop_daemon(&mut self) {
        if let Some(upstream) = self.upstream.take() {
            upstream.shutdown();
        }
        let hub = &self.hub;
        let gone = eventually(Duration::from_secs(40), || async {
            (!hub.connected()).then_some(())
        })
        .await;
        assert!(
            gone.is_some(),
            "premise: the hub sees the daemon gone; {}",
            self.log.hint()
        );
    }

    async fn publish(&self, key: &str) -> String {
        self.hub.publish(&self.log, &self.secret, REFERENCE, key).await
    }

    /// Every event a reader of `session`'s queue on the daemon is handed.
    async fn events(&self, session: &str) -> Vec<NotificationEvent> {
        daemon_events(&self.daemon_store, session).await
    }

    /// The responsibility's standing entry in `session`'s queue on the daemon.
    async fn standing(&self, session: &str) -> Option<NotificationEvent> {
        AgentEventQueue::new(self.daemon_store.pool().clone(), AdmissionAllowlist::new())
            .find_live_correlated(
                &org(),
                session,
                &alerts_digest_kind(),
                &digest_correlation_id(LABEL),
            )
            .await
            .expect("read the standing entry")
    }

    /// Wait for the holder's standing entry to point at `id`.
    async fn standing_for(&self, id: &str, what: &str) -> NotificationEvent {
        let follow_up = format!("ah notify show {id}");
        let found = eventually(Duration::from_secs(30), || {
            let follow_up = follow_up.clone();
            async move {
                self.standing(HOLDER)
                    .await
                    .filter(|entry| entry.follow_up.as_deref() == Some(follow_up.as_str()))
            }
        })
        .await;
        let events = self.events(HOLDER).await;
        found.unwrap_or_else(|| panic!("{what}: holder's queue {events:#?}; {}", self.log.hint()))
    }

    /// Wait for `session`'s standing entry to read `summary`.
    async fn standing_reads(&self, session: &str, summary: &str, what: &str) -> NotificationEvent {
        self.standing_reads_within(session, summary, Duration::from_secs(30), what)
            .await
    }

    async fn standing_reads_within(
        &self,
        session: &str,
        summary: &str,
        timeout: Duration,
        what: &str,
    ) -> NotificationEvent {
        let found = eventually(timeout, || async move {
            self.standing(session).await.filter(|entry| entry.summary == summary)
        })
        .await;
        let events = self.events(session).await;
        found
            .unwrap_or_else(|| panic!("{what}: {session}'s queue {events:#?}; {}", self.log.hint()))
    }

    /// Wait until no entry stands in `session`'s queue, its last line a
    /// retraction.
    async fn retracted(&self, session: &str, what: &str) {
        let gone = eventually(Duration::from_secs(30), || async move {
            self.standing(session).await.is_none().then_some(())
        })
        .await;
        let events = self.events(session).await;
        assert!(
            gone.is_some(),
            "{what}: {session}'s queue {events:#?}; {}",
            self.log.hint()
        );
        let last = events.last().expect("the retraction is a line");
        assert_eq!(
            last.supersession,
            Some(SupersessionKind::Retraction),
            "{what}: {events:#?}"
        );
    }

    fn stop(mut self) {
        if let Some(upstream) = self.upstream.take() {
            upstream.shutdown();
        }
        self.pool.shutdown();
    }
}

fn two_digests() -> String {
    "alert-digest: 2 unacknowledged digests for main-manager".to_string()
}

async fn daemon_events(store: &NotificationStore, session: &str) -> Vec<NotificationEvent> {
    AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new())
        .read_from(&org(), session, ah_notification_routing::NO_EVENT_SEEN)
        .await
        .expect("read the queue")
}

/// Notification-Routing.md § Publish from outside the substrate, "How it
/// reaches the session": the digest travels down the connection the holder's
/// daemon opened to the hub, and that daemon writes the one executor-side
/// copy into the holder's queue, a pointer composed by Agent Harbor. The hub
/// writes no copy of its own.
#[tokio::test(flavor = "current_thread")]
async fn nr_publish_reaches_the_holder_by_the_feed() {
    let fleet = Fleet::start("reaches-the-holder").await;
    let id = fleet.publish("digest-1").await;
    let entry = fleet.standing_for(&id, "the holder's daemon writes the entry").await;
    assert_eq!(entry.kind, alerts_digest_kind());
    assert_eq!(
        entry.summary,
        "alert-digest: 1 unacknowledged digest for main-manager",
        "{}",
        fleet.log.hint()
    );
    assert_eq!(
        entry.trust,
        ah_notification_routing::model::Trust::Substrate
    );
    assert_eq!(entry.source, RESPONSIBILITY_DUTY_SOURCE);
    let line = serde_json::to_string(&entry).unwrap();
    for payload in ["disk 91%", "backup failed", "actionable alerts"] {
        assert!(
            !line.contains(payload),
            "the payload never enters the queue: {line}"
        );
    }
    let hub_copy = daemon_events(&fleet.hub.store, HOLDER).await;
    assert!(
        hub_copy.is_empty(),
        "the hub writes no copy into a queue of its own; the daemon's is the one: {hub_copy:#?}; {}",
        fleet.log.hint()
    );
    fleet.stop();
}

/// Notification-Routing.md § Publish from outside the substrate, "When
/// nobody reads it": a digest is pending while its line is in the hub's feed
/// and not yet accepted by the holder's daemon (here, a daemon that is not
/// connected), reaches the holder's queue when that daemon reconnects, and
/// stays pending there with no monitor attached. No sink of the hub ever
/// delivers it.
#[tokio::test(flavor = "current_thread")]
async fn nr_publish_pending_without_a_monitor_and_never_pages() {
    let mut fleet = Fleet::start("pending-without-a-monitor").await;
    fleet.stop_daemon().await;
    let id = fleet.publish("digest-while-away").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fleet.events(HOLDER).await.is_empty(),
        "premise: nothing reaches a daemon that is not connected; {}",
        fleet.log.hint()
    );
    let (state, _) = fleet.hub.notification(&fleet.log, &id).await;
    assert_eq!(
        state,
        "pending",
        "pending while in the hub's feed; {}",
        fleet.log.hint()
    );

    fleet.start_daemon().await;
    let entry = fleet.standing_for(&id, "the daemon receives the line when it reconnects").await;
    assert_eq!(
        entry.summary,
        "alert-digest: 1 unacknowledged digest for main-manager"
    );

    let (state, deliveries) = fleet.hub.notification(&fleet.log, &id).await;
    assert_eq!(
        state,
        "pending",
        "pending in the holder's queue while no reader delivered it; {}",
        fleet.log.hint()
    );
    assert!(deliveries.is_empty(), "never paged: {deliveries:?}");
    assert_eq!(
        fleet.hub.deliveries(&fleet.log).await,
        0,
        "no sink delivers a digest"
    );
    fleet.stop();
}

/// ANC-AREQ3: "A digest is never delivered to a person." With no monitor
/// attached, the entry still reaches the session's queue, where its other
/// readers drain it, and no sink of the hub (the operator's channels, the
/// web inbox) receives the digest, before or after the daemon wrote it.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_digest_never_falls_through_to_a_person() {
    let fleet = Fleet::start("never-a-person").await;
    let first = fleet.publish("digest-1").await;
    let second = fleet.publish("digest-2").await;
    for id in [&first, &second] {
        let (state, deliveries) = fleet.hub.notification(&fleet.log, id).await;
        assert!(
            deliveries.is_empty(),
            "no sink receives a digest: {deliveries:?}; {}",
            fleet.log.hint()
        );
        assert_eq!(state, "pending", "nothing completed or failed it over");
    }
    assert_eq!(
        fleet.hub.deliveries(&fleet.log).await,
        0,
        "no person is paged; {}",
        fleet.log.hint()
    );

    // A reader that is not a monitor (a hook drains the same rows) finds it.
    fleet
        .standing_for(&second, "the entry reaches the session without a monitor")
        .await;
    for id in [&first, &second] {
        let (state, deliveries) = fleet.hub.notification(&fleet.log, id).await;
        assert!(deliveries.is_empty(), "{deliveries:?}");
        assert_eq!(
            state, "pending",
            "the daemon's write reports no delivery to a sink"
        );
    }
    assert_eq!(fleet.hub.deliveries(&fleet.log).await, 0);
    fleet.stop();
}

/// ANC-AREQ3: an `alerts.digest` addressed to `responsibility:<label>` is
/// admitted for the session holding the responsibility and for no other
/// recipient. Another session of the same daemon gets nothing, and the daemon
/// refuses a line for a session it never registered with that hub, though the
/// hub lists that session under the daemon's device.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_digest_reaches_only_the_responsibility_holder() {
    let fleet = Fleet::start("only-the-holder").await;
    // The hub lists a session under m4 that m4's daemon never sent it, and
    // a second responsibility is bound to it.
    let never_sent = "s-never-sent";
    fleet.hub.register(&fleet.log, never_sent, "never-sent").await;
    fleet.hub.bind(&fleet.log, "night-duty", "m4:never-sent").await;
    let night = fleet.hub.issue(&fleet.log, "night-digest", "responsibility:night-duty").await;
    fleet
        .hub
        .publish(&fleet.log, &night, "responsibility:night-duty", "night-1")
        .await;

    let id = fleet.publish("digest-1").await;
    fleet.standing_for(&id, "the holder receives the entry").await;
    // Not vacuous: the hub did send the line for the session m4 never sent
    // it, and m4's daemon answered it.
    let path = fleet.log.path.clone();
    let answered = eventually(Duration::from_secs(30), || {
        let path = path.clone();
        async move {
            std::fs::read_to_string(&path)
                .ok()
                .filter(|log| {
                    log.lines().any(|line| {
                        line.contains("standing_digest_")
                            && line.contains("night-duty")
                            && line.contains("s-never-sent")
                    })
                })
                .map(|_| ())
        }
    })
    .await;
    assert!(
        answered.is_some(),
        "premise: the hub sent the line for the session m4 never sent it; {}",
        fleet.log.hint()
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let refused = fleet.events(never_sent).await;
    assert!(
        refused.is_empty(),
        "the daemon writes only into a session it registered with that hub: {refused:#?}; {}",
        fleet.log.hint()
    );
    let other = fleet.events(OTHER).await;
    assert!(other.is_empty(), "another session gets nothing: {other:#?}");
    let holder = fleet.events(HOLDER).await;
    assert_eq!(holder.len(), 1, "{holder:#?}");
    fleet.stop();
}

/// ANC-AREQ3: while any digest of a responsibility is unacknowledged, the
/// holder's queue has one standing entry, "N unacknowledged digests for
/// `<label>`"; a new digest replaces it with the updated count, so a reader
/// attaching late is handed one line, the latest.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_one_standing_entry_counts_unacknowledged_digests() {
    let fleet = Fleet::start("one-standing-entry").await;
    let first = fleet.publish("digest-1").await;
    let replaced = fleet.standing_for(&first, "the first digest's entry").await;
    let second = fleet.publish("digest-2").await;
    let entry = fleet.standing_for(&second, "the second digest replaces the entry").await;
    assert_eq!(
        entry.summary,
        "alert-digest: 2 unacknowledged digests for main-manager",
        "{}",
        fleet.log.hint()
    );
    assert_eq!(entry.supersedes, Some(replaced.id));
    assert_eq!(entry.supersession, Some(SupersessionKind::Replacement));
    let events = fleet.events(HOLDER).await;
    assert_eq!(
        events.len(),
        1,
        "a reader attaching late is handed one line: {events:#?}"
    );
    assert_eq!(events[0].id, entry.id);
    fleet.stop();
}

/// ANC-AREQ3: `ah notify show <id>` only reads (it prints every
/// unacknowledged digest of the responsibility, oldest first, and changes
/// nothing); `--ack` acknowledges them, and the standing entry is retracted.
/// Driven through the routes the CLI calls: `GET
/// /api/v1/notifications/{id}/correlated`, then `POST
/// /api/v1/notifications/{id}/acknowledge` for each.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_show_reads_and_ack_retracts() {
    let fleet = Fleet::start("show-and-ack").await;
    let first = fleet.publish("digest-1").await;
    let second = fleet.publish("digest-2").await;
    let entry = fleet.standing_for(&second, "the entry points at the newest digest").await;
    let before = fleet.events(HOLDER).await;

    let (status, shown) = fleet
        .hub
        .get(
            &fleet.log,
            &format!("/api/v1/notifications/{second}/correlated"),
        )
        .await;
    assert_eq!(status, 200, "{shown}");
    let ids: Vec<&str> = shown
        .as_array()
        .expect("a list")
        .iter()
        .filter_map(|notification| notification["id"].as_str())
        .collect();
    assert_eq!(ids, vec![first.as_str(), second.as_str()], "oldest first");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fleet.events(HOLDER).await, before, "show changes nothing");
    assert_eq!(fleet.standing(HOLDER).await.map(|e| e.id), Some(entry.id));

    for id in [&first, &second] {
        let (status, body) = fleet
            .hub
            .post(
                &fleet.log,
                &format!("/api/v1/notifications/{id}/acknowledge"),
                json!({}),
            )
            .await;
        assert_eq!(status, 204, "acknowledge {id}: {body}");
    }
    let retracted = eventually(Duration::from_secs(30), || async {
        fleet.standing(HOLDER).await.is_none().then_some(())
    })
    .await;
    let events = fleet.events(HOLDER).await;
    assert!(
        retracted.is_some(),
        "acknowledging the digests retracts the entry: {events:#?}; {}",
        fleet.log.hint()
    );
    let last = events.last().expect("the retraction is a line");
    assert_eq!(
        last.supersession,
        Some(SupersessionKind::Retraction),
        "{events:#?}"
    );
    fleet.stop();
}

/// ANC-AREQ3, "never a stale one": the entry stands in the queue of the
/// session holding the responsibility now. When the holder changes (here the
/// operator binds the label to another session's handle) the new holder is
/// sent the count without waiting for a new digest, and the former holder's
/// entry is retracted. A further digest counts on the new holder.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_a_new_holder_takes_the_entry_and_the_old_one_is_retracted() {
    let fleet = Fleet::start("new-holder").await;
    fleet.publish("digest-1").await;
    let second = fleet.publish("digest-2").await;
    let entry = fleet.standing_for(&second, "premise: the holder's entry").await;
    assert_eq!(entry.summary, two_digests(), "{}", fleet.log.hint());
    assert!(
        fleet.standing(OTHER).await.is_none(),
        "premise: the other session holds no entry"
    );

    fleet.hub.bind(&fleet.log, LABEL, "m4:other-agent").await;
    fleet
        .standing_reads(
            OTHER,
            &two_digests(),
            "the new holder is sent the count without a new digest",
        )
        .await;
    fleet.retracted(HOLDER, "the former holder's entry is retracted").await;

    let third = fleet.publish("digest-3").await;
    let entry = fleet
        .standing_reads(
            OTHER,
            "alert-digest: 3 unacknowledged digests for main-manager",
            "a further digest counts on the new holder",
        )
        .await;
    assert_eq!(
        entry.follow_up.as_deref(),
        Some(format!("ah notify show {third}").as_str())
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fleet.standing(HOLDER).await.is_none(),
        "nothing stands again in the former holder's queue: {:#?}; {}",
        fleet.events(HOLDER).await,
        fleet.log.hint()
    );
    fleet.stop();
}

/// ANC-AREQ3: the count changes with each digest leaving it, not only when
/// the last one does. `/respond` does not close a digest (it has no delivery
/// to answer through; only an acknowledgement does,
/// `nr_publish_show_reads_and_only_ack_acknowledges`), so the count stays;
/// acknowledging one of two replaces the entry with a count of one, pointed
/// at the one left.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_answering_one_digest_restates_the_count() {
    let fleet = Fleet::start("answer-one").await;
    let first = fleet.publish("digest-1").await;
    let second = fleet.publish("digest-2").await;
    fleet.standing_reads(HOLDER, &two_digests(), "premise: two digests").await;

    let (status, body) = fleet
        .hub
        .post(
            &fleet.log,
            &format!("/api/v1/notifications/{first}/respond"),
            json!({ "kind": "text", "value": "handled" }),
        )
        .await;
    assert!(
        !(200..300).contains(&status),
        "a digest is not answered through /respond: {status} {body}"
    );
    let (state, _) = fleet.hub.notification(&fleet.log, &first).await;
    assert_eq!(state, "pending", "{}", fleet.log.hint());

    let (status, body) = fleet
        .hub
        .post(
            &fleet.log,
            &format!("/api/v1/notifications/{first}/acknowledge"),
            json!({}),
        )
        .await;
    assert_eq!(status, 204, "acknowledge {first}: {body}");
    let entry = fleet
        .standing_reads(
            HOLDER,
            "alert-digest: 1 unacknowledged digest for main-manager",
            "acknowledging one of two digests restates the count",
        )
        .await;
    assert_eq!(
        entry.follow_up.as_deref(),
        Some(format!("ah notify show {second}").as_str())
    );
    assert_eq!(entry.supersession, Some(SupersessionKind::Replacement));
    fleet.stop();
}

/// ANC-AREQ3: a digest past its `expires_at` leaves the count. When the TTL
/// reaper expires it, the holder's entry is restated with the digests left,
/// without waiting for another change.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_an_expired_digest_leaves_the_count() {
    let fleet = Fleet::start("expired-digest").await;
    let lasting = fleet.publish("digest-lasting").await;
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(2);
    let short = fleet
        .hub
        .publish_expiring(&fleet.log, &fleet.secret, "digest-short", expires_at)
        .await;
    let entry = fleet.standing_for(&short, "premise: both digests counted").await;
    assert_eq!(entry.summary, two_digests(), "{}", fleet.log.hint());

    // The hub's reaper sweeps every 30 s.
    let entry = fleet
        .standing_reads_within(
            HOLDER,
            "alert-digest: 1 unacknowledged digest for main-manager",
            Duration::from_secs(75),
            "the reaper's expiry restates the count",
        )
        .await;
    assert_eq!(
        entry.follow_up.as_deref(),
        Some(format!("ah notify show {lasting}").as_str())
    );
    let (state, _) = fleet.hub.notification(&fleet.log, &short).await;
    assert_eq!(state, "expired", "{}", fleet.log.hint());
    fleet.stop();
}

/// ANC-AREQ3, "never a stale one": a responsibility unbound while its
/// holder's daemon was away leaves no entry standing. When the daemon
/// reconnects it is told about the responsibility though no binding names it
/// any more, and the entry is retracted.
#[tokio::test(flavor = "current_thread")]
async fn anc_areq3_unbinding_retracts_the_entry_after_a_reconnect() {
    let mut fleet = Fleet::start("unbind-while-away").await;
    let id = fleet.publish("digest-1").await;
    fleet.standing_for(&id, "premise: the holder's entry").await;
    fleet.stop_daemon().await;

    fleet.hub.unbind(&fleet.log, LABEL).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fleet.standing(HOLDER).await.is_some(),
        "premise: nothing reaches a daemon that is not connected; {}",
        fleet.log.hint()
    );

    fleet.start_daemon().await;
    fleet.retracted(HOLDER, "the reconnecting daemon retracts the entry").await;
    let (state, _) = fleet.hub.notification(&fleet.log, &id).await;
    assert_eq!(state, "pending", "the digest itself stays pending");
    fleet.stop();
}
