// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A handoff URL is a bearer secret: whoever holds it drives the live browser
//! or desktop session behind it (an AMPA adapter's bound browser profile, the
//! desktop runtime's RustDesk or VNC session). The AMPA bridge
//! (`ampa_request_human_attention`, for `AmpaAttention` and
//! `AmpaAccountFlagged` alike) and the desktop wrapper
//! (`desktop_request_human_attention`) carry it only in the person-answered
//! secret channel (`ah_notification_routing::person_answer`): the person's
//! inbox delivery, and the reads made with the person's credential.
//!
//! Each test publishes through the real router into a migrated SQLite store,
//! with routes that select every kind of sink besides the inbox: the chat
//! session (an agent's context), email and SMS (they leave the machine) and a
//! third-party pager (`SinkKind::Custom`, which pages with whatever it is
//! handed). It then reads the request back through every read the daemon's
//! REST handlers serve (the inbox listing, the request, its deliveries and its
//! correlated requests) without the person's credential, and checks every log
//! line the test binary emitted meanwhile. The URL must reach none of them.
//! The inbox delivery and the reads made with the person's credential are the
//! controls: they still carry it, so its absence elsewhere is not the artefact
//! of a request that never carried one.
//!
//! Each test writes what it examined to its own log file
//! (`support::TestLog`), whose path is printed when the test fails.

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};

use ah_notification_routing::{
    ActiveSession, AmpaAttentionOpts, AttentionKind, BasicNotificationRouter, CHAT_SESSION_SINK_ID,
    ChatSessionSink, ContentFormat, Delivery, DeliveryReceipt, DesktopAttentionOpts,
    DesktopHandoffUrlResolver, EMAIL_SINK_ID, EmailSink, Escalator, FailoverChain, FanoutMode,
    HubPresenceTracker, InMemoryScreens, ListNotificationsFilters, MatchFilter,
    NewNotificationRoute, Notification, NotificationApiState, NotificationKind,
    NotificationKindMatcher, NotificationRecipient, NotificationRouter, NotificationStore,
    OwnerScope, PersonAnswerVia, PersonCredential, ResponsePayload, RouteResolver, RouterError,
    SMS_SINK_ID, Sink, SinkCapabilities, SinkError, SinkKind, SinkRegistry, SmsSink, TenantId,
    TestChatSessionDispatch, TestEmailDispatch, TestSmsProvider, Urgency, WEBUI_INBOX_SINK_ID,
    WebUiInboxSink, ampa_request_human_attention, build_ampa_new_notification,
    desktop_request_human_attention, notifications_router, record_person_answer, record_response,
    verify_person_answer,
};
use axum::Extension;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use support::TestLog;

const ORG: &str = "tenant-A";
/// The person the requests are addressed to.
const PERSON: &str = "operator-1";
/// The person a request can be reassigned to.
const OTHER_PERSON: &str = "operator-2";
/// The third-party pager's sink id (and its `SinkKind::Custom` name).
const PAGER_SINK_ID: &str = "ext.acme.pager";
/// Every sink handed the request once: the fan-out of [`Harness::new`]'s
/// routes.
const EVERY_SINK_ONCE: [(&str, usize); 5] = [
    (WEBUI_INBOX_SINK_ID, 1),
    (CHAT_SESSION_SINK_ID, 1),
    (EMAIL_SINK_ID, 1),
    (SMS_SINK_ID, 1),
    (PAGER_SINK_ID, 1),
];
/// The log target of the line each recording sink logs, the capture's control.
const CONTROL_TARGET: &str = "handoff_secret_test";

// ---------------------------------------------------------------------------
// Log capture
// ---------------------------------------------------------------------------

/// Everything the test binary logs, at every level, from every thread (sqlx
/// logs from its worker threads), as the `fmt` subscriber renders it.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    /// The capture shared by the tests of this binary, installed as the global
    /// subscriber by the first test that asks for it. Every test looks only
    /// for its own fresh URL, so the tests running beside it do not disturb it.
    fn global() -> Self {
        static CAPTURE: OnceLock<CapturedLogs> = OnceLock::new();
        CAPTURE
            .get_or_init(|| {
                let capture = CapturedLogs::default();
                let writer = capture.clone();
                let subscriber = tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish();
                tracing::subscriber::set_global_default(subscriber)
                    .expect("the only subscriber of this test binary");
                capture
            })
            .clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("captured logs")).into_owned()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Sinks
// ---------------------------------------------------------------------------

/// A registered sink as the router drives it: records the notification it is
/// handed, then lets the real sink render and send it.
struct Recording {
    inner: Arc<dyn Sink>,
    handed: Mutex<Vec<Notification>>,
}

impl Recording {
    fn wrap(inner: Arc<dyn Sink>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            handed: Mutex::new(Vec::new()),
        })
    }

    /// What this sink was handed for notification `id`.
    fn handed(&self, id: uuid::Uuid) -> Vec<Notification> {
        self.handed
            .lock()
            .expect("handed")
            .iter()
            .filter(|notification| notification.id == id)
            .cloned()
            .collect()
    }
}

#[async_trait::async_trait]
impl Sink for Recording {
    fn sink_id(&self) -> &str {
        self.inner.sink_id()
    }

    fn sink_kind(&self) -> SinkKind {
        self.inner.sink_kind()
    }

    fn capabilities(&self) -> SinkCapabilities {
        self.inner.capabilities()
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        // The capture's control: a line logged on the delivery path, so the
        // capture is known to have been live while the request was handled.
        tracing::info!(
            target: CONTROL_TARGET,
            sink = self.inner.sink_id(),
            notification_id = %notif.id,
            "a sink was handed the request"
        );
        self.handed.lock().expect("handed").push(notif.clone());
        self.inner.deliver(notif, delivery, sink_config).await
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        self.inner.retract(delivery).await
    }

    async fn is_available(&self) -> bool {
        self.inner.is_available().await
    }
}

/// A third-party pager: it pages with the whole notification it is handed, as
/// any `SinkKind::Custom` sink may.
struct Pager;

#[async_trait::async_trait]
impl Sink for Pager {
    fn sink_id(&self) -> &str {
        PAGER_SINK_ID
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::Custom(PAGER_SINK_ID.to_string())
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: true,
            supports_attachments: false,
            supports_interactive_response: false,
            supports_retraction: false,
            max_payload_bytes: None,
            content_formats: vec![
                ContentFormat::Text,
                ContentFormat::Markdown,
                ContentFormat::Html,
            ],
        }
    }

    async fn deliver(
        &self,
        _notif: &Notification,
        _delivery: &Delivery,
        _sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        Ok(DeliveryReceipt::default())
    }

    async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
        Ok(())
    }

    async fn is_available(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A migrated store, the sinks, and a router over them; the routes are each
/// test's ([`Harness::new`]: a route per sink kind for [`PERSON`]).
struct Harness {
    _dir: tempfile::TempDir,
    store: Arc<NotificationStore>,
    registry: SinkRegistry,
    router: BasicNotificationRouter,
    /// The inbox first, then every sink that is not the person's.
    sinks: Vec<Arc<Recording>>,
    chat: Arc<TestChatSessionDispatch>,
    email: Arc<TestEmailDispatch>,
    sms: Arc<TestSmsProvider>,
}

impl Harness {
    /// A route per sink kind for [`PERSON`], all fanned out to
    /// (`FanoutMode::AllMatching`).
    async fn new() -> Self {
        let harness = Self::without_routes().await;
        harness.add_routes_for(PERSON).await;
        harness
    }

    /// The store, the sinks and the router, with no route yet.
    async fn without_routes() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite:{}", dir.path().join("nr.sqlite").display());
        let options =
            SqliteConnectOptions::from_str(&url).expect("parse url").create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("pool");
        let store = Arc::new(NotificationStore::new(pool));
        store.run_migrations().await.expect("migrate");

        let chat = Arc::new(TestChatSessionDispatch::new());
        for person in [PERSON, OTHER_PERSON] {
            chat.set_active_session(
                ORG,
                person,
                Some(ActiveSession {
                    session_id: format!("{person}-manager-session"),
                    org_id: ORG.to_string(),
                    user_id: person.to_string(),
                }),
            );
        }
        let email = Arc::new(TestEmailDispatch::new());
        let sms = Arc::new(TestSmsProvider::new("test-sms"));
        let sinks = vec![
            Recording::wrap(Arc::new(WebUiInboxSink::new(store.clone()))),
            Recording::wrap(Arc::new(ChatSessionSink::new(chat.clone()))),
            Recording::wrap(Arc::new(EmailSink::new(email.clone()))),
            Recording::wrap(Arc::new(SmsSink::new(sms.clone()))),
            Recording::wrap(Arc::new(Pager)),
        ];
        let registry = SinkRegistry::new();
        for sink in &sinks {
            registry.register(sink.clone());
        }
        let router = BasicNotificationRouter::new(store.clone(), registry.clone(), ORG.to_string());
        Self {
            _dir: dir,
            store,
            registry,
            router,
            sinks,
            chat,
            email,
            sms,
        }
    }

    /// The id of the one request in [`PERSON`]'s inbox.
    async fn only_request(&self) -> uuid::Uuid {
        let rows = self
            .store
            .list_notifications(
                ORG,
                &NotificationRecipient::User(PERSON.to_string()),
                &ListNotificationsFilters::default(),
            )
            .await
            .expect("list the inbox");
        assert_eq!(rows.len(), 1, "exactly one request in the inbox: {rows:?}");
        rows[0].id
    }

    /// A route of `user`'s to each sink, matching every notification, all
    /// fanned out to (`FanoutMode::AllMatching`), the inbox first.
    async fn add_routes_for(&self, user: &str) {
        for (rank, sink) in (1..).zip(&self.sinks) {
            self.add_route(
                user,
                rank * 10,
                sink.sink_kind(),
                MatchFilter::default(),
                None,
            )
            .await;
        }
    }

    /// Store a route of `user`'s to the sink of `sink_kind`; returns its id.
    async fn add_route(
        &self,
        user: &str,
        priority: i32,
        sink_kind: SinkKind,
        match_filter: MatchFilter,
        failover: Option<FailoverChain>,
    ) -> uuid::Uuid {
        let sink_config = if sink_kind == SinkKind::Sms {
            serde_json::json!({ "to_number": "+15550100" })
        } else {
            serde_json::json!({})
        };
        self.store
            .create_route(
                ORG,
                NewNotificationRoute {
                    owner_scope: OwnerScope::User,
                    owner_id: user.to_string(),
                    name: None,
                    match_filter,
                    sink_kind,
                    sink_config,
                    priority,
                    fanout: FanoutMode::AllMatching,
                    failover,
                    enabled: true,
                },
            )
            .await
            .expect("route")
            .id
    }

    /// Serve the daemon's notification routes on a loopback port, as a caller
    /// with the person's credential (`person`) or without one.
    async fn serve(&self, person: bool) -> (String, tokio::task::JoinHandle<()>) {
        let mut app = notifications_router(NotificationApiState::new(
            self.store.clone(),
            self.registry.clone(),
        ))
        .layer(Extension(TenantId(ORG.to_string())));
        if person {
            app = app.layer(Extension(PersonCredential {
                responder: "ui:test".to_string(),
            }));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("local addr"));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (base, server)
    }
}

/// A fresh handoff URL in the shape an AMPA host or the desktop runtime hands
/// over: its last path segment is the 256-bit token that opens the session.
/// Returns the URL and the token.
fn fresh_handoff_url(path: &str) -> (String, String) {
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    (format!("https://host.example/{path}/{token}"), token)
}

/// A client for the daemon's loopback REST surface (never through a proxy).
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("client")
}

/// `GET base+path`, which must answer `200`; returns the body.
async fn get(client: &reqwest::Client, base: &str, path: &str) -> String {
    let response = client.get(format!("{base}{path}")).send().await.expect("GET");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, 200, "GET {path} answered {status}: {body}");
    body
}

/// Check that request `id`, published with handoff `url` (whose token is
/// `token`) and addressed to `recipient` in the end, reached the person alone.
/// Each sink was handed it as many times as `handed` says (a sink `handed`
/// does not name, never), and only the inbox's copies carry the URL: none of
/// the other sinks was handed, rendered or sent it. Of the reads, only those
/// made with the person's credential return it. No log line names it.
async fn assert_reaches_only_the_person(
    harness: &Harness,
    id: uuid::Uuid,
    url: &str,
    token: &str,
    recipient: &str,
    handed: &[(&str, usize)],
    log: &mut TestLog,
) {
    let names_it = |text: &str| text.contains(url) || text.contains(token);
    let times =
        |sink_id: &str| handed.iter().find(|(id, _)| *id == sink_id).map_or(0, |(_, times)| *times);
    let mut leaks: Vec<String> = Vec::new();

    // Sinks: what each one was handed, as often as its routes selected it.
    for sink in &harness.sinks {
        let copies = sink.handed(id);
        assert_eq!(
            copies.len(),
            times(sink.sink_id()),
            "how many times sink {} was handed the request",
            sink.sink_id()
        );
        for copy in &copies {
            let text = serde_json::to_string(copy).expect("serialize");
            log.record(format!("sink {} was handed: {text}", sink.sink_id()));
            if sink.sink_id() == WEBUI_INBOX_SINK_ID {
                assert!(
                    text.contains(url),
                    "control: an inbox delivery must carry the handoff URL: {text}"
                );
            } else if names_it(&text) {
                leaks.push(format!("sink {} was handed it", sink.sink_id()));
            }
        }
    }

    // What the real sinks rendered and sent: each one handed the request sent
    // it on.
    let chat = harness.chat.injected();
    let email = harness.email.sent();
    let sms = harness.sms.calls();
    for (sink_id, sent) in [
        (CHAT_SESSION_SINK_ID, chat.len()),
        (EMAIL_SINK_ID, email.len()),
        (SMS_SINK_ID, sms.len()),
    ] {
        assert_eq!(
            sent > 0,
            times(sink_id) > 0,
            "sink {sink_id} sent {sent} message(s) for the {} time(s) it was handed the request",
            times(sink_id)
        );
    }
    for message in &chat {
        log.record(format!("chat injected: {message:?}"));
        if names_it(&format!("{message:?}")) {
            leaks.push("the chat session (an agent's context) received it".to_string());
        }
    }
    for message in &email {
        log.record(format!("email sent: {message:?}"));
        if names_it(&format!("{message:?}")) {
            leaks.push("the email left the machine with it".to_string());
        }
    }
    for (to, body) in &sms {
        log.record(format!("sms to {to}: {body}"));
        if names_it(body) {
            leaks.push("the SMS left the machine with it".to_string());
        }
    }

    // Reads through the daemon's REST handlers.
    let client = http_client();
    let (plain, plain_server) = harness.serve(false).await;
    let (person, person_server) = harness.serve(true).await;
    let list = format!("/notifications?recipient_user={recipient}");
    let one = format!("/notifications/{id}");
    let deliveries = format!("/notifications/{id}/deliveries");
    let correlated = format!("/notifications/{id}/correlated");
    for path in [&list, &one, &deliveries, &correlated] {
        let body = get(&client, &plain, path).await;
        log.record(format!(
            "read without the person's credential, {path}: {body}"
        ));
        assert!(
            body.contains(&id.to_string()),
            "GET {path} must return the request: {body}"
        );
        if names_it(&body) {
            leaks.push(format!(
                "GET {path} without the person's credential returned it"
            ));
        }
    }
    for path in [&list, &one] {
        let body = get(&client, &person, path).await;
        log.record(format!("read with the person's credential, {path}: {body}"));
        assert!(
            body.contains(url),
            "control: GET {path} with the person's credential must return the handoff URL: {body}"
        );
    }
    plain_server.abort();
    person_server.abort();

    // Logs: nothing logged it, and the capture was live while the request was
    // handled (the recording sinks' lines, the control).
    let logs = CapturedLogs::global().text();
    let notification_id = id.to_string();
    assert!(
        logs.lines()
            .any(|line| line.contains(CONTROL_TARGET) && line.contains(&notification_id)),
        "control: the log capture must hold the lines logged on this request's delivery path"
    );
    let logged: Vec<&str> = logs.lines().filter(|line| names_it(line)).collect();
    if !logged.is_empty() {
        leaks.push(format!("{} log line(s) named it", logged.len()));
        for line in logged {
            log.record(format!("log line naming it: {line}"));
        }
    }

    assert!(
        leaks.is_empty(),
        "the handoff URL (a bearer secret) reached more than the person: {leaks:#?}"
    );
}

fn ampa_opts(kind: AttentionKind, url: &str) -> AmpaAttentionOpts {
    AmpaAttentionOpts {
        install_id: "mastodon-install-1".to_string(),
        adapter: "mastodon".to_string(),
        kind,
        title: "Mastodon needs you".to_string(),
        body: Some("Take over the browser to continue.".to_string()),
        body_format: ContentFormat::Markdown,
        urgency: Urgency::High,
        expect_response: false,
        response_schema: None,
        expires_in_secs: None,
        visual_handoff_url: Some(url.to_string()),
    }
}

/// The AMPA bridge's `AmpaAttention` request (here a 2FA prompt): its handoff
/// URL reaches the person's inbox and credentialed reads, and nothing else.
#[tokio::test]
async fn ampa_request_attention_handoff_url_reaches_only_the_person() {
    let _capture = CapturedLogs::global();
    let mut log = TestLog::new("ampa-request-attention-handoff-url");
    let harness = Harness::new().await;
    let (url, token) = fresh_handoff_url("screencast/ampa");

    ampa_request_human_attention(
        &harness.router,
        NotificationRecipient::User(PERSON.to_string()),
        ORG.to_string(),
        ampa_opts(AttentionKind::TwoFactor, &url),
    )
    .await
    .expect("ampa_request_human_attention");

    let id = harness.only_request().await;
    let row = harness.store.get_notification(ORG, id).await.expect("read").expect("row");
    assert_eq!(row.kind, NotificationKind::AmpaAttention);
    assert_reaches_only_the_person(
        &harness,
        id,
        &url,
        &token,
        PERSON,
        &EVERY_SINK_ONCE,
        &mut log,
    )
    .await;
}

/// `AmpaAccountFlagged`, the AMPA kind operators route through escalated
/// sinks (paging, SMS): its handoff URL reaches the person alone as well.
#[tokio::test]
async fn ampa_account_flagged_request_attention_handoff_url_reaches_only_the_person() {
    let _capture = CapturedLogs::global();
    let mut log = TestLog::new("ampa-account-flagged-request-attention-handoff-url");
    let harness = Harness::new().await;
    let (url, token) = fresh_handoff_url("screencast/ampa");

    ampa_request_human_attention(
        &harness.router,
        NotificationRecipient::User(PERSON.to_string()),
        ORG.to_string(),
        ampa_opts(AttentionKind::AccountFlagged, &url),
    )
    .await
    .expect("ampa_request_human_attention");

    let id = harness.only_request().await;
    let row = harness.store.get_notification(ORG, id).await.expect("read").expect("row");
    assert_eq!(row.kind, NotificationKind::AmpaAccountFlagged);
    assert_reaches_only_the_person(
        &harness,
        id,
        &url,
        &token,
        PERSON,
        &EVERY_SINK_ONCE,
        &mut log,
    )
    .await;
}

/// The desktop runtime's session URL, as its resolver surfaces it.
struct DesktopSession(String);

impl DesktopHandoffUrlResolver for DesktopSession {
    fn visual_handoff_url(&self) -> Option<String> {
        Some(self.0.clone())
    }
}

/// The desktop wrapper's request: the RustDesk / VNC URL its resolver
/// supplies reaches the person alone.
#[tokio::test]
async fn desktop_request_attention_handoff_url_reaches_only_the_person() {
    let _capture = CapturedLogs::global();
    let mut log = TestLog::new("desktop-request-attention-handoff-url");
    let harness = Harness::new().await;
    let (url, token) = fresh_handoff_url("rustdesk");

    desktop_request_human_attention(
        &harness.router,
        NotificationRecipient::User(PERSON.to_string()),
        ORG.to_string(),
        DesktopAttentionOpts {
            session_id: "ah-desktop:run-1".to_string(),
            script: "scripts/login.js".to_string(),
            kind: AttentionKind::TwoFactor,
            title: "Enter the 2FA code".to_string(),
            body: Some("Sent to your trusted device".to_string()),
            body_format: ContentFormat::Markdown,
            urgency: Urgency::High,
            expect_response: false,
            response_schema: None,
            expires_in_secs: None,
            visual_handoff_url: None,
        },
        Some(&DesktopSession(url.clone())),
        None,
    )
    .await
    .expect("desktop_request_human_attention");

    let id = harness.only_request().await;
    assert_reaches_only_the_person(
        &harness,
        id,
        &url,
        &token,
        PERSON,
        &EVERY_SINK_ONCE,
        &mut log,
    )
    .await;
}

/// An AMPA request that carries a handoff URL is answered by the person
/// alone, as every request of the secret channel is: an ordinary answer (an
/// adapter's, an agent's, an inline sink response) is refused, and the
/// person's answer carries a proof bound to the URL.
#[tokio::test]
async fn ampa_request_attention_with_a_handoff_url_is_answered_by_the_person_alone() {
    let mut log = TestLog::new("ampa-request-attention-answered-by-the-person");
    let harness = Harness::new().await;
    let (url, _token) = fresh_handoff_url("screencast/ampa");
    let mut opts = ampa_opts(AttentionKind::LoginExpired, &url);
    opts.expect_response = true;
    let body = build_ampa_new_notification(&NotificationRecipient::User(PERSON.to_string()), &opts);
    let published = NotificationRouter::publish(&harness.router, body).await.expect("publish");
    log.record(format!("published {}", published.id));

    let ordinary = record_response(
        &harness.store,
        &harness.registry,
        ORG,
        published.id,
        ResponsePayload::Acknowledge,
        None,
    )
    .await;
    log.record(format!("ordinary answer: {ordinary:?}"));
    assert!(
        matches!(ordinary, Err(RouterError::PersonAnswerRequired(id)) if id == published.id),
        "an ordinary answer must be refused: {ordinary:?}"
    );

    let resolved = record_person_answer(
        &harness.store,
        &harness.registry,
        ORG,
        published.id,
        ResponsePayload::Acknowledge,
        PersonAnswerVia::Inbox,
        "ui:test",
    )
    .await
    .expect("the person's answer")
    .expect("the request was open");
    assert_eq!(
        verify_person_answer(&resolved.notification, &url),
        Ok(()),
        "the person's answer carries a proof bound to the handoff URL"
    );
}

/// `AmpaAccountFlagged`, routed as operators route it: to the person's inbox,
/// with a failover chain (`ah_notification_routing::Escalator`) that escalates
/// the unanswered request to a pager and then to SMS. Each hop is handed the
/// request without its handoff URL; the inbox delivery keeps it.
#[tokio::test]
async fn ampa_account_flagged_request_attention_failover_hops_never_carry_the_handoff_url() {
    let _capture = CapturedLogs::global();
    let mut log = TestLog::new("ampa-account-flagged-request-attention-failover");
    let harness = Harness::without_routes().await;
    // The hops' routes match a kind the request is not, so the request
    // reaches their sinks only by escalating.
    let only_by_escalating = || MatchFilter {
        kind: Some(NotificationKindMatcher::AnyOf(vec![
            NotificationKind::AmpaRateLimit,
        ])),
        ..MatchFilter::default()
    };
    let chain = |next_route_id| {
        Some(FailoverChain {
            timeout_secs: 60,
            next_route_id,
            max_escalations: 2,
        })
    };
    let sms_hop = harness.add_route(PERSON, 30, SinkKind::Sms, only_by_escalating(), None).await;
    let pager_hop = harness
        .add_route(
            PERSON,
            20,
            SinkKind::Custom(PAGER_SINK_ID.to_string()),
            only_by_escalating(),
            chain(sms_hop),
        )
        .await;
    harness
        .add_route(
            PERSON,
            10,
            SinkKind::WebUiInbox,
            MatchFilter::default(),
            chain(pager_hop),
        )
        .await;
    // The registry holds the engine weakly: this test owns it.
    let escalator = Arc::new(Escalator::new(
        harness.store.clone(),
        harness.registry.clone(),
        Arc::new(RouteResolver::new(harness.store.clone())),
        Arc::new(HubPresenceTracker::new(
            InMemoryScreens::default(),
            harness.store.clone(),
            None,
        )),
        None,
    ));
    harness.registry.set_escalator(&escalator);

    let (url, token) = fresh_handoff_url("screencast/ampa");
    let mut opts = ampa_opts(AttentionKind::AccountFlagged, &url);
    // Only a request that waits for its answer escalates.
    opts.expect_response = true;
    let body = build_ampa_new_notification(&NotificationRecipient::User(PERSON.to_string()), &opts);
    let published = NotificationRouter::publish(&harness.router, body).await.expect("publish");
    assert_eq!(published.kind, NotificationKind::AmpaAccountFlagged);

    // Nobody answers: each sweep past the current hop's timeout escalates
    // once, to the pager, then to SMS.
    let mut now = chrono::Utc::now();
    for hop in 1..=2 {
        now += chrono::Duration::hours(1);
        let handled = escalator.run_once_at(now).await.expect("escalation sweep");
        log.record(format!("escalation sweep {hop}: {handled} row(s)"));
        assert_eq!(handled, 1, "sweep {hop} escalates the unanswered request");
    }

    assert_reaches_only_the_person(
        &harness,
        published.id,
        &url,
        &token,
        PERSON,
        &[
            (WEBUI_INBOX_SINK_ID, 1),
            (PAGER_SINK_ID, 1),
            (SMS_SINK_ID, 1),
        ],
        &mut log,
    )
    .await;
}

/// A request the person reassigns (from the inbox, with their credential) is
/// delivered anew through the new recipient's routes: none of those sinks is
/// handed the handoff URL either; only the new recipient's inbox delivery
/// carries it.
#[tokio::test]
async fn ampa_request_attention_reassigned_by_the_person_hands_no_other_sink_the_handoff_url() {
    let _capture = CapturedLogs::global();
    let mut log = TestLog::new("ampa-request-attention-reassigned");
    let harness = Harness::new().await;
    harness.add_routes_for(OTHER_PERSON).await;
    let (url, token) = fresh_handoff_url("screencast/ampa");
    let mut opts = ampa_opts(AttentionKind::Captcha, &url);
    // A request that waits for its answer: a completed one cannot move.
    opts.expect_response = true;
    let body = build_ampa_new_notification(&NotificationRecipient::User(PERSON.to_string()), &opts);
    let published = NotificationRouter::publish(&harness.router, body).await.expect("publish");

    let (person, person_server) = harness.serve(true).await;
    let response = http_client()
        .post(format!("{person}/notifications/{}/reassign", published.id))
        .json(&serde_json::json!({
            "recipient": NotificationRecipient::User(OTHER_PERSON.to_string()),
        }))
        .send()
        .await
        .expect("POST /reassign");
    let status = response.status();
    log.record(format!(
        "POST /reassign with the person's credential: {status}"
    ));
    assert!(
        status.is_success(),
        "the person reassigns the request: {status}"
    );
    person_server.abort();

    // Each sink was handed the request twice: through the person's routes at
    // publish, then through the new recipient's.
    let twice: Vec<(&str, usize)> = EVERY_SINK_ONCE.iter().map(|(id, _)| (*id, 2)).collect();
    assert_reaches_only_the_person(
        &harness,
        published.id,
        &url,
        &token,
        OTHER_PERSON,
        &twice,
        &mut log,
    )
    .await;
}
