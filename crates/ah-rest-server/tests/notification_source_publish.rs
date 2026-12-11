// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Publishing from outside the substrate (`specs/Notification-Routing.md`
//! § Publish from outside the substrate): a process outside every session
//! publishes an `AlertsDigest` to `responsibility:<label>` with an
//! operator-issued source token.
//!
//! Each test runs a real single-user server in-process (no REST
//! authentication: tenant zero's open path), listening on a loopback port,
//! over its own SQLite database, and talks to it over HTTP. Sessions reach it
//! the way another machine's do (`PUT /api/v1/sessions/{id}/direct`); the
//! operator issues tokens with the person's UI credential, minted from the
//! server's own `UiAuth` as the daemon's control socket would.
//!
//! Each test writes every request and answer to its own log file and prints
//! the file's path and size only on failure.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::{Server, ServerConfig};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("notification-source-publish");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, text: &str) {
        let _ = writeln!(self.file, "{text}");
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

/// A single-user hub over its own database, and a client that logs.
struct Hub {
    base_url: String,
    client: reqwest::Client,
    log: TestLog,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
    executor: Vec<tokio::task::AbortHandle>,
    db: Arc<ah_local_db::Database>,
    store: Arc<ah_notification_routing::NotificationStore>,
    /// The person's GUI token: the operator's credential on this hub.
    operator_token: String,
    _dir: tempfile::TempDir,
}

impl Hub {
    async fn start(name: &str) -> Self {
        Self::start_with(name, |_| {}).await
    }

    async fn start_with(name: &str, configure: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: dir.path().join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.path().join("recordings")),
            ..ServerConfig::default()
        };
        configure(&mut config);
        let deps = DefaultServerDependencies::new(config).await.expect("server state");
        let (state, executor) = deps.into_state_with_abort_handles();
        let db = state.db.clone();
        let store = state.notification_routes.clone().expect("the notification store is wired");
        let operator_token = state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
        let server = Server::with_state(state.config.clone(), state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            bound
                .serve_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("server should run");
        });
        Self {
            base_url,
            client: reqwest::Client::new(),
            log: TestLog::new(name),
            shutdown: Some(shutdown),
            handle: Some(handle),
            executor,
            db,
            store,
            operator_token,
            _dir: dir,
        }
    }

    async fn register(&mut self, session_id: &str, body: Value) {
        let url = format!("{}/api/v1/sessions/{session_id}/direct", self.base_url);
        self.log.line(&format!("PUT {url} {body}"));
        let request = self
            .client
            .put(&url)
            .header(
                ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
                "origin-m4",
            )
            .json(&body);
        let (status, answer) = self.send(request).await;
        assert!(
            (200..300).contains(&status),
            "register {session_id}: {status} {answer}; {}",
            self.hint()
        );
    }

    async fn bind(&mut self, label: &str, handle: &str) {
        let url = format!("{}/api/v1/responsibilities/{label}", self.base_url);
        let body = json!({ "handle": handle });
        self.log.line(&format!("PUT {url} {body}"));
        let request = self.client.put(&url).json(&body);
        let (status, answer) = self.send(request).await;
        assert_eq!(status, 200, "bind {label}: {answer}; {}", self.hint());
    }

    /// Issue a source token as the operator; its secret.
    async fn issue(&mut self, name: &str, kinds: &[&str], recipients: &[&str]) -> String {
        let operator = self.operator_token.clone();
        let (status, created) = self
            .issue_with(
                Some(&operator),
                json!({ "name": name, "kinds": kinds, "recipients": recipients }),
            )
            .await;
        assert_eq!(status, 201, "issue {name}: {created}; {}", self.hint());
        created["secret"].as_str().expect("the secret is shown once").to_string()
    }

    async fn issue_with(&mut self, ui_token: Option<&str>, body: Value) -> (u16, Value) {
        let url = format!("{}/api/v1/notification-source-tokens", self.base_url);
        self.log.line(&format!(
            "POST {url} {body} (operator: {})",
            ui_token.is_some()
        ));
        let mut request = self.client.post(&url).json(&body);
        if let Some(token) = ui_token {
            request = request.header("authorization", format!("AhUiToken {token}"));
        }
        self.send(request).await
    }

    /// `POST /api/v1/notifications` with `secret` as the source token.
    async fn publish(&mut self, secret: Option<&str>, body: Value) -> (u16, Value) {
        let url = format!("{}/api/v1/notifications", self.base_url);
        self.log.line(&format!("POST {url} {body} (token: {})", secret.is_some()));
        let mut request = self.client.post(&url).json(&body);
        if let Some(secret) = secret {
            request = request.header(ah_notification_routing::SOURCE_TOKEN_HEADER, secret);
        }
        self.send(request).await
    }

    async fn get(&mut self, path: &str) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        self.log.line(&format!("GET {url}"));
        let request = self.client.get(&url);
        self.send(request).await
    }

    async fn execute(&mut self, sql: &str) {
        self.log.line(&format!("SQL {sql}"));
        sqlx::query(sql)
            .execute(self.db.pool())
            .await
            .expect("the staging statement runs");
    }

    /// How many notifications the hub stores: "publishes nothing" is this
    /// count not moving.
    async fn stored(&mut self) -> i64 {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notifications")
            .fetch_one(self.store.pool())
            .await
            .expect("count notifications");
        self.log.line(&format!("stored notifications: {count}"));
        count
    }

    async fn send(&mut self, request: reqwest::RequestBuilder) -> (u16, Value) {
        let response = request.send().await.expect("the server answers");
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        self.log.line(&format!("  -> {status} {text}"));
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, body)
    }

    fn hint(&self) -> String {
        format!("test log: {}", self.log.path.display())
    }

    async fn stop(mut self) {
        for executor in self.executor.drain(..) {
            executor.abort();
        }
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

fn running(name: &str) -> Value {
    json!({ "status": "running", "agent": "claude", "host": "m4", "name": name })
}

/// An `AlertsDigest` to `reference` under idempotency key `key`.
fn digest(reference: &str, key: Option<&str>) -> Value {
    let mut body = json!({
        "recipient": { "kind": "session", "id": { "reference": reference } },
        "kind": "AlertsDigest",
        "urgency": "Medium",
        // What the body claims as its source is never kept.
        "source": { "kind": "infrastructure", "component": "claimed-by-the-body" },
        "payload": {
            "title": "2 new actionable alerts",
            "body": "disk 91% on m4\nbackup failed on nas",
            "body_format": "text",
        },
    });
    if let Some(key) = key {
        body["idempotency_key"] = json!(key);
    }
    body
}

/// A hub whose `m4:main-manager` (session `s-manager`) holds
/// `responsibility:main-manager`.
async fn hub_with_manager(name: &str) -> Hub {
    let mut hub = Hub::start(name).await;
    hub.register("s-manager", running("main-manager")).await;
    hub.bind("main-manager", "m4:main-manager").await;
    hub
}

const MANAGER: &str = "responsibility:main-manager";

/// Tenant zero's open path does not reach an agent session: without a
/// source token, or with one that authenticates nothing, the publish is
/// `401` and nothing is stored; and the open path cannot issue itself a
/// token either (the operator's credential is required).
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_open_tenant_zero_still_needs_a_source_token_for_a_session() {
    let mut hub = hub_with_manager("open-tenant-zero").await;

    let (status, body) = hub.publish(None, digest(MANAGER, Some("k-1"))).await;
    assert_eq!(status, 401, "{body}; {}", hub.hint());
    assert_eq!(body["error"], "source_token_required", "{}", hub.hint());

    let (status, body) = hub.publish(Some("ahsrc_not-a-token"), digest(MANAGER, Some("k-1"))).await;
    assert_eq!(status, 401, "{body}; {}", hub.hint());
    assert_eq!(body["error"], "source_token_invalid", "{}", hub.hint());

    // The open path cannot issue a token for itself.
    let (status, body) = hub
        .issue_with(
            None,
            json!({ "name": "self-issued", "kinds": ["AlertsDigest"], "recipients": [MANAGER] }),
        )
        .await;
    assert_eq!(status, 403, "{body}; {}", hub.hint());
    assert_eq!(
        body["error"],
        "operator_credential_required",
        "{}",
        hub.hint()
    );
    assert_eq!(
        hub.stored().await,
        0,
        "nothing was published; {}",
        hub.hint()
    );

    // The operator's token publishes.
    let secret = hub.issue("alert-digest", &["AlertsDigest"], &[MANAGER]).await;
    let (status, body) = hub.publish(Some(&secret), digest(MANAGER, Some("k-1"))).await;
    assert_eq!(status, 201, "{body}; {}", hub.hint());
    // Also accepted as a bearer credential, which the open path ignores.
    let url = format!("{}/api/v1/notifications", hub.base_url);
    let request = hub
        .client
        .post(&url)
        .header("authorization", format!("Bearer {secret}"))
        .json(&digest(MANAGER, Some("k-2")));
    let (status, body) = hub.send(request).await;
    assert_eq!(status, 201, "{body}; {}", hub.hint());
    assert_eq!(hub.stored().await, 2, "{}", hub.hint());
    hub.stop().await;
}

/// A token publishes only the kinds and addresses only the recipients it
/// names: anything else is `403`, naming the kind or the recipient.
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_refuses_a_kind_or_recipient_the_token_does_not_name() {
    let mut hub = hub_with_manager("token-scope").await;
    hub.register("s-watchdog", running("watchdog")).await;
    hub.bind("watchdog", "m4:watchdog").await;
    let secret = hub.issue("alert-digest", &["AlertsDigest"], &[MANAGER]).await;

    let mut general = digest(MANAGER, Some("k-kind"));
    general["kind"] = json!("General");
    let (status, body) = hub.publish(Some(&secret), general).await;
    assert_eq!(status, 403, "{body}; {}", hub.hint());
    assert_eq!(
        body["error"],
        "source_token_kind_not_allowed",
        "{}",
        hub.hint()
    );
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("`General`"),
        "{body}"
    );

    let (status, body) = hub
        .publish(
            Some(&secret),
            digest("responsibility:watchdog", Some("k-rcpt")),
        )
        .await;
    assert_eq!(status, 403, "{body}; {}", hub.hint());
    assert_eq!(
        body["error"],
        "source_token_recipient_not_allowed",
        "{}",
        hub.hint()
    );
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("`responsibility:watchdog`"),
        "{body}"
    );

    // A person's recipient is not a session reference the token names.
    let mut to_a_person = digest(MANAGER, Some("k-user"));
    to_a_person["recipient"] = json!({ "kind": "user", "id": "u-operator" });
    let (status, body) = hub.publish(Some(&secret), to_a_person).await;
    assert_eq!(status, 403, "{body}; {}", hub.hint());
    assert_eq!(
        body["error"],
        "source_token_recipient_not_allowed",
        "{}",
        hub.hint()
    );

    assert_eq!(
        hub.stored().await,
        0,
        "nothing was published; {}",
        hub.hint()
    );
    hub.stop().await;
}

/// The other label sources a test gives the hub.
#[derive(Default)]
struct FakeLabelSources {
    standing: Vec<ah_rest_api_contract::cross_agent_messaging::StandingAgent>,
}

#[async_trait::async_trait]
impl ah_rest_server::cross_agent_directory::DirectorySources for FakeLabelSources {
    async fn task_peers(
        &self,
        _task_id: Option<&str>,
    ) -> Vec<ah_rest_api_contract::cross_agent_messaging::TaskPeer> {
        Vec::new()
    }
    async fn capability_agents(
        &self,
    ) -> Vec<ah_rest_api_contract::cross_agent_messaging::CapabilityAgent> {
        Vec::new()
    }
    async fn org_members(&self) -> Vec<ah_rest_api_contract::cross_agent_messaging::OrgMember> {
        Vec::new()
    }
    async fn standing_agents(
        &self,
    ) -> Vec<ah_rest_api_contract::cross_agent_messaging::StandingAgent> {
        self.standing.clone()
    }
}

/// The reference is resolved in the token's tenant only: a binding another
/// tenant keeps is not found (`404`), and a session a label's other source
/// names whose record is another tenant's is refused (`403`) before
/// anything is written.
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_resolves_in_the_tokens_tenant_only() {
    let sources = FakeLabelSources {
        standing: vec![ah_rest_api_contract::cross_agent_messaging::StandingAgent {
            session_id: "s-elsewhere".to_string(),
            display_name: "Elsewhere's watcher".to_string(),
            responsibility: "elsewhere-duty".to_string(),
            production: false,
            reachable: true,
        }],
    };
    let mut hub = Hub::start_with("tokens-tenant", |config| {
        config.responsibility_sources = Some(
            ah_rest_server::session_handles::ResponsibilitySources(Arc::new(sources)),
        );
    })
    .await;
    // A session and a binding of another tenant, staged in the shared file.
    hub.register("s-elsewhere", running("elsewhere")).await;
    hub.register("s-other-manager", running("other-manager")).await;
    hub.bind("other-duty", "m4:other-manager").await;
    hub.execute("UPDATE sessions SET org_id = 'org-elsewhere' WHERE id IN ('s-elsewhere', 's-other-manager')")
        .await;
    hub.execute(
        "UPDATE session_responsibilities SET org_id = 'org-elsewhere' WHERE label = 'other-duty'",
    )
    .await;
    let secret = hub
        .issue(
            "alert-digest",
            &["AlertsDigest"],
            &["responsibility:elsewhere-duty", "responsibility:other-duty"],
        )
        .await;

    let (status, body) = hub
        .publish(
            Some(&secret),
            digest("responsibility:other-duty", Some("k-1")),
        )
        .await;
    assert_eq!(status, 404, "{body}; {}", hub.hint());
    assert_eq!(body["error"], "responsibility_not_bound", "{}", hub.hint());

    let (status, body) = hub
        .publish(
            Some(&secret),
            digest("responsibility:elsewhere-duty", Some("k-2")),
        )
        .await;
    assert_eq!(status, 403, "{body}; {}", hub.hint());
    assert_eq!(body["error"], "session_in_another_tenant", "{}", hub.hint());
    assert!(
        !body.to_string().contains("s-elsewhere"),
        "the refusal does not disclose the other tenant's session: {body}"
    );

    assert_eq!(
        hub.stored().await,
        0,
        "nothing was published; {}",
        hub.hint()
    );
    hub.stop().await;
}

/// The responsibility is resolved once, at publish, and the session it named
/// is stored beside the reference: a later relaunch that takes the handle
/// over does not move a notification already published. The source is the
/// token's name, never the body's, and nothing is delivered by the router.
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_resolves_a_responsibility_once_and_stores_the_id() {
    let mut hub = hub_with_manager("resolve-once").await;
    let secret = hub.issue("alert-digest", &["AlertsDigest"], &[MANAGER]).await;

    let (status, published) = hub.publish(Some(&secret), digest(MANAGER, Some("k-1"))).await;
    assert_eq!(status, 201, "{published}; {}", hub.hint());
    let expected_recipient =
        json!({ "kind": "session", "id": { "reference": MANAGER, "session_id": "s-manager" } });
    assert_eq!(published["recipient"], expected_recipient, "{}", hub.hint());
    assert_eq!(
        published["source"],
        json!({ "kind": "external_service", "token_name": "alert-digest" }),
        "{}",
        hub.hint()
    );
    assert_eq!(published["trust"], "external", "{}", hub.hint());
    assert_eq!(published["state"], "pending", "{}", hub.hint());
    let id = published["id"].as_str().expect("id").to_string();

    // The manager is relaunched; the handle, and the responsibility, move.
    let mut relaunch = running("main-manager");
    relaunch["replace"] = json!(true);
    hub.register("s-manager-2", relaunch).await;

    let (status, stored) = hub.get(&format!("/api/v1/notifications/{id}")).await;
    assert_eq!(status, 200, "{stored}; {}", hub.hint());
    assert_eq!(
        stored["recipient"],
        expected_recipient,
        "resolved once; {}",
        hub.hint()
    );
    assert_eq!(
        stored["deliveries"],
        json!([]),
        "no router delivery, so nothing reaches a person; {}",
        hub.hint()
    );

    // A body cannot name the session itself.
    let mut named = digest(MANAGER, Some("k-2"));
    named["recipient"]["id"]["session_id"] = json!("s-manager");
    let (status, body) = hub.publish(Some(&secret), named).await;
    assert_eq!(status, 400, "{body}; {}", hub.hint());
    assert_eq!(hub.stored().await, 1, "{}", hub.hint());
    hub.stop().await;
}

/// A responsibility no live session holds is `410`, one bound to nothing
/// `404`, with SH-AREQ9's codes; either way nothing is published.
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_unheld_responsibility_is_410_and_publishes_nothing() {
    let mut hub = hub_with_manager("unheld").await;
    hub.register(
        "s-manager",
        json!({
            "status": "completed", "agent": "claude", "host": "m4", "name": "main-manager",
            "endedAt": "2026-11-29T15:07:00Z",
        }),
    )
    .await;
    let secret = hub
        .issue(
            "alert-digest",
            &["AlertsDigest"],
            &[MANAGER, "responsibility:nobody"],
        )
        .await;

    let (status, body) = hub.publish(Some(&secret), digest(MANAGER, Some("k-1"))).await;
    assert_eq!(status, 410, "{body}; {}", hub.hint());
    assert_eq!(
        body["error"],
        "responsibility_without_live_holder",
        "{}",
        hub.hint()
    );
    assert_eq!(
        body["refusal"]["lastHolder"]["id"],
        "s-manager",
        "{}",
        hub.hint()
    );

    let (status, body) =
        hub.publish(Some(&secret), digest("responsibility:nobody", Some("k-2"))).await;
    assert_eq!(status, 404, "{body}; {}", hub.hint());
    assert_eq!(body["error"], "responsibility_not_bound", "{}", hub.hint());

    assert_eq!(
        hub.stored().await,
        0,
        "nothing was published; {}",
        hub.hint()
    );
    hub.stop().await;
}

/// `idempotency_key` is required; a retried POST with the same key returns
/// the first notification and publishes nothing new; a key another token
/// used is a conflict, not that token's notification.
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_requires_an_idempotency_key_and_publishes_once() {
    let mut hub = hub_with_manager("idempotency").await;
    let secret = hub.issue("alert-digest", &["AlertsDigest"], &[MANAGER]).await;
    let other = hub.issue("other-digest", &["AlertsDigest"], &[MANAGER]).await;

    let (status, body) = hub.publish(Some(&secret), digest(MANAGER, None)).await;
    assert_eq!(status, 400, "{body}; {}", hub.hint());
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("idempotency_key"),
        "{body}"
    );
    assert_eq!(hub.stored().await, 0, "{}", hub.hint());

    let (status, first) = hub.publish(Some(&secret), digest(MANAGER, Some("digest-1"))).await;
    assert_eq!(status, 201, "{first}; {}", hub.hint());
    let mut retry = digest(MANAGER, Some("digest-1"));
    retry["payload"]["title"] = json!("a retry that says something else");
    let (status, replayed) = hub.publish(Some(&secret), retry).await;
    assert_eq!(status, 200, "{replayed}; {}", hub.hint());
    assert_eq!(replayed["id"], first["id"], "{}", hub.hint());
    assert_eq!(
        replayed["payload"]["title"],
        "2 new actionable alerts",
        "{}",
        hub.hint()
    );
    assert_eq!(hub.stored().await, 1, "published once; {}", hub.hint());

    let (status, body) = hub.publish(Some(&other), digest(MANAGER, Some("digest-1"))).await;
    assert_eq!(status, 409, "{body}; {}", hub.hint());
    assert_eq!(body["error"], "idempotency_key_in_use", "{}", hub.hint());
    assert_eq!(hub.stored().await, 1, "{}", hub.hint());
    hub.stop().await;
}

/// An `AlertsDigest` without `expires_at` expires 72 hours after it is
/// published; a later `expires_at` is refused, an earlier one kept.
#[tokio::test(flavor = "multi_thread")]
async fn nr_publish_digest_gets_a_default_expiry() {
    let mut hub = hub_with_manager("default-expiry").await;
    let secret = hub.issue("alert-digest", &["AlertsDigest"], &[MANAGER]).await;
    let parse = |value: &Value| {
        chrono::DateTime::parse_from_rfc3339(value.as_str().expect("a timestamp"))
            .expect("rfc3339")
            .with_timezone(&chrono::Utc)
    };

    let (status, published) = hub.publish(Some(&secret), digest(MANAGER, Some("k-1"))).await;
    assert_eq!(status, 201, "{published}; {}", hub.hint());
    let lifetime = parse(&published["expires_at"]) - parse(&published["created_at"]);
    assert!(
        (lifetime - chrono::Duration::hours(72)).num_seconds().abs() < 60,
        "expires 72 h after publishing, not {lifetime}; {}",
        hub.hint()
    );

    let mut too_late = digest(MANAGER, Some("k-2"));
    too_late["expires_at"] = json!((chrono::Utc::now() + chrono::Duration::hours(73)).to_rfc3339());
    let (status, body) = hub.publish(Some(&secret), too_late).await;
    assert_eq!(status, 400, "{body}; {}", hub.hint());
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("72 hours"),
        "{body}"
    );

    let sooner = chrono::Utc::now() + chrono::Duration::hours(1);
    let mut kept = digest(MANAGER, Some("k-3"));
    kept["expires_at"] = json!(sooner.to_rfc3339());
    let (status, published) = hub.publish(Some(&secret), kept).await;
    assert_eq!(status, 201, "{published}; {}", hub.hint());
    assert!(
        (parse(&published["expires_at"]) - sooner).num_seconds().abs() < 2,
        "an earlier expires_at is kept; {}",
        hub.hint()
    );
    assert_eq!(hub.stored().await, 2, "{}", hub.hint());
    hub.stop().await;
}

/// Notification-Routing.md § Publish from outside the substrate: source
/// tokens are issued "with the operator's credential only". On a hub whose
/// REST authentication validates the caller, a member whose role does not
/// administer the tenant is refused `403 operator_credential_required`, and
/// an administrator issues the token.
#[tokio::test(flavor = "multi_thread")]
async fn nr_source_token_issue_needs_an_admin_on_an_authenticating_hub() {
    const SIGNING_SECRET: &str = "nr-source-token-admin-test-signing-secret";
    const ORG: &str = "123e4567-e89b-12d3-a456-426614174000";
    let mut hub = Hub::start_with("issue-needs-an-admin", |config| {
        config.deployment_mode = ah_rest_server::DeploymentMode::MultiTenant;
        config.jwt_secret = Some(SIGNING_SECRET.to_string());
    })
    .await;
    let bearer = |role: &str| {
        jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &json!({
                "sub": format!("{role}@example.test"),
                "org_id": ORG,
                "roles": [role],
                "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
            }),
            &jsonwebtoken::EncodingKey::from_secret(SIGNING_SECRET.as_bytes()),
        )
        .expect("sign the fixture JWT")
    };
    let url = format!("{}/api/v1/notification-source-tokens", hub.base_url);
    let body = json!({
        "name": "alert-digest",
        "kinds": ["AlertsDigest"],
        "recipients": [MANAGER],
    });

    for role in ["viewer", "member"] {
        hub.log.line(&format!("POST {url} {body} (role: {role})"));
        let request = hub.client.post(&url).bearer_auth(bearer(role)).json(&body);
        let (status, refused) = hub.send(request).await;
        assert_eq!(
            status,
            403,
            "a {role} issues no token: {refused}; {}",
            hub.hint()
        );
        assert_eq!(
            refused["error"],
            "operator_credential_required",
            "{refused}; {}",
            hub.hint()
        );
    }

    hub.log.line(&format!("POST {url} {body} (role: admin)"));
    let request = hub.client.post(&url).bearer_auth(bearer("admin")).json(&body);
    let (status, created) = hub.send(request).await;
    assert_eq!(
        status,
        201,
        "an administrator issues it: {created}; {}",
        hub.hint()
    );
    assert!(
        created["secret"].as_str().is_some_and(|secret| !secret.is_empty()),
        "the secret is shown once: {created}"
    );
    hub.stop().await;
}
