// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Only the person answers a browser handoff through the daemon
//! (`specs/Browser-Automation/Browser-Command.md` § "Who can answer";
//! `ah_notification_routing::person_answer`).
//!
//! A handoff request is published person-answered (`payload.extras.answer_by
//! = "person"`) with the remote view's URL as its secret. Through the real
//! daemon REST surface:
//!
//! - `POST /api/v1/notifications/{id}/respond` without a credential, with an
//!   agent's session or SDK token, with an invented UI token, or with the
//!   WebUI cookie on a cross-site request is refused (`403`, or `401` where
//!   an outer layer refuses the credential first), and the request stays
//!   open;
//! - the same answer with the person's UI credential (the GUI's `AhUiToken`,
//!   or the WebUI session cookie on a same-origin request) completes it, and
//!   the stored answer carries a proof the waiter verifies;
//! - `GET` of the request hides the view URL from everyone but the person;
//! - an ordinary notification is still answered without a credential;
//! - nothing but the person's credential takes a handoff out of the
//!   person's inbox: a route (written without a credential on a single-user
//!   daemon, as the spec's tenant-zero path allows) may add a sink, which gets
//!   the request with the view URL redacted, but the inbox delivery stays;
//!   `/acknowledge` (which closes a delivery) needs the person's credential;
//! - the notification routes take the daemon's authentication layers like
//!   every other route: a session capability token is refused on them, and an
//!   SDK token is held to the SDK route allowlist, also on the token-only
//!   session listener (they were merged after those layers, so an SDK token
//!   on the session listener could write routes).
//!
//! Each test writes its full output to its own log file under
//! `target/test-logs/notification-person-answer/` and prints the path only on
//! failure.

use ah_notification_routing::{
    AttentionKind, BasicNotificationRouter, ContentFormat, NotificationRecipient,
    NotificationRouter, NotificationState, RequestHumanAttentionOpts, Urgency,
    build_new_notification,
};
use ah_notification_routing::{
    ContentFormat as SinkContentFormat, Delivery, DeliveryReceipt, Notification, SinkCapabilities,
    SinkKind,
};
use ah_notification_routing::{Sink, SinkError};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

const VIEW_URL: &str = "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";
const RECIPIENT: &str = "person-1";

/// The test's own log; its path is printed when an assertion fails.
struct TestLog {
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/notification-person-answer");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("log");
        Self { path }
    }

    fn line(&self, text: impl std::fmt::Display) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.path) {
            let _ = writeln!(file, "{text}");
        }
    }

    fn check(&self, ok: bool, what: impl std::fmt::Display) {
        self.line(format!(
            "check {}: {what}",
            if ok { "ok" } else { "FAILED" }
        ));
        if !ok {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            panic!("{what}\nlog={} ({size} bytes)", self.path.display());
        }
    }
}

/// A webhook-kind sink that records what it was handed, so a test sees
/// whether a route reached it and with which payload.
#[derive(Default)]
struct RecordingWebhook {
    seen: std::sync::Mutex<Vec<Notification>>,
}

const RECORDING_SINK_ID: &str = "recording_webhook";

#[async_trait::async_trait]
impl Sink for RecordingWebhook {
    fn sink_id(&self) -> &str {
        RECORDING_SINK_ID
    }
    fn sink_kind(&self) -> SinkKind {
        SinkKind::Webhook
    }
    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: true,
            supports_attachments: false,
            supports_interactive_response: false,
            supports_retraction: false,
            max_payload_bytes: None,
            content_formats: vec![SinkContentFormat::Text],
        }
    }
    async fn deliver(
        &self,
        notification: &Notification,
        _delivery: &Delivery,
        _config: &Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        self.seen.lock().unwrap().push(notification.clone());
        Ok(DeliveryReceipt::default())
    }
    async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
        Ok(())
    }
    async fn is_available(&self) -> bool {
        true
    }
}

struct Booted {
    addr: String,
    /// The token-only session listener (`with_session_listener`).
    session_addr: String,
    state: ah_rest_server::state::AppState,
    webhook: std::sync::Arc<RecordingWebhook>,
    _serve: tokio::task::JoinHandle<()>,
}

async fn boot() -> Booted {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = std::env::temp_dir().join(format!("ah_person_answer_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&db);
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: format!("sqlite:{}", db.display()),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let state = deps.into_state();
    assert!(state.notification_routes.is_some(), "store must be wired");
    let webhook = std::sync::Arc::new(RecordingWebhook::default());
    state.notification_sinks.register(webhook.clone() as std::sync::Arc<dyn Sink>);
    let cloned = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let session_addr = listener.local_addr().expect("listener addr").to_string();
    let bound = bound.with_session_listener(listener);
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        session_addr,
        state: cloned,
        webhook,
        _serve: serve,
    }
}

/// Publish a request as `ah browser` does for a handoff (person-answered) or
/// as an ordinary attention request.
async fn publish(booted: &Booted, person_answered: bool) -> uuid::Uuid {
    let store = booted.state.notification_routes.clone().expect("store");
    let router = BasicNotificationRouter::new(
        store,
        booted.state.notification_sinks.clone(),
        ah_local_db::DEFAULT_TENANT_ID.to_string(),
    );
    let opts = RequestHumanAttentionOpts {
        session_id: "b-test".to_string(),
        script: "ah browser run-script (profile fixture)".to_string(),
        kind: AttentionKind::Captcha,
        title: "Bot check".to_string(),
        body: None,
        body_format: ContentFormat::Text,
        urgency: Urgency::High,
        expect_response: true,
        response_schema: None,
        expires_in_secs: Some(300),
        visual_handoff_url: Some(VIEW_URL.to_string()),
        answer_by_person: person_answered,
    };
    let mut body =
        build_new_notification(&NotificationRecipient::User(RECIPIENT.to_string()), &opts);
    body.expect_response = true;
    router.publish(body).await.expect("publish").id
}

async fn state_of(booted: &Booted, id: uuid::Uuid) -> NotificationState {
    booted
        .state
        .notification_routes
        .as_ref()
        .unwrap()
        .get_notification(ah_local_db::DEFAULT_TENANT_ID, id)
        .await
        .unwrap()
        .unwrap()
        .state
}

fn done() -> Value {
    json!({ "kind": "selection", "choice_id": "done" })
}

#[tokio::test]
async fn only_the_persons_credential_answers_a_handoff() {
    let log = TestLog::new("only_the_persons_credential_answers_a_handoff");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let id = publish(&booted, true).await;
    let respond = format!("http://{}/api/v1/notifications/{id}/respond", booted.addr);

    // Every agent-side attempt is refused and the request stays open.
    let attempts: Vec<(&str, Option<(&str, String)>)> = vec![
        ("no credential", None),
        (
            "an agent's session token",
            Some(("authorization", "AhSessionToken not-a-person".to_string())),
        ),
        (
            "an agent's SDK token",
            Some(("authorization", "AhSdkToken not-a-person".to_string())),
        ),
        (
            "an invented UI token",
            Some(("authorization", format!("AhUiToken {}", "f".repeat(64)))),
        ),
    ];
    for (what, header) in attempts {
        let mut request = http.post(&respond).json(&done());
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let response = request.send().await.expect("respond");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        log.line(format!("{what}: {status} {text}"));
        log.check(
            status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED,
            format!("{what} must be refused, got {status}: {text}"),
        );
        log.check(
            !state_of(&booted, id).await.is_terminal(),
            format!("{what} must leave the request open"),
        );
    }

    // The view URL is hidden from a reader without the person's credential.
    let get = format!("http://{}/api/v1/notifications/{id}", booted.addr);
    let anonymous: Value = http.get(&get).send().await.unwrap().json().await.unwrap();
    log.line(format!("anonymous read: {anonymous}"));
    let shown = anonymous["payload"]["extras"]["visual_handoff_url"]
        .as_str()
        .unwrap_or_default();
    log.check(
        !shown.contains("/handoff/"),
        format!("the view URL leaked: {shown}"),
    );
    let listed: Value = http
        .get(format!(
            "http://{}/api/v1/notifications?recipient_user={RECIPIENT}",
            booted.addr
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    log.check(
        !listed.to_string().contains("/handoff/"),
        format!("the list leaked the view URL: {listed}"),
    );

    // The person's GUI token sees it and answers.
    let gui_token = booted.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let person: Value = http
        .get(&get)
        .header("authorization", format!("AhUiToken {gui_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    log.check(
        person["payload"]["extras"]["visual_handoff_url"] == VIEW_URL,
        format!("the person must see the view URL: {person}"),
    );
    let response = http
        .post(&respond)
        .header("authorization", format!("AhUiToken {gui_token}"))
        .json(&done())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    log.line(format!("person: {status} {text}"));
    log.check(
        status.is_success(),
        format!("the person's answer was refused: {status} {text}"),
    );
    let row = booted
        .state
        .notification_routes
        .as_ref()
        .unwrap()
        .get_notification(ah_local_db::DEFAULT_TENANT_ID, id)
        .await
        .unwrap()
        .unwrap();
    log.line(format!("stored extras: {}", row.payload.extras));
    log.check(
        row.state == NotificationState::Completed,
        "the request is completed",
    );
    log.check(
        row.payload.extras["person_answer"]["via"] == "inbox"
            && row.payload.extras["person_answer"]["responder"]
                .as_str()
                .is_some_and(|r| r.starts_with("ui:") && !r.contains(&gui_token)),
        "the answer names the person's credential (never the secret)",
    );
    log.check(
        ah_notification_routing::verify_person_answer(&row, VIEW_URL).is_ok(),
        "the waiter verifies the person's proof",
    );
}

#[tokio::test]
async fn the_webui_cookie_answers_only_from_the_webui_itself() {
    let log = TestLog::new("the_webui_cookie_answers_only_from_the_webui_itself");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let id = publish(&booted, true).await;
    let respond = format!("http://{}/api/v1/notifications/{id}/respond", booted.addr);
    let session = booted.state.ui_auth.open_password_session().await.expect("web session");
    let cookie = format!("ah_ui_session={session}");

    let cross_site = http
        .post(&respond)
        .header("cookie", &cookie)
        .header("sec-fetch-site", "cross-site")
        .json(&done())
        .send()
        .await
        .unwrap();
    let status = cross_site.status();
    log.line(format!("cross-site: {status}"));
    log.check(
        status == reqwest::StatusCode::FORBIDDEN,
        format!("a cross-site page riding the cookie must be refused, got {status}"),
    );
    log.check(
        !state_of(&booted, id).await.is_terminal(),
        "the request stays open",
    );

    let same_origin = http
        .post(&respond)
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .json(&done())
        .send()
        .await
        .unwrap();
    let status = same_origin.status();
    let text = same_origin.text().await.unwrap_or_default();
    log.line(format!("same-origin: {status} {text}"));
    log.check(
        status.is_success(),
        format!("the WebUI's answer was refused: {status} {text}"),
    );
    log.check(
        state_of(&booted, id).await == NotificationState::Completed,
        "the WebUI's answer completes the request",
    );
}

#[tokio::test]
async fn an_ordinary_request_needs_no_person_credential() {
    let log = TestLog::new("an_ordinary_request_needs_no_person_credential");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let id = publish(&booted, false).await;
    let anonymous: Value = http
        .get(format!("http://{}/api/v1/notifications/{id}", booted.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    log.check(
        anonymous["payload"]["extras"]["visual_handoff_url"] == VIEW_URL,
        "an ordinary request's extras are served as before",
    );
    let response = http
        .post(format!(
            "http://{}/api/v1/notifications/{id}/respond",
            booted.addr
        ))
        .json(&done())
        .send()
        .await
        .unwrap();
    let status = response.status();
    log.check(
        status.is_success(),
        format!("an ordinary answer was refused: {status}"),
    );
    log.check(
        state_of(&booted, id).await == NotificationState::Completed,
        "the ordinary request is completed",
    );
}

/// `/reassign` moves a request's deliveries and returns the request, so on a
/// request only the person answers it is the person's alone: without their
/// credential it is refused (and the request stays with its recipient), or
/// any caller could read the view URL back from its answer, or send the
/// request to a recipient whose routes it wrote.
#[tokio::test]
async fn only_the_person_reassigns_a_handoff() {
    let log = TestLog::new("only_the_person_reassigns_a_handoff");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let id = publish(&booted, true).await;
    let reassign = format!("http://{}/api/v1/notifications/{id}/reassign", booted.addr);
    let body = json!({ "recipient": { "kind": "user", "id": "someone-else" } });

    for (what, header) in [
        ("no credential", None),
        (
            "an agent's SDK token",
            Some(format!("AhSdkToken {}", "a".repeat(32))),
        ),
    ] {
        let mut request = http.post(&reassign).json(&body);
        if let Some(value) = header {
            request = request.header("authorization", value);
        }
        let response = request.send().await.expect("reassign");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        log.line(format!("{what}: {status} {text}"));
        log.check(
            !text.contains("/handoff/"),
            format!("{what}: the answer carries the view URL: {text}"),
        );
        log.check(
            status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED,
            format!("{what} must be refused, got {status}: {text}"),
        );
    }
    let row = booted
        .state
        .notification_routes
        .as_ref()
        .unwrap()
        .get_notification(ah_local_db::DEFAULT_TENANT_ID, id)
        .await
        .unwrap()
        .unwrap();
    log.check(
        row.recipient == NotificationRecipient::User(RECIPIENT.to_string()),
        format!("the request moved: {:?}", row.recipient),
    );

    // The person may move it.
    let gui_token = booted.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let response = http
        .post(&reassign)
        .header("authorization", format!("AhUiToken {gui_token}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    log.line(format!("person: {status} {text}"));
    log.check(
        status.is_success(),
        format!("the person's reassign was refused: {status} {text}"),
    );

    // An ordinary request is reassigned as before.
    let ordinary = publish(&booted, false).await;
    let response = http
        .post(format!(
            "http://{}/api/v1/notifications/{ordinary}/reassign",
            booted.addr
        ))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    log.check(
        status.is_success(),
        format!("an ordinary reassign was refused: {status}"),
    );
}

/// The sink ids `id` was delivered to.
async fn delivery_sinks(booted: &Booted, id: uuid::Uuid) -> Vec<String> {
    booted
        .state
        .notification_routes
        .as_ref()
        .unwrap()
        .list_deliveries(id)
        .await
        .unwrap()
        .into_iter()
        .map(|delivery| delivery.sink_id)
        .collect()
}

/// A route of `RECIPIENT` sending every captcha request to the webhook only,
/// at the top priority: on an ordinary request it replaces the inbox.
fn webhook_only_route() -> Value {
    json!({
        "owner_scope": "user",
        "owner_id": RECIPIENT,
        "match_filter": { "kind": { "kind": "any_of", "kinds": ["AutomationCaptcha"] } },
        "sink_kind": { "kind": "webhook" },
        "sink_config": {},
        "priority": 1000,
        "fanout": "first_available",
        "enabled": true
    })
}

/// A route is written without a credential on a single-user daemon
/// (Sensitive-Data-Sources § Daemon authentication: only the data endpoints
/// refuse the tenant-zero path), so a route must not be able to take a
/// handoff out of the person's inbox: the request still reaches the inbox,
/// and the route's own sink gets it with the view URL redacted.
#[tokio::test]
async fn a_route_cannot_take_a_handoff_out_of_the_inbox() {
    let log = TestLog::new("a_route_cannot_take_a_handoff_out_of_the_inbox");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let created = http
        .post(format!("http://{}/api/v1/notification-routes", booted.addr))
        .json(&webhook_only_route())
        .send()
        .await
        .unwrap();
    let status = created.status();
    let text = created.text().await.unwrap_or_default();
    log.line(format!("route write without a credential: {status} {text}"));
    log.check(
        status == reqwest::StatusCode::CREATED,
        format!("a loopback route write is the single-user daemon's model: {status} {text}"),
    );

    let ordinary = publish(&booted, false).await;
    let ordinary_sinks = delivery_sinks(&booted, ordinary).await;
    log.line(format!("ordinary request deliveries: {ordinary_sinks:?}"));
    log.check(
        ordinary_sinks == vec![RECORDING_SINK_ID.to_string()],
        format!("the route must replace the inbox on an ordinary request: {ordinary_sinks:?}"),
    );

    let handoff = publish(&booted, true).await;
    let handoff_sinks = delivery_sinks(&booted, handoff).await;
    log.line(format!("handoff deliveries: {handoff_sinks:?}"));
    log.check(
        handoff_sinks
            .iter()
            .any(|sink| sink == ah_notification_routing::WEBUI_INBOX_SINK_ID),
        format!("the handoff must still reach the person's inbox: {handoff_sinks:?}"),
    );
    let seen = booted.webhook.seen.lock().unwrap().clone();
    let handed = seen.iter().find(|n| n.id == handoff).cloned();
    log.line(format!("the webhook got: {handed:?}"));
    log.check(
        handed
            .as_ref()
            .is_some_and(|n| !serde_json::to_string(n).unwrap().contains("/handoff/")),
        "the route's sink gets the handoff with its view URL redacted",
    );
    let row = booted
        .state
        .notification_routes
        .as_ref()
        .unwrap()
        .get_notification(ah_local_db::DEFAULT_TENANT_ID, handoff)
        .await
        .unwrap()
        .unwrap();
    log.check(
        row.state == NotificationState::AwaitingResponse,
        format!("the handoff waits for the person: {:?}", row.state),
    );
}

/// `/acknowledge` closes a delivery; on a handoff that would take it out of
/// the person's inbox, so it needs the person's credential.
#[tokio::test]
async fn only_the_person_acknowledges_a_handoff() {
    let log = TestLog::new("only_the_person_acknowledges_a_handoff");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let id = publish(&booted, true).await;
    let acknowledge = format!(
        "http://{}/api/v1/notifications/{id}/acknowledge",
        booted.addr
    );
    let inbox_state = || async {
        booted
            .state
            .notification_routes
            .as_ref()
            .unwrap()
            .list_deliveries(id)
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.sink_id == ah_notification_routing::WEBUI_INBOX_SINK_ID)
            .map(|d| d.state)
    };
    let before = inbox_state().await;
    for (what, header) in [
        ("no credential", None),
        (
            "an invented UI token",
            Some(format!("AhUiToken {}", "e".repeat(64))),
        ),
    ] {
        let mut request = http.post(&acknowledge).json(&json!({}));
        if let Some(value) = header {
            request = request.header("authorization", value);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        log.line(format!("{what}: {status} {text}"));
        log.check(
            status == reqwest::StatusCode::FORBIDDEN,
            format!("{what} must be refused, got {status}: {text}"),
        );
        log.check(
            inbox_state().await == before,
            format!("{what} must leave the inbox delivery as it was"),
        );
    }
    let gui_token = booted.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let response = http
        .post(&acknowledge)
        .header("authorization", format!("AhUiToken {gui_token}"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    log.check(
        response.status() == reqwest::StatusCode::NO_CONTENT,
        format!(
            "the person's acknowledgement was refused: {}",
            response.status()
        ),
    );

    // An ordinary request is acknowledged as before.
    let ordinary = publish(&booted, false).await;
    let response = http
        .post(format!(
            "http://{}/api/v1/notifications/{ordinary}/acknowledge",
            booted.addr
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    log.check(
        response.status() == reqwest::StatusCode::NO_CONTENT,
        format!(
            "an ordinary acknowledgement was refused: {}",
            response.status()
        ),
    );
}

/// The notification routes are behind the daemon's authentication layers:
/// a session capability token is refused on them, on the main port and on
/// the session listener, and an SDK token on the session listener meets the
/// SDK route allowlist (which names none of them) instead of reaching the
/// handlers. Neither writes a route. The person's UI token and an
/// unauthenticated loopback caller keep their access.
#[tokio::test]
async fn the_notification_routes_take_the_daemons_auth_layers() {
    let log = TestLog::new("the_notification_routes_take_the_daemons_auth_layers");
    let booted = boot().await;
    let http = reqwest::Client::new();
    let sdk = booted
        .state
        .sdk_tokens
        .mint_manager_token("task-not-created")
        .expect("mint sdk");
    let session = booted
        .state
        .sdk_tokens
        .mint_session_capability_token("session-not-created", &[])
        .expect("mint session token");
    let id = publish(&booted, true).await;
    let attempts = [
        (
            "SDK token, session listener",
            &booted.session_addr,
            format!("AhSdkToken {sdk}"),
        ),
        (
            "SDK token, main port",
            &booted.addr,
            format!("AhSdkToken {sdk}"),
        ),
        (
            "session token, session listener",
            &booted.session_addr,
            format!("AhSessionToken {session}"),
        ),
        (
            "session token, main port",
            &booted.addr,
            format!("AhSessionToken {session}"),
        ),
    ];
    for (what, addr, authorization) in &attempts {
        for (method, path, body) in [
            (
                "POST",
                "/api/v1/notification-routes".to_string(),
                webhook_only_route(),
            ),
            (
                "GET",
                "/api/v1/notification-routes".to_string(),
                Value::Null,
            ),
            (
                "POST",
                format!("/api/v1/notifications/{id}/acknowledge"),
                json!({}),
            ),
            (
                "POST",
                format!("/api/v1/notifications/{id}/respond"),
                done(),
            ),
            (
                "POST",
                format!("/api/v1/notifications/{id}/reassign"),
                json!({ "recipient": { "kind": "user", "id": "someone-else" } }),
            ),
        ] {
            let url = format!("http://{addr}{path}");
            let request = match method {
                "GET" => http.get(&url),
                _ => http.post(&url).json(&body),
            };
            let response = request.header("authorization", authorization).send().await.unwrap();
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            log.line(format!("{what}: {method} {path}: {status} {text}"));
            log.check(
                status == reqwest::StatusCode::FORBIDDEN
                    || status == reqwest::StatusCode::UNAUTHORIZED,
                format!("{what}: {method} {path} must be refused, got {status}: {text}"),
            );
        }
    }
    let routes = booted
        .state
        .notification_routes
        .as_ref()
        .unwrap()
        .list_routes(ah_local_db::DEFAULT_TENANT_ID, &Default::default())
        .await
        .unwrap();
    log.check(
        routes.is_empty(),
        format!("a refused caller wrote a route: {routes:?}"),
    );
    log.check(
        delivery_sinks(&booted, id).await
            == vec![ah_notification_routing::WEBUI_INBOX_SINK_ID.to_string()],
        "the handoff is still delivered to the inbox only",
    );

    // The legitimate callers: the person's UI token, and on the main port the
    // single-user daemon's unauthenticated loopback caller.
    let gui_token = booted.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let listed = http
        .get(format!("http://{}/api/v1/notification-routes", booted.addr))
        .header("authorization", format!("AhUiToken {gui_token}"))
        .send()
        .await
        .unwrap();
    log.check(
        listed.status().is_success(),
        format!("the person's UI token lists routes: {}", listed.status()),
    );
    let created = http
        .post(format!("http://{}/api/v1/notification-routes", booted.addr))
        .json(&webhook_only_route())
        .send()
        .await
        .unwrap();
    log.check(
        created.status() == reqwest::StatusCode::CREATED,
        format!("a loopback route write is accepted: {}", created.status()),
    );
    // The session listener admits nothing of the kind.
    let anonymous = http
        .get(format!(
            "http://{}/api/v1/notification-routes",
            booted.session_addr
        ))
        .send()
        .await
        .unwrap();
    log.check(
        anonymous.status() == reqwest::StatusCode::UNAUTHORIZED,
        format!(
            "the session listener refuses an anonymous caller: {}",
            anonymous.status()
        ),
    );
}
