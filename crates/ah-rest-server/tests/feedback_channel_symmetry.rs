// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel symmetry: a feedback request returns on the channel its task
//! arrived on (`specs/Communication-Channels.md` § "Channel Symmetry").
//!
//! Every test boots the real REST server over a real SQLite database and
//! drives it over HTTP. Three things are stand-ins:
//!
//! - **The chat platform.** Telegram stands in for "a chat channel". Its Bot
//!   API is a `wiremock` server. The channel is connected the way a user
//!   connects one — `POST /api/v1/manager/channels`, with the Bot API base URL
//!   pointed at the fake — and the server delivers through the production
//!   `TelegramChannel` and HTTP client it builds from that row, so what the
//!   test inspects is the exact HTTP an announcement or retraction puts on the
//!   wire. This is the mocking rule of
//!   `docs/contributors/Designing-Automated-Tests.md` § "Mocking Third-Party
//!   External Services": mock only the third-party platform.
//! - **The second executor** in the remote case, an in-process
//!   [`ExecutorPullClient`] registered in the server's executor router — the
//!   established in-test executor of `session_diff_executor_routing.rs`. It
//!   answers `ReadSessionFile` from the files "its" agent wrote, which is the
//!   only part of an executor this behaviour touches.
//!
//! - **The provider-native image launcher** in the hand-off case
//!   ([`HandoffTargetLauncher`]): it reports a second, real Agent Harbor
//!   server as the launched environment's access point instead of starting a
//!   container around it. Everything after the launch — the hand-off request,
//!   the remote task, the relay of its feedback — runs for real.
//!
//! The launcher, the tray and the WebUI are Agent Harbor's own surfaces; they
//! read their deliveries from the server's per-channel feed
//! (`GET /api/v1/feedback-deliveries`), which the tests read the same way. The
//! tray's rendering of that feed runs for real in
//! `electron-app/src/main/__tests__/tray-activity.test.ts`, against the feeds
//! this file records in `tests/fixtures/feedback-channels/` (`tray-feed.json`,
//! and `tray-derived-feed.json` for a request about a derived mockup).

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_executor_control_proto::{
    PullRpcError, PullRpcRequest, PullRpcResponse, SessionFilePayload,
};
use ah_local_db::{
    RecordLayer4BranchStartingPointArtifactParams, StartingPointStore, TenantContext,
};
use ah_rest_api_contract::{
    ChannelCapability, ChannelOrigin, CreateTaskRequest, FeedbackDeliveryMode,
    FeedbackDeliveryState, FeedbackRetraction, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, builtin_channel,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    executor::{RestClientRemoteRestTaskDispatcher, TaskExecutor},
    executor_presence::{ExecutorPresenceRegistry, PresenceConfig},
    executor_routing::{
        ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
    },
    feedback_channels::FeedbackDeliveryContext,
    feedback_relay::HandoffFeedbackRelay,
    models::{DatabaseSessionStore, SessionStore},
    starting_point_image_launcher::{
        ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest,
        ProviderNativeImageLauncher,
    },
    state::AppState,
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path_regex},
};

/// Public origin the server mints links against, so links are deterministic.
const PUBLIC_BASE_URL: &str = "http://ah.test";
const TELEGRAM_TOKEN: &str = "123456:symmetry-test-token";
/// The chat and message the Telegram-originated task arrived on.
const TELEGRAM_CHAT: &str = "-1007770001";
const TELEGRAM_THREAD: &str = "55";
/// The `message_id` the fake Bot API assigns to every sent message.
const TELEGRAM_SENT_MESSAGE_ID: i64 = 7001;
/// Where the tray's recorded feed lives (shared with the Electron test).
const TRAY_FEED_FIXTURE: &str = "tests/fixtures/feedback-channels/tray-feed.json";
/// Where the launcher's recorded feed lives (shared with the Electron test of
/// the app's launcher feed consumer).
const LAUNCHER_FEED_FIXTURE: &str = "tests/fixtures/feedback-channels/launcher-feed.json";
/// Where the tray's recorded feed for a request about a derived mockup lives
/// (shared with the Electron test of the tray's disclaimer).
const TRAY_DERIVED_FEED_FIXTURE: &str = "tests/fixtures/feedback-channels/tray-derived-feed.json";

/// A 2x1 RGBA PNG, standing in for a mockup.
const FIXTURE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0xf4, 0x22, 0x7f,
    0x8a, 0x00, 0x00, 0x00, 0x0e, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x42, 0xff, 0x01, 0x0f, 0xf9, 0x03, 0xfd, 0x85, 0x11, 0x99, 0x76, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

// =============================================================================
// Logging (one file per test; path printed only on failure)
// =============================================================================

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-feedback-symmetry-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

// =============================================================================
// Harness
// =============================================================================

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
    http: reqwest::Client,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }

    /// Create a task over HTTP that arrived on `origin` (`None`: the REST
    /// API default). Returns `(task_id, session_id)`.
    async fn create_task(
        &self,
        workspace: &Path,
        origin: Option<ChannelOrigin>,
    ) -> anyhow::Result<(String, String)> {
        let client = RestClient::from_url(&self.base_url, AuthConfig::default())?;
        let task = client.create_task(&task_request(workspace, origin)).await?;
        let session_id = task.session_ids.first().cloned().expect("session id");
        Ok((task.task_id, session_id))
    }

    async fn create_feedback(&self, task_id: &str, body: Value) -> anyhow::Result<Value> {
        let response = self
            .http
            .post(format!("{}/api/v1/tasks/{task_id}/feedback", self.base_url))
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        assert_eq!(status, StatusCode::OK, "create feedback body={text}");
        Ok(serde_json::from_str(&text)?)
    }

    async fn get_feedback(&self, task_id: &str, feedback_id: &str) -> anyhow::Result<Value> {
        let response = self
            .http
            .get(format!(
                "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}",
                self.base_url
            ))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(response.json().await?)
    }

    async fn withdraw(&self, task_id: &str, feedback_id: &str) -> anyhow::Result<Value> {
        let response = self
            .http
            .delete(format!(
                "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}",
                self.base_url
            ))
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        assert_eq!(status, StatusCode::OK, "withdraw body={text}");
        Ok(serde_json::from_str(&text)?)
    }

    /// The feed one of Agent Harbor's own surfaces reads.
    async fn feed(&self, channel: &str) -> anyhow::Result<Value> {
        let response = self
            .http
            .get(format!(
                "{}/api/v1/feedback-deliveries?channel={channel}",
                self.base_url
            ))
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        assert_eq!(status, StatusCode::OK, "feed body={text}");
        Ok(serde_json::from_str(&text)?)
    }

    /// Connect a Telegram bot for the tenant the way a user does, with its Bot
    /// API pointed at the fake. Done after the server started, so delivery
    /// must use the tenant's channels as they are now, not a startup snapshot.
    async fn connect_telegram(&self, telegram: &MockServer) -> anyhow::Result<()> {
        let response = self
            .http
            .post(format!("{}/api/v1/manager/channels", self.base_url))
            .json(&json!({
                "channel_type": "telegram",
                "config": {
                    "bot_token": TELEGRAM_TOKEN,
                    "chat_id": TELEGRAM_CHAT,
                    "base_url": telegram.uri(),
                }
            }))
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        assert_eq!(status, StatusCode::OK, "connect telegram body={text}");
        Ok(())
    }

    /// Feedback ids on a surface's feed.
    async fn feed_ids(&self, channel: &str) -> anyhow::Result<Vec<String>> {
        let feed = self.feed(channel).await?;
        Ok(feed["items"]
            .as_array()
            .expect("feed items")
            .iter()
            .map(|item| item["feedbackId"].as_str().expect("feedback id").to_string())
            .collect())
    }

    async fn put_content(
        &self,
        task_id: &str,
        feedback_id: &str,
        path: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> anyhow::Result<()> {
        let response = self
            .http
            .put(format!(
                "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}/content/{path}",
                self.base_url
            ))
            .header("content-type", content_type)
            .body(bytes)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "upload {path}");
        Ok(())
    }

    async fn get_content(
        &self,
        task_id: &str,
        feedback_id: &str,
        path: &str,
    ) -> anyhow::Result<reqwest::Response> {
        Ok(self
            .http
            .get(format!(
                "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}/content/{path}",
                self.base_url
            ))
            .send()
            .await?)
    }
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Server state over a per-test SQLite file, with links minted against
/// [`PUBLIC_BASE_URL`].
async fn server_state(temp: &Path) -> anyhow::Result<AppState> {
    server_state_at(temp, PUBLIC_BASE_URL).await
}

/// [`server_state`] for a server whose links are minted against
/// `public_base_url` (the hand-off test runs two servers and tells their links
/// apart by origin).
async fn server_state_at(temp: &Path, public_base_url: &str) -> anyhow::Result<AppState> {
    // A master key on disk, as production keeps one, so the channel tokens a
    // test connects are still readable by a server restarted over the same
    // database (the ephemeral default key dies with the process).
    let master_key = temp.join("token-master.key");
    if !master_key.exists() {
        fs::write(&master_key, "7".repeat(64))?;
    }
    let config = ServerConfig {
        token_encryption_key_path: Some(master_key),
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        public_base_url: Some(public_base_url.to_string()),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "read-only dependencies start no task execution"
    );
    Ok(state)
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok(RunningServer {
        base_url,
        handle,
        http: reqwest::Client::new(),
    })
}

/// The fake Telegram Bot API: `sendMessage` answers with a fixed message id,
/// `deleteMessage` succeeds.
async fn fake_telegram() -> MockServer {
    let telegram = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/bot.*/sendMessage$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": {
                "message_id": TELEGRAM_SENT_MESSAGE_ID,
                "chat": { "id": TELEGRAM_CHAT.parse::<i64>().expect("numeric chat") },
                "date": 1_700_000_000_i64
            }
        })))
        .mount(&telegram)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/bot.*/deleteMessage$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": true })),
        )
        .mount(&telegram)
        .await;
    telegram
}

/// JSON bodies of every Bot API call of `bot_method` the fake received.
async fn telegram_calls(telegram: &MockServer, bot_method: &str) -> Vec<Value> {
    telegram
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path().ends_with(&format!("/{bot_method}")))
        .map(|request| serde_json::from_slice(&request.body).expect("Bot API body is JSON"))
        .collect()
}

fn telegram_origin() -> ChannelOrigin {
    ChannelOrigin {
        channel: "telegram".to_string(),
        conversation_id: Some(TELEGRAM_CHAT.to_string()),
        thread_id: Some(TELEGRAM_THREAD.to_string()),
    }
}

fn task_request(workspace: &Path, origin: Option<ChannelOrigin>) -> CreateTaskRequest {
    CreateTaskRequest {
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "design the checkout screen".to_string(),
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
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: HashMap::new(),
        origin,
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        sub_session_launch: None,
    }
}

/// A plain question: needs nothing but a place to answer.
fn plain_question() -> Value {
    json!({ "type": "question", "question": "Should the checkout keep a guest option?" })
}

/// An annotated question: one mockup image the user can draw on.
fn annotated_question() -> Value {
    json!({
        "type": "question",
        "question": "Is this the checkout you had in mind?",
        "attachments": [{
            "id": "checkout",
            "type": "image",
            "src": "assets/checkout.png",
            "width": 640,
            "height": 360
        }]
    })
}

/// The richest request there is: a variant comparison of three annotatable
/// mockups, each with a live HTML preview, over an interactive page.
fn variant_comparison() -> Value {
    let candidate = |id: &str, label: &str| {
        json!({
            "id": id,
            "label": label,
            "attachments": [
                { "id": format!("layout-{id}"), "type": "image", "src": format!("assets/{id}.png"), "width": 640, "height": 360 },
                { "id": format!("preview-{id}"), "type": "url", "src": format!("previews/{id}/"), "width": 1280, "height": 800 }
            ]
        })
    };
    json!({
        "type": "options",
        "question": "Which checkout layout should we build?",
        "contentDir": "comparison",
        "options": [
            candidate("a", "Single page"),
            candidate("b", "Stepper"),
            candidate("c", "Drawer")
        ]
    })
}

fn delivery(body: &Value) -> &Value {
    let delivery = &body["delivery"];
    assert!(delivery.is_object(), "no delivery recorded: {body}");
    delivery
}

fn capabilities(value: &Value) -> Vec<ChannelCapability> {
    serde_json::from_value(value.clone()).expect("capability list")
}

fn link_for(task_id: &str, feedback_id: &str) -> String {
    format!("{PUBLIC_BASE_URL}/tasks/{task_id}?feedback={feedback_id}")
}

fn id_of(body: &Value) -> String {
    body["id"].as_str().expect("feedback id").to_string()
}

// =============================================================================
// Tests
// =============================================================================

/// Tasks started from the launcher, the WebUI and a chat channel each receive
/// their feedback request on that same channel.
///
/// One question is raised by three tasks that arrived on three channels. The
/// launcher's request is on the launcher's feed and nowhere else; the WebUI's
/// on the WebUI's; the Telegram task's is posted to the chat it came from,
/// threaded under the message that started it, and on no Agent Harbor
/// surface. Exactly one message reaches Telegram. Fails if routing picks the
/// richest surface instead of the originating one, which delivers the
/// question where the user is not looking.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn test_a_request_returns_on_the_channel_the_task_arrived_on() -> anyhow::Result<()> {
    let mut log = TestLog::new("returns-on-origin");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let telegram = fake_telegram().await;
    let server = start_server(server_state(temp.path()).await?).await?;
    server.connect_telegram(&telegram).await?;

    let mut raised = HashMap::new();
    for (name, origin) in [
        (
            "launcher",
            ChannelOrigin::surface(builtin_channel::LAUNCHER),
        ),
        ("webui", ChannelOrigin::surface(builtin_channel::WEBUI)),
        ("telegram", telegram_origin()),
    ] {
        let (task_id, _) = server.create_task(&workspace, Some(origin.clone())).await?;
        let created = server.create_feedback(&task_id, plain_question()).await?;
        log.record(format!("{name}: created={created}"));
        assert_eq!(
            serde_json::from_value::<ChannelOrigin>(created["origin"].clone())?,
            origin,
            "{name}: the request records its task's origin"
        );
        assert_eq!(
            delivery(&created)["channel"],
            name,
            "{name}: delivered on its origin"
        );
        assert_eq!(
            delivery(&created)["state"],
            "delivered",
            "{name}: {created}"
        );
        raised.insert(name, (task_id, id_of(&created)));
    }

    // Each Agent Harbor surface carries exactly its own task's request.
    let surfaces = [
        builtin_channel::LAUNCHER,
        builtin_channel::WEBUI,
        builtin_channel::TRAY,
        builtin_channel::CLI,
    ];
    for surface in surfaces {
        let ids = server.feed_ids(surface).await?;
        log.record(format!("feed {surface}: {ids:?}"));
        let expected: Vec<String> =
            raised.get(surface).map(|(_, fid)| vec![fid.clone()]).unwrap_or_default();
        assert_eq!(
            ids, expected,
            "{surface} must carry only the requests that arrived on it"
        );
    }

    // The chat-originated request went back to that chat, under the message
    // that started the task, and nothing else went to Telegram.
    let sent = telegram_calls(&telegram, "sendMessage").await;
    log.record(format!("telegram sendMessage: {sent:?}"));
    assert_eq!(
        sent.len(),
        1,
        "exactly the Telegram task's request reaches Telegram"
    );
    let (telegram_task, telegram_fid) = &raised["telegram"];
    assert_eq!(sent[0]["chat_id"], TELEGRAM_CHAT);
    assert_eq!(
        sent[0]["reply_to_message_id"],
        TELEGRAM_THREAD.parse::<i64>()?
    );
    let text = sent[0]["text"].as_str().expect("message text");
    assert!(
        text.contains("Should the checkout keep a guest option?"),
        "{text}"
    );
    assert!(
        text.contains(&link_for(telegram_task, telegram_fid)),
        "{text}"
    );
    for other in ["launcher", "webui"] {
        let (task, fid) = &raised[other];
        assert!(
            !text.contains(&link_for(task, fid)),
            "the {other} request must not be posted to Telegram"
        );
    }
    let stored = server.get_feedback(telegram_task, telegram_fid).await?;
    assert_eq!(
        delivery(&stored)["platformMessageId"],
        TELEGRAM_SENT_MESSAGE_ID.to_string(),
        "the platform's message id is kept for retraction"
    );

    server.stop().await;
    Ok(())
}

/// A channel that cannot support annotation reports so, and an annotated
/// request routed there is announced with a link rather than silently
/// flattened.
///
/// The CLI renders Markdown and takes answers in place, so a plain question
/// is served on it in full; the same task's annotated question needs a
/// drawing surface the terminal does not have and is announced instead, with
/// `annotation` among the unmet capabilities and a link to the task page. On
/// Telegram — rich content, no drawing — the posted text names what is
/// missing and links to the request, and carries no reduced version of it
/// (no attachment). The WebUI serves the same annotated request in full.
/// Fails if deliverability is guessed, or if degradation is silent.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn test_annotation_is_a_modelled_channel_capability() -> anyhow::Result<()> {
    let mut log = TestLog::new("annotation-capability");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let telegram = fake_telegram().await;
    let server = start_server(server_state(temp.path()).await?).await?;
    server.connect_telegram(&telegram).await?;

    // The CLI: the plain question is served, the annotated one is announced.
    let (cli_task, _) = server
        .create_task(
            &workspace,
            Some(ChannelOrigin::surface(builtin_channel::CLI)),
        )
        .await?;
    let plain = server.create_feedback(&cli_task, plain_question()).await?;
    log.record(format!("cli plain={plain}"));
    assert_eq!(delivery(&plain)["mode"], "request", "{plain}");
    assert!(capabilities(&delivery(&plain)["unmet"]).is_empty());

    let annotated = server.create_feedback(&cli_task, annotated_question()).await?;
    log.record(format!("cli annotated={annotated}"));
    let cli_delivery = delivery(&annotated);
    assert_eq!(cli_delivery["mode"], "announcement", "{annotated}");
    assert!(capabilities(&cli_delivery["needs"]).contains(&ChannelCapability::Annotation));
    let unmet = capabilities(&cli_delivery["unmet"]);
    assert!(
        unmet.contains(&ChannelCapability::Annotation),
        "unmet={unmet:?}"
    );
    assert!(
        !unmet.contains(&ChannelCapability::InlineReply),
        "the CLI can take answers; only what it cannot show is unmet: {unmet:?}"
    );
    let annotated_id = id_of(&annotated);
    assert_eq!(cli_delivery["link"], link_for(&cli_task, &annotated_id));
    // The announcement is what the CLI surface shows: on its feed, with the
    // link, in announcement mode.
    let cli_feed = server.feed(builtin_channel::CLI).await?;
    let feed_item = cli_feed["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["feedbackId"] == annotated_id.as_str())
        .expect("the announcement is on the CLI feed")
        .clone();
    assert_eq!(feed_item["delivery"]["mode"], "announcement");
    assert_eq!(
        feed_item["delivery"]["link"],
        link_for(&cli_task, &annotated_id)
    );

    // Telegram: announced in text that names the gap and links out.
    let (chat_task, _) = server.create_task(&workspace, Some(telegram_origin())).await?;
    let chat = server.create_feedback(&chat_task, annotated_question()).await?;
    log.record(format!("telegram annotated={chat}"));
    let chat_delivery = delivery(&chat);
    assert_eq!(chat_delivery["mode"], "announcement");
    assert!(capabilities(&chat_delivery["unmet"]).contains(&ChannelCapability::Annotation));
    let sent = telegram_calls(&telegram, "sendMessage").await;
    log.record(format!("telegram sendMessage: {sent:?}"));
    assert_eq!(sent.len(), 1);
    let text = sent[0]["text"].as_str().expect("text");
    assert!(
        text.contains("drawing on the design"),
        "the gap is named: {text}"
    );
    assert!(
        text.contains(&link_for(&chat_task, &id_of(&chat))),
        "{text}"
    );
    assert!(
        !text.contains("assets/checkout.png"),
        "the announcement must not pass off a reduced request as the request: {text}"
    );

    // The WebUI has a drawing surface: the same request is served in full.
    let (webui_task, _) = server
        .create_task(
            &workspace,
            Some(ChannelOrigin::surface(builtin_channel::WEBUI)),
        )
        .await?;
    let served = server.create_feedback(&webui_task, annotated_question()).await?;
    log.record(format!("webui annotated={served}"));
    assert_eq!(delivery(&served)["mode"], "request");
    assert!(capabilities(&delivery(&served)["unmet"]).is_empty());

    server.stop().await;
    Ok(())
}

/// A request originating at the keyboard-shortcut prompt box is served with
/// interactive HTML, annotation and variant comparison.
///
/// The richest request there is — a variant comparison of three annotatable
/// mockups with live previews over an interactive page — is raised by a task
/// that arrived on the launcher. It is delivered as the request itself, with
/// nothing unmet, on the launcher's feed (which the Agent Harbor app renders
/// with the shared feedback renderer). The surface then does what was asked
/// of it: the interactive page is served sandboxed, and an answer marking
/// two candidates comes back attributed per candidate. The same request from
/// the tray is only announced, so the launcher's treatment is earned by its
/// capabilities, not a default. Fails if the dominant entry point is treated
/// as a lowest-common-denominator channel.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Slint-Tier1-Launcher-PRD.md
#[tokio::test(flavor = "multi_thread")]
async fn test_a_launcher_request_gets_the_richest_surface() -> anyhow::Result<()> {
    let mut log = TestLog::new("launcher-richest");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let server = start_server(server_state(temp.path()).await?).await?;

    let (task_id, _) = server
        .create_task(
            &workspace,
            Some(ChannelOrigin::surface(builtin_channel::LAUNCHER)),
        )
        .await?;
    let created = server.create_feedback(&task_id, variant_comparison()).await?;
    log.record(format!("launcher created={created}"));
    let launcher_delivery = delivery(&created);
    assert_eq!(launcher_delivery["channel"], builtin_channel::LAUNCHER);
    assert_eq!(launcher_delivery["mode"], "request", "{created}");
    let needs = capabilities(&launcher_delivery["needs"]);
    for capability in [
        ChannelCapability::InteractiveHtml,
        ChannelCapability::Annotation,
        ChannelCapability::VariantComparison,
    ] {
        assert!(
            needs.contains(&capability),
            "{capability:?} is needed: {needs:?}"
        );
    }
    assert!(
        capabilities(&launcher_delivery["unmet"]).is_empty(),
        "the launcher serves the richest request in full: {created}"
    );
    let feedback_id = id_of(&created);
    let feed = server.feed(builtin_channel::LAUNCHER).await?;
    log.record(format!("launcher feed={feed}"));
    let item = &feed["items"][0];
    assert_eq!(item["feedbackId"], feedback_id.as_str());
    assert_eq!(item["type"], "options");
    assert_eq!(item["delivery"]["mode"], "request");
    // Record the launcher's feed for the Electron app, which polls it and
    // opens each request in its window.
    check_feed_fixture(
        LAUNCHER_FEED_FIXTURE,
        &normalize_feed(&feed, &task_id, &feedback_id),
        &mut log,
    );

    // Interactive HTML: the agent's page is served, sandboxed.
    let content_link = created["links"]["content"].as_str().expect("content link").to_string();
    server
        .put_content(
            &task_id,
            &feedback_id,
            "index.html",
            "text/html",
            b"<!doctype html><title>compare</title><script src=\"/api/v1/feedback-client.js\"></script>"
                .to_vec(),
        )
        .await?;
    let page = server.http.get(format!("{}{content_link}", server.base_url)).send().await?;
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(csp.contains("sandbox allow-scripts"), "csp={csp}");
    assert!(page.text().await?.contains("feedback-client.js"));

    // Annotation and variant comparison: marks on two candidates come back
    // attributed to those candidates, with one preference.
    let response = server
        .http
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}/respond",
            server.base_url
        ))
        .json(&json!({
            "response": {
                "selectedOptions": ["b"],
                "annotations": [
                    { "attachmentId": "layout-b", "mark": { "kind": "rectangle", "from": { "x": 0.1, "y": 0.1 }, "to": { "x": 0.4, "y": 0.3 } }, "comment": "Stepper is too tall" },
                    { "attachmentId": "preview-c", "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } }, "comment": "Never this drawer" }
                ]
            }
        }))
        .send()
        .await?;
    let status = response.status();
    let answered: Value = response.json().await?;
    log.record(format!("respond status={status} body={answered}"));
    assert_eq!(status, StatusCode::OK, "{answered}");
    let marks = answered["response"]["annotations"].as_array().expect("annotations").clone();
    let owners: Vec<(&str, &str)> = marks
        .iter()
        .map(|mark| {
            (
                mark["attachmentId"].as_str().expect("target"),
                mark["optionId"].as_str().expect("owner"),
            )
        })
        .collect();
    assert_eq!(owners, vec![("layout-b", "b"), ("preview-c", "c")]);

    // The tray, for contrast: the same request is only announced there.
    let (tray_task, _) = server
        .create_task(
            &workspace,
            Some(ChannelOrigin::surface(builtin_channel::TRAY)),
        )
        .await?;
    let announced = server.create_feedback(&tray_task, variant_comparison()).await?;
    log.record(format!("tray created={announced}"));
    assert_eq!(delivery(&announced)["mode"], "announcement");
    assert_eq!(
        capabilities(&delivery(&announced)["unmet"]),
        capabilities(&delivery(&announced)["needs"]),
        "the tray can serve none of it"
    );

    server.stop().await;
    Ok(())
}

/// The second, in-test executor: serves `ReadSessionFile` from the files its
/// agent wrote in its own workspace, and records every call.
struct RemoteExecutor {
    executor_session_id: String,
    files: HashMap<String, Vec<u8>>,
    calls: tokio::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl ExecutorPullClient for RemoteExecutor {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        match request {
            PullRpcRequest::ReadSessionFile { session_id, path } => {
                self.calls.lock().await.push((session_id.clone(), path.clone()));
                if session_id != self.executor_session_id {
                    return Ok(PullRpcResponse::Error(PullRpcError::not_found(format!(
                        "no session {session_id} on this executor"
                    ))));
                }
                match self.files.get(&path) {
                    Some(bytes) => Ok(PullRpcResponse::SessionFile(SessionFilePayload {
                        session_id,
                        path,
                        snapshot_id: "executor-live".to_string(),
                        content_type: "application/octet-stream".to_string(),
                        size_bytes: bytes.len() as u64,
                        bytes_b64: B64.encode(bytes),
                    })),
                    None => Ok(PullRpcResponse::Error(PullRpcError::not_found(format!(
                        "no file {path} in the session workspace"
                    )))),
                }
            }
            other => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                format!(
                    "the feedback test executor only reads session files, not {}",
                    other.method_name()
                ),
            ))),
        }
    }
}

/// A session on another executor raises a request and it arrives on the
/// originating channel with its content reachable.
///
/// The task arrived on the launcher; its session runs on a second executor
/// whose workspace path does not exist on this server. The agent there raises
/// a request whose attachments are one file it wrote in its own workspace and
/// one it uploaded. The request is delivered on the launcher's feed with a
/// link to this server, and both files are served by this server: the upload
/// from the server-held store, the other read through the executor under the
/// executor's own session id. Nothing is written under the executor's
/// workspace path on this machine. Fails if delivery works only for a local
/// session, which is the case the client-server-executor plumbing exists to
/// handle.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn test_a_request_from_a_remote_executor_reaches_the_local_user() -> anyhow::Result<()> {
    let mut log = TestLog::new("remote-executor");
    let temp = tempfile::tempdir()?;
    // The executor's workspace: a path on the executor, not on this server.
    let executor_workspace = temp.path().join("on-the-executor-only").join("workspace");
    let mut state = server_state(temp.path()).await?;
    let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::default()));
    state.executor_presence = presence.clone();
    let router = Arc::new(StaticExecutorRouter::new());
    state.executor_session_router = Some(router.clone() as Arc<dyn ExecutorSessionRouter>);
    let server = start_server(state).await?;

    let (task_id, session_id) = server
        .create_task(
            &executor_workspace,
            Some(ChannelOrigin::surface(builtin_channel::LAUNCHER)),
        )
        .await?;

    // The agent on the executor raises the request (the feedback id is the
    // server's, so the executor's files are keyed after creation).
    let created = server
        .create_feedback(
            &task_id,
            json!({
                "type": "question",
                "question": "Does this match the running app?",
                "sessionId": session_id,
                "attachments": [
                    { "id": "written", "type": "image", "src": "assets/written-on-executor.png" },
                    { "id": "uploaded", "type": "image", "src": "assets/uploaded.png" }
                ]
            }),
        )
        .await?;
    log.record(format!("created={created}"));
    let feedback_id = id_of(&created);

    let executor_session_id = format!("executor-side-{session_id}");
    let written: Vec<u8> = FIXTURE_PNG.iter().rev().copied().collect();
    let executor = Arc::new(RemoteExecutor {
        executor_session_id: executor_session_id.clone(),
        files: HashMap::from([(
            format!(".ah/feedback/{task_id}/{feedback_id}/assets/written-on-executor.png"),
            written.clone(),
        )]),
        calls: tokio::sync::Mutex::new(Vec::new()),
    });
    router
        .set_executor_route_alias(
            session_id.clone(),
            executor_session_id.clone(),
            "executor-remote",
            executor.clone() as Arc<dyn ExecutorPullClient>,
        )
        .await;
    presence.register("executor-remote", "executor-remote", Instant::now()).await;

    // Delivered on the originating channel, linking to this server.
    let launcher_delivery = delivery(&created);
    assert_eq!(launcher_delivery["channel"], builtin_channel::LAUNCHER);
    assert_eq!(launcher_delivery["state"], "delivered");
    assert_eq!(launcher_delivery["link"], link_for(&task_id, &feedback_id));
    assert_eq!(
        server.feed_ids(builtin_channel::LAUNCHER).await?,
        vec![feedback_id.clone()]
    );

    // The REST-upload path (Agent-Feedback § "Upload content files").
    server
        .put_content(
            &task_id,
            &feedback_id,
            "assets/uploaded.png",
            "image/png",
            FIXTURE_PNG.to_vec(),
        )
        .await?;
    let uploaded = server.get_content(&task_id, &feedback_id, "assets/uploaded.png").await?;
    assert_eq!(uploaded.status(), StatusCode::OK);
    assert_eq!(uploaded.bytes().await?.as_ref(), FIXTURE_PNG);

    // The filesystem-direct path, on the executor: read through it.
    let from_executor = server
        .get_content(&task_id, &feedback_id, "assets/written-on-executor.png")
        .await?;
    assert_eq!(from_executor.status(), StatusCode::OK);
    assert_eq!(
        from_executor.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("image/png"),
        "the content type comes from the server's table, not the executor"
    );
    assert!(
        from_executor
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|csp| csp.contains("sandbox allow-scripts")),
        "executor content gets the same CSP"
    );
    assert_eq!(from_executor.bytes().await?.as_ref(), written.as_slice());
    let calls = executor.calls.lock().await.clone();
    log.record(format!("executor calls={calls:?}"));
    assert_eq!(
        calls,
        vec![(
            executor_session_id.clone(),
            format!(".ah/feedback/{task_id}/{feedback_id}/assets/written-on-executor.png")
        )],
        "only the file missing locally is read, under the executor's session id"
    );

    // A file that exists nowhere is a 404, not an executor error.
    let missing = server.get_content(&task_id, &feedback_id, "assets/absent.png").await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    assert!(
        !executor_workspace.exists(),
        "nothing may be written under the executor's workspace path on this server"
    );

    server.stop().await;
    Ok(())
}

/// Normalize a surface feed for the cross-language fixture: ids and times are
/// replaced by stable placeholders, everything else is kept verbatim.
fn normalize_feed(feed: &Value, task_id: &str, feedback_id: &str) -> Value {
    // Replace only whole values (and the link's query), so a short numeric
    // feedback id cannot rewrite unrelated digits.
    let text = serde_json::to_string(feed).expect("feed serializes");
    let text = text
        .replace(task_id, "TASK_ID")
        .replace(
            &format!("\"feedbackId\":\"{feedback_id}\""),
            "\"feedbackId\":\"FEEDBACK_ID\"",
        )
        .replace(
            &format!("feedback={feedback_id}\""),
            "feedback=FEEDBACK_ID\"",
        );
    let mut value: Value = serde_json::from_str(&text).expect("feed parses");
    for item in value["items"].as_array_mut().into_iter().flatten() {
        for key in ["deliveredAt", "retractedAt"] {
            if item["delivery"].get(key).is_some() {
                item["delivery"][key] = Value::String(format!("<{key}>"));
            }
        }
    }
    value
}

/// Compare `actual` with the committed feed fixture at `fixture`
/// (repository-relative), or rewrite it when `AH_UPDATE_FIXTURES=1`.
fn check_feed_fixture(fixture: &str, actual: &Value, log: &mut TestLog) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(fixture);
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(actual).expect("render")
    );
    if std::env::var("AH_UPDATE_FIXTURES").as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().expect("fixture dir")).expect("create fixture dir");
        fs::write(&path, &rendered).expect("write fixture");
        return;
    }
    let committed = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "read {}: {error} (AH_UPDATE_FIXTURES=1 regenerates it)",
            path.display()
        )
    });
    log.record(format!("feed actual={rendered}"));
    assert_eq!(
        serde_json::from_str::<Value>(&committed).expect("fixture is JSON"),
        *actual,
        "the served feed drifted from {fixture}, which the Electron app's feed tests consume; \
         rerun with AH_UPDATE_FIXTURES=1 and update the app if the change is intended"
    );
}

/// Withdrawing a pending request removes its announcement from whichever
/// channel delivered it.
///
/// An annotated request is announced on the tray and another on Telegram;
/// both are withdrawn. The Telegram announcement is deleted — a
/// `deleteMessage` for the exact message the announcement became — and the
/// tray's feed reports its announcement as retracted, so the tray removes
/// it. The tray feed before and after is recorded for the Electron tray test.
/// Withdrawing again changes nothing on either channel. Fails if a user can
/// act on an announcement for a request that no longer exists.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn test_withdrawal_retracts_the_announcement_that_carried_it() -> anyhow::Result<()> {
    let mut log = TestLog::new("withdrawal-retracts");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let telegram = fake_telegram().await;
    let server = start_server(server_state(temp.path()).await?).await?;
    server.connect_telegram(&telegram).await?;

    // The tray: announced, then retracted from its feed.
    let (tray_task, _) = server
        .create_task(
            &workspace,
            Some(ChannelOrigin::surface(builtin_channel::TRAY)),
        )
        .await?;
    let tray_request = server.create_feedback(&tray_task, annotated_question()).await?;
    let tray_fid = id_of(&tray_request);
    assert_eq!(delivery(&tray_request)["mode"], "announcement");
    let announced_feed = server.feed(builtin_channel::TRAY).await?;
    log.record(format!("tray feed announced={announced_feed}"));
    assert_eq!(announced_feed["items"][0]["delivery"]["state"], "delivered");

    // Telegram: announced, then deleted.
    let (chat_task, _) = server.create_task(&workspace, Some(telegram_origin())).await?;
    let chat_request = server.create_feedback(&chat_task, annotated_question()).await?;
    let chat_fid = id_of(&chat_request);
    assert_eq!(delivery(&chat_request)["state"], "delivered");
    assert!(telegram_calls(&telegram, "deleteMessage").await.is_empty());

    for (task, fid) in [(&tray_task, &tray_fid), (&chat_task, &chat_fid)] {
        let withdrawn = server.withdraw(task, fid).await?;
        log.record(format!("withdrawn={withdrawn}"));
        assert_eq!(withdrawn["status"], "withdrawn");
    }

    let deleted = telegram_calls(&telegram, "deleteMessage").await;
    log.record(format!("telegram deleteMessage: {deleted:?}"));
    assert_eq!(
        deleted,
        vec![json!({ "chat_id": TELEGRAM_CHAT, "message_id": TELEGRAM_SENT_MESSAGE_ID })],
        "the exact announcement message is deleted from the chat it was posted in"
    );
    let chat_after = server.get_feedback(&chat_task, &chat_fid).await?;
    assert_eq!(delivery(&chat_after)["state"], "retracted", "{chat_after}");
    assert_eq!(delivery(&chat_after)["retraction"], "deleted");

    let retracted_feed = server.feed(builtin_channel::TRAY).await?;
    log.record(format!("tray feed retracted={retracted_feed}"));
    let items = retracted_feed["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "the retraction itself is on the feed");
    assert_eq!(items[0]["status"], "withdrawn");
    let retracted: ah_rest_api_contract::FeedbackChannelDelivery =
        serde_json::from_value(items[0]["delivery"].clone())?;
    assert_eq!(retracted.state, FeedbackDeliveryState::Retracted);
    assert_eq!(retracted.retraction, Some(FeedbackRetraction::Feed));
    assert_eq!(retracted.mode, FeedbackDeliveryMode::Announcement);
    assert!(retracted.retracted_at.is_some());

    // Withdrawal is not repeatable and retracts nothing twice.
    let again = server
        .http
        .delete(format!(
            "{}/api/v1/tasks/{chat_task}/feedback/{chat_fid}",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
    assert_eq!(telegram_calls(&telegram, "deleteMessage").await.len(), 1);

    // Record the tray's view for the Electron tray test.
    check_feed_fixture(
        TRAY_FEED_FIXTURE,
        &json!({
            "announced": normalize_feed(&announced_feed, &tray_task, &tray_fid),
            "retracted": normalize_feed(&retracted_feed, &tray_task, &tray_fid),
        }),
        &mut log,
    );

    server.stop().await;
    Ok(())
}

/// A request about a mockup derived from the user's own product is announced
/// with the mockup's disclaimer on every channel, the tray included.
///
/// The request is the forgetful agent's: its mockup names the captured screen
/// it was built from and sets no derived marker, which the capture link
/// implies. On the tray, which cannot show the mockup, the feed lists the
/// request with the disclaimer (`derived`), and that feed is recorded for the
/// Electron test of the tray's rendering
/// (`test_the_tray_popup_shows_the_disclaimer_on_a_derived_mockup`). On
/// Telegram the announcement text carries the disclaimer under the question.
/// An ordinary request on the same channels carries neither. Fails if the
/// disclaimer stops at the surfaces that render the mockup and the
/// announcement path drops it.
///
/// @tag agent-question
/// @tag ah-rest-server
/// @spec specs/Design-First-Product-Development.md
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn a_derived_mockup_is_announced_with_its_disclaimer_on_every_channel() -> anyhow::Result<()>
{
    let mut log = TestLog::new("derived-mockup-announced");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let telegram = fake_telegram().await;
    let server = start_server(server_state(temp.path()).await?).await?;
    server.connect_telegram(&telegram).await?;

    let derived_question = json!({
        "type": "question",
        "question": "Is this the change you want on the settings screen?",
        "attachments": [{
            "id": "mockup-settings",
            "type": "image",
            "src": "assets/mockup-settings.png",
            "width": 968,
            "height": 644,
            "sourceCapture": {
                "screen": "fixture-settings",
                "src": "assets/captures/fixture-settings.png"
            }
        }]
    });

    // The tray: the feed lists the request with its disclaimer.
    let (tray_task, _) = server
        .create_task(
            &workspace,
            Some(ChannelOrigin::surface(builtin_channel::TRAY)),
        )
        .await?;
    let tray_request = server.create_feedback(&tray_task, derived_question.clone()).await?;
    let tray_fid = id_of(&tray_request);
    let plain = server.create_feedback(&tray_task, plain_question()).await?;
    let feed = server.feed(builtin_channel::TRAY).await?;
    log.record(format!("tray feed={feed}"));
    let items = feed["items"].as_array().expect("items");
    let item_for = |fid: &str| {
        items
            .iter()
            .find(|item| item["feedbackId"] == fid)
            .unwrap_or_else(|| panic!("no feed item for {fid}: {feed}"))
            .clone()
    };
    let derived_item = item_for(&tray_fid);
    assert_eq!(
        derived_item["derived"],
        json!({ "disclaimer": ah_rest_api_contract::DERIVED_MOCKUP_DISCLAIMER }),
        "the tray lists a derived mockup's request with its disclaimer: {derived_item}"
    );
    assert!(
        item_for(&id_of(&plain)).get("derived").is_none(),
        "an ordinary request carries no disclaimer"
    );

    // Telegram: the announcement carries the disclaimer under the question.
    let (chat_task, _) = server.create_task(&workspace, Some(telegram_origin())).await?;
    server.create_feedback(&chat_task, derived_question).await?;
    server.create_feedback(&chat_task, plain_question()).await?;
    let sent = telegram_calls(&telegram, "sendMessage").await;
    log.record(format!("telegram sendMessage: {sent:?}"));
    let texts: Vec<&str> = sent.iter().filter_map(|call| call["text"].as_str()).collect();
    assert_eq!(texts.len(), 2, "two deliveries: {texts:?}");
    assert!(
        texts[0].contains(&format!(
            "Is this the change you want on the settings screen?\n\n{}\n\n",
            ah_rest_api_contract::DERIVED_MOCKUP_DISCLAIMER
        )),
        "the chat announcement carries the disclaimer under the question: {}",
        texts[0]
    );
    assert!(!texts[1].contains(ah_rest_api_contract::DERIVED_MOCKUP_DISCLAIMER));

    // Record the tray's view of the derived request for the Electron test.
    let mut recorded = feed.clone();
    recorded["items"] = json!([derived_item]);
    check_feed_fixture(
        TRAY_DERIVED_FEED_FIXTURE,
        &normalize_feed(&recorded, &tray_task, &tray_fid),
        &mut log,
    );

    server.stop().await;
    Ok(())
}

// =============================================================================
// Provider-native hand-off to another Agent Harbor server
// =============================================================================

/// Public origin of the hand-off target, distinct from [`PUBLIC_BASE_URL`] so
/// a link to the wrong server is unmistakable.
const REMOTE_PUBLIC_BASE_URL: &str = "http://remote.test";
/// Repository and commit the image-backed starting point was built from.
const HANDOFF_REPO_URL: &str = "https://example.test/handoff-feedback.git";
const HANDOFF_COMMIT: &str = "handoff-feedback-commit";

/// The provider-native image launcher: materializes nothing and reports the
/// hand-off target as the launched environment's REST access point.
///
/// Standing in for the devcontainer / VM launcher is justified: what this test
/// covers starts AFTER the launch — the hand-off request, the remote task and
/// the relay of its feedback — and the launched environment's whole
/// observable contract to the executor is "a full Agent Harbor server is at
/// this URL". The second server is real; only the container around it is not.
/// The real launchers have their own live tests
/// (`devcontainer_image_task_launch_live.rs`, `local_vm_image_task_launch_live.rs`).
struct HandoffTargetLauncher {
    target_rest_url: String,
    /// The workspace inside the launched environment (`/workspace` in a real
    /// container); a directory the target server can write here.
    target_workspace: PathBuf,
}

#[async_trait]
impl ProviderNativeImageLauncher for HandoffTargetLauncher {
    async fn launch_image_starting_point(
        &self,
        _request: ProviderNativeImageLaunchRequest,
    ) -> anyhow::Result<ProviderNativeImageLaunchOutcome> {
        Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
            self.target_rest_url.clone(),
            self.target_workspace.to_string_lossy().to_string(),
        ))
    }
}

/// Record the Layer-4 image starting point the hand-off launches from.
async fn record_handoff_starting_point(state: &AppState) -> anyhow::Result<()> {
    let tenant = TenantContext::default();
    StartingPointStore::new(state.db.pool(), &tenant)
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: HANDOFF_REPO_URL.to_string(),
                resolved_source_commit: HANDOFF_COMMIT.to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                recipe_cache_key: "handoff-feedback-recipe".to_string(),
                recipe_name: "handoff-feedback".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: "handoff-feedback-parent".to_string(),
                artifact_kind: StartingPointArtifactKind::OciImage,
                provider: "docker".to_string(),
                provider_reference: "agent-harbor-handoff-feedback:test".to_string(),
                provider_metadata: Default::default(),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                    name: "devcontainer".to_string(),
                },
                architecture: StartingPointArchitecture::current(),
                size_bytes: 4096,
                actual_size_bytes: Some(2048),
                logical_size_bytes: Some(4096),
                build_duration: Duration::from_millis(10),
                created_at: chrono::Utc::now(),
            },
        )
        .await?;
    Ok(())
}

/// The task the user starts: image-backed, so the executor hands it off.
fn handoff_task_request(workspace: &Path, origin: ChannelOrigin) -> CreateTaskRequest {
    let mut request = task_request(workspace, Some(origin));
    request.repo = RepoConfig {
        mode: RepoMode::Git,
        url: Some(url::Url::parse(HANDOFF_REPO_URL).expect("valid repo URL")),
        branch: Some("main".to_string()),
        commit: Some(HANDOFF_COMMIT.to_string()),
    };
    request.runtime = RuntimeConfig {
        runtime_type: RuntimeType::Devcontainer,
        devcontainer_path: None,
        resources: None,
    };
    request.from_snapshot = Some("clean".to_string());
    request
}

/// Poll `probe` until it yields a value, or fail with `what` after 20 s.
async fn eventually<T, F, Fut>(what: &str, mut probe: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<T>>>,
{
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = probe().await? {
            return Ok(value);
        }
        anyhow::ensure!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A task handed off to another Agent Harbor server still asks the user where
/// they are.
///
/// The user starts the task in a Telegram chat on the originating server. Its
/// starting point is an image, so the executor launches it and hands the task
/// to the full Agent Harbor server inside (a second real server here) over
/// REST. The agent there raises a feedback request — on the remote server,
/// which has no Telegram bot of this tenant's: its own delivery fails. The
/// test asserts that:
///
/// - the hand-off carried the task's origin, so the remote task (and the
///   request it raised) records the Telegram chat rather than `rest_api`;
/// - the originating server relays the request onto the user's task and
///   delivers it in that chat and thread, announced with a link to the
///   originating server;
/// - the request's content is served by the originating server, read from the
///   remote request;
/// - the user's answer on the originating server reaches the remote request
///   the agent waits on;
/// - a request the remote agent withdraws is retracted from the chat;
/// - nothing is relayed twice.
///
/// Fails if a handed-off task's feedback stays on the server running it, which
/// is where M2's "delivery is independent of where the session runs" breaks
/// for a provider-native remote launch.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn test_a_handed_off_task_returns_its_requests_on_the_originating_channel()
-> anyhow::Result<()> {
    let mut log = TestLog::new("handoff-relay");
    let telegram = fake_telegram().await;

    // The hand-off target: a full Agent Harbor server of its own.
    let remote_temp = tempfile::tempdir()?;
    let remote =
        start_server(server_state_at(remote_temp.path(), REMOTE_PUBLIC_BASE_URL).await?).await?;
    let remote_workspace = remote_temp.path().join("workspace");
    fs::create_dir_all(&remote_workspace)?;

    // The originating server, whose executor hands image-backed tasks off.
    let temp = tempfile::tempdir()?;
    let mut state = server_state(temp.path()).await?;
    record_handoff_starting_point(&state).await?;
    // One session store for the REST handlers and the executor: the store
    // caches what a create request asked for (the starting-point selector
    // among it), and an executor reading through a second instance would see
    // only the database row.
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
    state.session_store = session_store.clone() as Arc<dyn SessionStore>;
    state.background_session_store = session_store.clone() as Arc<dyn SessionStore>;
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&state.db), Arc::clone(&session_store), None)
            .with_provider_native_image_launcher(Arc::new(HandoffTargetLauncher {
                target_rest_url: remote.base_url.clone(),
                target_workspace: remote_workspace.clone(),
            }))
            .with_remote_rest_task_dispatcher(Arc::new(RestClientRemoteRestTaskDispatcher::new(
                AuthConfig::default(),
            )))
            .with_handoff_feedback_relay(HandoffFeedbackRelay::new(
                FeedbackDeliveryContext::from_state(&state),
            ))
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(100)),
    );
    state.task_controller = Some(executor.clone() as Arc<dyn TaskController>);
    let server = start_server(state).await?;
    server.connect_telegram(&telegram).await?;

    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&handoff_task_request(&workspace, telegram_origin())).await?;
    let task_id = task.task_id.clone();
    let session_id = task.session_ids.first().cloned().expect("session id");
    log.record(format!("task={task_id} session={session_id}"));
    executor.start_task(&session_id).await?;

    // The hand-off created the task on the remote server.
    let remote_task_id = eventually("the hand-off delegation", || {
        let session_store = Arc::clone(&session_store);
        let session_id = session_id.clone();
        async move {
            let events = session_store.get_session_events(&session_id).await?;
            Ok(events.iter().find_map(|event| match event {
                ah_rest_api_contract::SessionEvent::Delegation(delegation) => delegation
                    .payload
                    .as_deref()
                    .and_then(|payload| serde_json::from_slice::<Value>(payload).ok())
                    .and_then(|payload| payload["remoteTaskId"].as_str().map(str::to_string)),
                _ => None,
            }))
        }
    })
    .await;
    let remote_task_id = match remote_task_id {
        Ok(id) => id,
        Err(error) => {
            let events = session_store.get_session_events(&session_id).await?;
            panic!("{error}; source session events: {events:?}");
        }
    };
    log.record(format!("remote task={remote_task_id}"));

    // The agent on the remote server raises a request with a mockup it
    // uploaded there.
    let raised = remote
        .create_feedback(
            &remote_task_id,
            json!({
                "type": "question",
                "question": "Does the handed-off checkout match the mockup?",
                "attachments": [
                    { "id": "mockup", "type": "image", "src": "assets/mockup.png" }
                ]
            }),
        )
        .await?;
    log.record(format!("remote raised={raised}"));
    let remote_fid = id_of(&raised);
    remote
        .put_content(
            &remote_task_id,
            &remote_fid,
            "assets/mockup.png",
            "image/png",
            FIXTURE_PNG.to_vec(),
        )
        .await?;
    // The origin travelled with the hand-off...
    let remote_origin: ChannelOrigin = serde_json::from_value(raised["origin"].clone())?;
    assert_eq!(
        remote_origin,
        telegram_origin(),
        "the remote task must record the channel the user started from: {raised}"
    );
    // ...but the remote server has no channel of the user's to deliver on.
    assert_eq!(delivery(&raised)["state"], "failed", "{raised}");

    // The originating server relays it onto the user's task. A relay pass
    // creates the mirror and then delivers it, and the mirror is readable in
    // between with no delivery recorded yet -- the state of every request
    // before its delivery is attempted -- so wait for the pass to finish.
    let mirror = eventually("the relayed request and its delivery", || {
        let server = &server;
        let task_id = task_id.clone();
        async move {
            let list: Value = server
                .http
                .get(format!(
                    "{}/api/v1/tasks/{task_id}/feedback",
                    server.base_url
                ))
                .send()
                .await?
                .json()
                .await?;
            Ok(list["items"]
                .as_array()
                .and_then(|items| items.first().cloned())
                .filter(|mirror| mirror["delivery"].is_object()))
        }
    })
    .await?;
    log.record(format!("mirror={mirror}"));
    let fid = id_of(&mirror);
    assert_eq!(
        mirror["question"],
        "Does the handed-off checkout match the mockup?"
    );
    assert_eq!(mirror["status"], "pending");
    let relayed_delivery = delivery(&mirror);
    assert_eq!(relayed_delivery["channel"], "telegram");
    assert_eq!(relayed_delivery["state"], "delivered", "{mirror}");
    assert_eq!(
        relayed_delivery["mode"], "announcement",
        "Telegram cannot draw on the mockup: {mirror}"
    );
    assert_eq!(relayed_delivery["link"], link_for(&task_id, &fid));

    // Delivered in the chat and thread the task arrived on, linking here.
    let sent = telegram_calls(&telegram, "sendMessage").await;
    log.record(format!("telegram sendMessage: {sent:?}"));
    assert_eq!(sent.len(), 1, "one relayed request, one message");
    assert_eq!(sent[0]["chat_id"], TELEGRAM_CHAT);
    assert_eq!(
        sent[0]["reply_to_message_id"],
        TELEGRAM_THREAD.parse::<i64>()?
    );
    let text = sent[0]["text"].as_str().expect("message text");
    assert!(
        text.contains("Does the handed-off checkout match the mockup?"),
        "{text}"
    );
    assert!(text.contains(&link_for(&task_id, &fid)), "{text}");
    assert!(!text.contains(REMOTE_PUBLIC_BASE_URL), "{text}");

    // The mockup is served here, read from the remote request.
    let served = server.get_content(&task_id, &fid, "assets/mockup.png").await?;
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(
        served.headers().get("content-type").and_then(|value| value.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(served.bytes().await?.as_ref(), FIXTURE_PNG);

    // The user answers where they were asked; the agent's request is answered.
    let answered = server
        .http
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{fid}/respond",
            server.base_url
        ))
        .json(&json!({ "response": { "text": "Yes, ship it" }, "comment": "from the chat" }))
        .send()
        .await?;
    let status = answered.status();
    let answered: Value = answered.json().await?;
    log.record(format!("answered status={status} body={answered}"));
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(answered["status"], "answered");
    let remote_answered = remote.get_feedback(&remote_task_id, &remote_fid).await?;
    log.record(format!("remote after answer={remote_answered}"));
    assert_eq!(remote_answered["status"], "answered");
    assert_eq!(remote_answered["response"]["text"], "Yes, ship it");
    assert_eq!(remote_answered["comment"], "from the chat");

    // A request the remote agent withdraws comes off the chat.
    let second = remote
        .create_feedback(
            &remote_task_id,
            json!({ "type": "question", "question": "Keep the guest checkout?" }),
        )
        .await?;
    let second_remote_fid = id_of(&second);
    let second_fid = eventually("the second relayed request", || {
        let server = &server;
        let task_id = task_id.clone();
        async move {
            let list: Value = server
                .http
                .get(format!(
                    "{}/api/v1/tasks/{task_id}/feedback",
                    server.base_url
                ))
                .send()
                .await?
                .json()
                .await?;
            Ok(list["items"].as_array().and_then(|items| {
                items
                    .iter()
                    .find(|item| item["question"] == "Keep the guest checkout?")
                    .map(id_of)
            }))
        }
    })
    .await?;
    remote.withdraw(&remote_task_id, &second_remote_fid).await?;
    let withdrawn = eventually("the relayed withdrawal", || {
        let server = &server;
        let task_id = task_id.clone();
        let second_fid = second_fid.clone();
        async move {
            let mirror = server.get_feedback(&task_id, &second_fid).await?;
            Ok((mirror["status"] == "withdrawn").then_some(mirror))
        }
    })
    .await?;
    log.record(format!("withdrawn mirror={withdrawn}"));
    assert_eq!(delivery(&withdrawn)["state"], "retracted", "{withdrawn}");
    assert_eq!(delivery(&withdrawn)["retraction"], "deleted", "{withdrawn}");
    assert_eq!(telegram_calls(&telegram, "deleteMessage").await.len(), 1);

    // Later polls relay nothing twice.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let list: Value = server
        .http
        .get(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            server.base_url
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(list["items"].as_array().map(Vec::len), Some(2), "{list}");
    assert_eq!(telegram_calls(&telegram, "sendMessage").await.len(), 2);

    server.stop().await;
    remote.stop().await;
    Ok(())
}

/// Commit a feedback request on `task_id` the way the server does before it
/// delivers it -- and deliver nothing: the row a server leaves behind when it
/// stops between committing a request (or a relay copy, when `relayed` is
/// given) and delivering it.
async fn commit_undelivered_request(
    db: &ah_local_db::Database,
    task_id: &str,
    question: &str,
    origin: &ChannelOrigin,
    relayed: Option<&str>,
) -> anyhow::Result<ah_local_db::FeedbackRequestRecord> {
    let tenant = TenantContext::default();
    let store = ah_local_db::FeedbackRequestStore::for_database(db, &tenant);
    let params = ah_local_db::CreateFeedbackRequestParams {
        task_id: task_id.to_string(),
        feedback_type: ah_local_db::FeedbackType::Question,
        question: question.to_string(),
        options: None,
        attachments: None,
        context: None,
        session_id: None,
        content_dir: None,
        timeout: None,
        expires_at: None,
        origin: Some(serde_json::to_value(origin)?),
    };
    Ok(match relayed {
        None => store.create(&params).await?,
        Some(remote_feedback_id) => {
            let relayed_from = json!({
                "targetRestUrl": REMOTE_PUBLIC_BASE_URL,
                "remoteTaskId": "remote-task",
                "remoteFeedbackId": remote_feedback_id,
            });
            store.create_relayed(&params, &relayed_from, &relayed_from.to_string()).await?
        }
    })
}

/// Backdate a request so it stands for a crash that happened longer ago than
/// the recovery sweep's grace period: `created_at` for a request never
/// attempted, the claim's lease for one interrupted mid-send.
async fn backdate_delivery(db: &ah_local_db::Database, feedback_id: &str) -> anyhow::Result<()> {
    let long_ago = "2000-01-01T00:00:00.000Z";
    sqlx::query(
        "UPDATE feedback_requests SET created_at = ?, \
           delivery_lease_until = CASE WHEN delivery_lease_until IS NULL THEN NULL ELSE ? END \
         WHERE id = ?",
    )
    .bind(long_ago)
    .bind(long_ago)
    .bind(feedback_id.parse::<i64>()?)
    .execute(db.pool())
    .await?;
    Ok(())
}

/// A server that stops between committing a feedback request and delivering
/// it does not lose the request, and does not deliver it twice.
///
/// The first server commits four requests and stops before delivering any of
/// them -- each row is exactly what the request handler (or the hand-off
/// relay) has committed at that moment:
///
/// - a question from a Telegram-originated task, never sent;
/// - a question from a tray-originated task, never put on the tray's feed;
/// - a relay copy of a remote request on the Telegram task, never sent;
/// - a question on the Telegram task whose send was claimed and interrupted,
///   so whether it reached the chat is unknown.
///
/// After a restart the new server's recovery sweep sends the first and third
/// to the chat once each and puts the second on the tray's feed once. The
/// interrupted one is not sent again -- Telegram cannot recognise a repeated
/// message -- and its delivery is recorded as failed with the reason, the
/// request still pending and reachable at its link. The restarted server's
/// own startup sweep does this before anything else sweeps, so the test fails
/// if the server does not start one. Then three sweeps race for a fresh
/// backlog (a Telegram and a tray request) and a later pass finds nothing
/// left: each request is delivered once.
///
/// @tag ah-rest-server
/// @spec specs/Communication-Channels.md
/// @spec specs/Agent-Feedback.md
#[tokio::test(flavor = "multi_thread")]
async fn test_a_request_left_undelivered_by_a_stopped_server_is_delivered_once_after_restart()
-> anyhow::Result<()> {
    let mut log = TestLog::new("delivery-recovery");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let telegram = fake_telegram().await;

    // --- The server that stops -------------------------------------------
    let state = server_state(temp.path()).await?;
    let db = Arc::clone(&state.db);
    let server = start_server(state).await?;
    server.connect_telegram(&telegram).await?;
    let (telegram_task, _) = server.create_task(&workspace, Some(telegram_origin())).await?;
    let tray = ChannelOrigin::surface(builtin_channel::TRAY);
    let (tray_task, _) = server.create_task(&workspace, Some(tray.clone())).await?;

    let never_sent = commit_undelivered_request(
        &db,
        &telegram_task,
        "Never sent: keep the guest checkout?",
        &telegram_origin(),
        None,
    )
    .await?;
    let never_fed =
        commit_undelivered_request(&db, &tray_task, "Never fed: ship dark mode?", &tray, None)
            .await?;
    let relay_copy = commit_undelivered_request(
        &db,
        &telegram_task,
        "Relay copy: which payment provider?",
        &telegram_origin(),
        Some("remote-1"),
    )
    .await?;
    let interrupted = commit_undelivered_request(
        &db,
        &telegram_task,
        "Interrupted: drop the coupon field?",
        &telegram_origin(),
        None,
    )
    .await?;
    let tenant = TenantContext::default();
    let lease = ah_local_db::FeedbackRequestStore::for_database(&db, &tenant)
        .claim_channel_delivery(
            interrupted.id,
            &ah_local_db::FeedbackDeliveryPrecondition::Unclaimed,
            ah_rest_server::feedback_channels::FEEDBACK_DELIVERY_LEASE_SECS,
        )
        .await?;
    assert!(lease.is_some(), "the interrupted send held the claim");
    for record in [&never_sent, &never_fed, &relay_copy, &interrupted] {
        backdate_delivery(&db, &record.id.0.to_string()).await?;
    }
    server.stop().await;
    drop(db);
    assert!(telegram_calls(&telegram, "sendMessage").await.is_empty());

    // --- The restarted server ----------------------------------------------
    let server = start_server(server_state(temp.path()).await?).await?;
    let fid = |record: &ah_local_db::FeedbackRequestRecord| record.id.0.to_string();
    // The restarted server's own startup sweep delivers what was left. Nothing
    // else sweeps yet, so this fails if the server does not start one.
    eventually("the restarted server to deliver what was left", || {
        let server = &server;
        let telegram = &telegram;
        let tray_fid = fid(&never_fed);
        async move {
            let sent = telegram_calls(telegram, "sendMessage").await.len();
            let fed = server.feed_ids(builtin_channel::TRAY).await?;
            Ok((sent >= 2 && fed.contains(&tray_fid)).then_some(()))
        }
    })
    .await?;

    // Three more deliverers -- a second replica, an overlapping periodic pass
    // -- race for a fresh backlog with no grace period: a Telegram request and
    // a tray request committed and never delivered. The delivery claim
    // decides each request once.
    let sweeper_state = server_state(temp.path()).await?;
    let ctx = FeedbackDeliveryContext::from_state(&sweeper_state);
    let pool = sweeper_state.background_db.pool().clone();
    let raced_chat = commit_undelivered_request(
        &sweeper_state.db,
        &telegram_task,
        "Raced: show prices with tax?",
        &telegram_origin(),
        None,
    )
    .await?;
    let raced_tray = commit_undelivered_request(
        &sweeper_state.db,
        &tray_task,
        "Raced: keep the banner?",
        &tray,
        None,
    )
    .await?;
    for record in [&raced_chat, &raced_tray] {
        backdate_delivery(&sweeper_state.db, &record.id.0.to_string()).await?;
    }
    let (a, b, c) = tokio::join!(
        ah_rest_server::feedback_channels::recover_undelivered(&ctx, &pool, 0),
        ah_rest_server::feedback_channels::recover_undelivered(&ctx, &pool, 0),
        ah_rest_server::feedback_channels::recover_undelivered(&ctx, &pool, 0),
    );
    log.record(format!("racing sweeps: {a:?} {b:?} {c:?}"));
    for report in [a?, b?, c?] {
        assert!(report.failures.is_empty(), "{report:?}");
    }
    // A later pass finds nothing left to do.
    let late = ah_rest_server::feedback_channels::recover_undelivered(&ctx, &pool, 0).await?;
    assert_eq!(late, Default::default(), "every delivery was settled once");

    let sent = telegram_calls(&telegram, "sendMessage").await;
    log.record(format!("telegram sendMessage: {sent:?}"));
    let texts: Vec<&str> =
        sent.iter().map(|call| call["text"].as_str().unwrap_or_default()).collect();
    let sent_count = |question: &str| texts.iter().filter(|text| text.contains(question)).count();
    assert_eq!(
        sent.len(),
        3,
        "exactly the three unsent requests reach the chat: {texts:?}"
    );
    assert_eq!(
        sent_count("Raced: show prices with tax?"),
        1,
        "racing sweeps send a request once: {texts:?}"
    );
    assert_eq!(
        sent_count("Never sent: keep the guest checkout?"),
        1,
        "{texts:?}"
    );
    assert_eq!(
        sent_count("Relay copy: which payment provider?"),
        1,
        "{texts:?}"
    );
    assert_eq!(
        sent_count("Interrupted: drop the coupon field?"),
        0,
        "an interrupted send of unknown outcome is never repeated: {texts:?}"
    );
    for call in &sent {
        assert_eq!(call["chat_id"], TELEGRAM_CHAT, "{call}");
    }
    let mut fed = server.feed_ids(builtin_channel::TRAY).await?;
    fed.sort();
    let mut expected_fed = vec![fid(&never_fed), fid(&raced_tray)];
    expected_fed.sort();
    assert_eq!(
        fed, expected_fed,
        "the tray carries each recovered request exactly once"
    );

    for (record, task_id) in [(&never_sent, &telegram_task), (&relay_copy, &telegram_task)] {
        let body = server.get_feedback(task_id, &fid(record)).await?;
        log.record(format!("recovered={body}"));
        assert_eq!(body["status"], "pending", "{body}");
        assert_eq!(delivery(&body)["state"], "delivered", "{body}");
        assert_eq!(
            delivery(&body)["platformMessageId"],
            TELEGRAM_SENT_MESSAGE_ID.to_string()
        );
        assert_eq!(
            delivery(&body)["link"],
            link_for(task_id, &fid(record)),
            "{body}"
        );
    }
    let body = server.get_feedback(&tray_task, &fid(&never_fed)).await?;
    assert_eq!(delivery(&body)["state"], "delivered", "{body}");
    assert_eq!(delivery(&body)["channel"], builtin_channel::TRAY, "{body}");

    let body = server.get_feedback(&telegram_task, &fid(&interrupted)).await?;
    log.record(format!("interrupted={body}"));
    assert_eq!(
        body["status"], "pending",
        "still answerable at its link: {body}"
    );
    assert_eq!(delivery(&body)["state"], "failed", "{body}");
    let error = delivery(&body)["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("interrupted") && error.contains("may or may not"),
        "the failure says why: {body}"
    );
    assert_eq!(
        delivery(&body)["link"],
        link_for(&telegram_task, &fid(&interrupted))
    );

    server.stop().await;
    Ok(())
}
