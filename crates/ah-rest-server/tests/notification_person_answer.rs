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
//! - an ordinary notification is still answered without a credential.
//!
//! Each test writes its full output to its own log file under
//! `target/test-logs/notification-person-answer/` and prints the path only on
//! failure.

use ah_notification_routing::{
    AttentionKind, BasicNotificationRouter, ContentFormat, NotificationRecipient,
    NotificationRouter, NotificationState, RequestHumanAttentionOpts, Urgency,
    build_new_notification,
};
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

struct Booted {
    addr: String,
    state: ah_rest_server::state::AppState,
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
    let cloned = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        state: cloned,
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
