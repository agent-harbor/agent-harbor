// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A feedback request's free-form tags (`specs/Agent-Feedback.md` § Tags,
//! AFB-REQ8) and the inbox search over them (`specs/Inbox-Prioritization.md`
//! § Searching the inbox, WINBOX-REQ4), over a real server:
//!
//! - tags given at creation are normalized, returned on the request, listed on
//!   its inbox item, and select it with `?tag=` and `?q=`;
//! - `PATCH …/tags` on the task route and the session route change them at
//!   any time, apply `clear`/`set`, then `remove`, then `add`, refuse a body
//!   that is not one change or a tag the rules refuse (`400`), and answer
//!   `404` for a request of another task or session;
//! - a change is logged on the session as `feedback_tags_changed`;
//! - `GET /api/v1/inbox?q=` keeps only the matching items, each at its place
//!   in the whole inbox;
//! - a restricted Manager token is refused (`403`) on both tags routes: they
//!   are not on its allowlist (`specs/Agent-Feedback.md` § Tags).
//!
//! # Mocks
//!
//! The task controller is the harness's recording one (no agent runs in a
//! test). Everything the requests and the inbox read is the server's real
//! store on a real SQLite file.

mod common;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-feedback-tags-{name}-{}.log", Uuid::new_v4()));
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

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// A single-user server on a SQLite file in `temp`, with the harness's
/// recording task controller (see the module's "Mocks").
async fn start(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.task_controller = Some(std::sync::Arc::new(
        ah_rest_server::test_harness::test_controller::TestTaskController::new(),
    )
        as std::sync::Arc<dyn ah_rest_server::dependencies::TaskController>);
    serve(state).await
}

async fn serve(state: AppState) -> anyhow::Result<RunningServer> {
    let config = state.config.clone();
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer { base_url, handle })
}

fn task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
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

/// The `async_feedback` items `GET /api/v1/inbox{query}` lists.
async fn feedback_items(
    http: &reqwest::Client,
    base_url: &str,
    query: &str,
) -> anyhow::Result<Vec<Value>> {
    let response = http.get(format!("{base_url}/api/v1/inbox{query}")).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    Ok(body["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item["kind"] == "async_feedback")
        .collect())
}

/// `PATCH` `path` with `body`: the status and the JSON (or text) answer.
async fn patch(
    http: &reqwest::Client,
    url: String,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http.patch(url).json(&body).send().await?;
    let status = response.status();
    let text = response.text().await?;
    Ok((
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
}

fn tags_of(value: &Value) -> Vec<String> {
    value["tags"]
        .as_array()
        .map(|tags| tags.iter().filter_map(|tag| tag.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// A task with one session, and the requests it raises.
struct Fixture {
    _temp: tempfile::TempDir,
    server: RunningServer,
    base: String,
    http: reqwest::Client,
    task_id: String,
    session: String,
}

impl Fixture {
    async fn start(prompt: &str) -> anyhow::Result<Self> {
        let temp = tempfile::tempdir()?;
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace)?;
        let server = start(temp.path()).await?;
        let base = server.base_url.clone();
        let rest = RestClient::from_url(&base, AuthConfig::default())?;
        let task = rest.create_task(&task_request(&workspace, prompt)).await?;
        let session = task.session_ids.first().cloned().expect("a session");
        Ok(Self {
            _temp: temp,
            server,
            base,
            http: reqwest::Client::new(),
            task_id: task.task_id,
            session,
        })
    }

    /// Raise a question with `tags`: the status and the created request.
    async fn raise(&self, question: &str, tags: Value) -> anyhow::Result<(StatusCode, Value)> {
        let response = self
            .http
            .post(format!(
                "{}/api/v1/tasks/{}/feedback",
                self.base, self.task_id
            ))
            .json(&json!({
                "type": "question",
                "question": question,
                "sessionId": self.session,
                "tags": tags,
            }))
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        Ok((
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        ))
    }

    fn task_tags_url(&self, id: &str) -> String {
        format!(
            "{}/api/v1/tasks/{}/feedback/{id}/tags",
            self.base, self.task_id
        )
    }

    fn session_tags_url(&self, session: &str, id: &str) -> String {
        format!("{}/api/v1/sessions/{session}/feedback/{id}/tags", self.base)
    }

    async fn get(&self, path: &str) -> anyhow::Result<Value> {
        Ok(self.http.get(format!("{}{path}", self.base)).send().await?.json().await?)
    }
}

/// Tags given at creation are normalized (trimmed, the empty and the case
/// duplicates dropped, the first spelling kept), returned on the request and
/// its list, carried by its inbox item, and select it with `?tag=` (ignoring
/// case) and `?q=`.
///
/// Fails if tags are dropped or stored as given, if the inbox item does not
/// carry them, or if the `tag` filter keeps a request without the tag (the
/// untagged request is the negative control).
#[tokio::test]
async fn tags_given_at_creation_are_normalized_listed_and_filtered() -> anyhow::Result<()> {
    let mut log = TestLog::new("create");
    let fx = Fixture::start("Flash the firmware\nmore").await?;
    let (status, tagged) = fx
        .raise(
            "Which BIOS profile?",
            json!([" BIOS ", "sitting-at:workstation", "", "bios"]),
        )
        .await?;
    log.record(format!("tagged: {status} {tagged}"));
    assert_eq!(status, StatusCode::OK, "{tagged}");
    let tagged_id = tagged["id"].as_str().expect("id").to_string();
    let (status, plain) = fx.raise("Anything else?", json!([])).await?;
    assert_eq!(status, StatusCode::OK, "{plain}");
    let plain_id = plain["id"].as_str().expect("id").to_string();

    let read = fx
        .get(&format!(
            "/api/v1/tasks/{}/feedback/{tagged_id}",
            fx.task_id
        ))
        .await?;
    log.record(format!("read: {read}"));
    assert_eq!(tags_of(&read), vec!["BIOS", "sitting-at:workstation"]);
    let read_plain = fx.get(&format!("/api/v1/tasks/{}/feedback/{plain_id}", fx.task_id)).await?;
    assert_eq!(
        read_plain["tags"],
        json!([]),
        "a request without tags has `[]`"
    );

    let filtered = fx.get(&format!("/api/v1/tasks/{}/feedback?tag=bios", fx.task_id)).await?;
    log.record(format!("?tag=bios: {filtered}"));
    let ids: Vec<&str> = filtered["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(ids, vec![tagged_id.as_str()], "only the tagged request");
    let all = fx.get(&format!("/api/v1/tasks/{}/feedback", fx.task_id)).await?;
    assert_eq!(
        all["items"].as_array().map(Vec::len),
        Some(2),
        "no filter keeps both"
    );
    let searched = fx
        .get(&format!(
            "/api/v1/tasks/{}/feedback?q=tag:sitting-at:workstation",
            fx.task_id
        ))
        .await?;
    assert_eq!(
        searched["items"].as_array().map(Vec::len),
        Some(1),
        "{searched}"
    );

    let items = feedback_items(&fx.http, &fx.base, "").await?;
    log.record(format!("inbox: {items:#?}"));
    let item = items.iter().find(|item| item["requestId"] == tagged_id).expect("tagged item");
    assert_eq!(tags_of(item), vec!["BIOS", "sitting-at:workstation"]);
    let untagged = items.iter().find(|item| item["requestId"] == plain_id).expect("plain item");
    assert!(
        untagged.get("tags").is_none(),
        "an item without tags omits them: {untagged}"
    );

    // A list the rules refuse is refused at creation.
    let (status, body) = fx.raise("Bad?", json!(["ok", "bad\u{7}tag"])).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // Format and separator characters, and a `#` after whitespace (AFB-REQ8).
    for bad in [
        "rel\u{202E}ease",
        "zero\u{200B}width",
        "line\u{2028}sep",
        "a #b",
    ] {
        let (status, body) = fx.raise("Invisible?", json!([bad])).await?;
        log.record(format!("refused at creation {bad:?}: {status} {body}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}: {body}");
    }
    let (status, body) = fx.raise("Long?", json!(["x".repeat(129)])).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let many: Vec<String> = (0..33).map(|n| format!("t{n}")).collect();
    let (status, body) = fx.raise("Many?", json!(many)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let at_most: Vec<String> = (0..32).map(|n| format!("t{n}")).collect();
    let (status, body) = fx.raise("Enough?", json!(at_most)).await?;
    assert_eq!(status, StatusCode::OK, "32 tags are allowed: {body}");
    fx.server.stop().await;
    Ok(())
}

/// `PATCH …/tags` applies `clear`/`set`, then `remove`, then `add`; answers
/// the tags after the change; refuses a body that is not one change and a tag
/// the rules refuse; changes the tags of an answered request too; and answers
/// `404` for a request of another task or session.
///
/// Fails if an operation is skipped or applied out of order, if a refused
/// change still writes, or if a request is reachable through another task's
/// or session's route.
#[tokio::test]
async fn tags_change_at_any_time_through_both_routes() -> anyhow::Result<()> {
    let mut log = TestLog::new("patch");
    let fx = Fixture::start("Release\nmore").await?;
    let (_, created) = fx.raise("Ship it?", json!(["bios"])).await?;
    let id = created["id"].as_str().expect("id").to_string();

    let (status, body) = patch(
        &fx.http,
        fx.task_tags_url(&id),
        json!({ "add": ["release-gate", "BIOS"] }),
    )
    .await?;
    log.record(format!("add: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        tags_of(&body),
        vec!["bios", "release-gate"],
        "a case duplicate is dropped"
    );
    assert_eq!(body["taskId"], fx.task_id);
    assert_eq!(body["sessionId"], fx.session);

    // set, then remove, then add.
    let (status, body) = patch(
        &fx.http,
        fx.task_tags_url(&id),
        json!({ "set": ["a", "b", "c"], "remove": ["B"], "add": ["d"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(tags_of(&body), vec!["a", "c", "d"]);

    // The session route, by the item's session and request id.
    let (status, body) = patch(
        &fx.http,
        fx.session_tags_url(&fx.session, &id),
        json!({ "remove": ["a"] }),
    )
    .await?;
    log.record(format!("session route: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(tags_of(&body), vec!["c", "d"]);

    // A change that changes nothing still answers 200, with the stored tags,
    // and is a true no-op: nothing is logged for it (the count below), and no
    // stream frame is sent (`inbox_events_stream.rs`).
    for unchanged in [
        json!({ "remove": ["absent"] }),
        json!({ "add": ["C"] }),
        json!({ "set": ["c", "d"] }),
        json!({ "remove": ["d"], "add": ["d"] }),
    ] {
        let (status, body) = patch(&fx.http, fx.task_tags_url(&id), unchanged.clone()).await?;
        log.record(format!("no-op {unchanged}: {status} {body}"));
        assert_eq!(
            (status, tags_of(&body)),
            (StatusCode::OK, vec!["c".into(), "d".into()]),
            "{unchanged}"
        );
        assert_eq!(
            body["taskId"], fx.task_id,
            "{unchanged}: the stored record answers"
        );
    }

    // Refusals write nothing.
    for bad in [
        json!({}),
        json!({ "set": ["x"], "clear": true }),
        json!({ "add": ["bad\ntag"] }),
        json!({ "add": ["bidi\u{2067}tag"] }),
        json!({ "add": ["para\u{2029}tag"] }),
        json!({ "set": ["a #b"] }),
        json!({ "add": ["y".repeat(129)] }),
        json!({ "add": (0..31).map(|n| format!("n{n}")).collect::<Vec<_>>() }),
        json!({ "rename": ["x"] }),
        json!({ "add": "not-a-list" }),
    ] {
        let (status, body) = patch(&fx.http, fx.task_tags_url(&id), bad.clone()).await?;
        log.record(format!("refused {bad}: {status} {body}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let read = fx.get(&format!("/api/v1/tasks/{}/feedback/{id}", fx.task_id)).await?;
    assert_eq!(
        tags_of(&read),
        vec!["c", "d"],
        "a refused change wrote nothing"
    );

    // Another task's, another session's, an unknown request: 404.
    let (status, _) = patch(
        &fx.http,
        format!("{}/api/v1/tasks/other-task/feedback/{id}/tags", fx.base),
        json!({ "add": ["x"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = patch(
        &fx.http,
        fx.session_tags_url("other-session", &id),
        json!({ "add": ["x"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = patch(
        &fx.http,
        fx.task_tags_url("999999"),
        json!({ "add": ["x"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = patch(
        &fx.http,
        fx.session_tags_url(&fx.session, "not-a-number"),
        json!({ "add": ["x"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An answered request's tags still change; then clear empties them.
    let answered = fx
        .http
        .post(format!(
            "{}/api/v1/tasks/{}/feedback/{id}/respond",
            fx.base, fx.task_id
        ))
        .json(&json!({ "response": { "text": "yes" } }))
        .send()
        .await?;
    assert!(answered.status().is_success());
    let (status, body) = patch(
        &fx.http,
        fx.task_tags_url(&id),
        json!({ "add": ["shipped"] }),
    )
    .await?;
    assert_eq!(
        (status, tags_of(&body)),
        (
            StatusCode::OK,
            vec!["c".into(), "d".into(), "shipped".into()]
        )
    );
    let (status, body) = patch(&fx.http, fx.task_tags_url(&id), json!({ "clear": true })).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(tags_of(&body).is_empty());

    // Every change that changed the tags is on the session's log.
    let history = fx
        .http
        .get(format!(
            "{}/api/v1/sessions/{}/events/history",
            fx.base, fx.session
        ))
        .send()
        .await?
        .text()
        .await?;
    log.record(format!("history: {history}"));
    let logged = history.matches("feedback_tags_changed").count();
    assert_eq!(
        logged, 5,
        "add, set, remove, add after the answer, clear: {history}"
    );
    fx.server.stop().await;
    Ok(())
}

/// `GET /api/v1/inbox?q=` (and `tag=`, `session=`) keeps only the matching
/// items, each at its place in the whole inbox; a search no item matches
/// lists none.
///
/// Fails if a non-matching item is listed, if a matching one is left out, or
/// if a position is renumbered among the matches.
#[tokio::test]
async fn the_inbox_search_keeps_the_matches_at_their_places() -> anyhow::Result<()> {
    let mut log = TestLog::new("search");
    let fx = Fixture::start("Search\nmore").await?;
    let (_, first) = fx.raise("One?", json!(["release-gate"])).await?;
    let (_, second) = fx.raise("Two?", json!(["bios", "sitting-at:workstation"])).await?;
    let first = first["id"].as_str().expect("id").to_string();
    let second = second["id"].as_str().expect("id").to_string();

    let whole = fx.get("/api/v1/inbox").await?;
    log.record(format!("whole: {whole:#}"));
    let place = |id: &str| {
        whole["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["requestId"] == id)
            .map(|item| item["position"].clone())
            .expect("listed")
    };
    let only = |body: &Value| -> Vec<(String, Value)> {
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| {
                (
                    item["requestId"].as_str().unwrap_or_default().to_string(),
                    item["position"].clone(),
                )
            })
            .collect()
    };

    let searched = fx.get("/api/v1/inbox?q=tag:BIOS").await?;
    log.record(format!("tag:BIOS: {searched:#}"));
    assert_eq!(only(&searched), vec![(second.clone(), place(&second))]);
    let searched = fx.get("/api/v1/inbox?tag=release-gate").await?;
    assert_eq!(only(&searched), vec![(first.clone(), place(&first))]);
    // A bare term matches part of a tag; both terms must match.
    let searched = fx.get("/api/v1/inbox?q=sitting%20bios").await?;
    assert_eq!(only(&searched), vec![(second.clone(), place(&second))]);
    // The session, by its id: both items are its.
    let searched = fx.get(&format!("/api/v1/inbox?session={}&tag=bios", fx.session)).await?;
    assert_eq!(only(&searched), vec![(second.clone(), place(&second))]);
    // Part of the id is a bare term's match (`session:` matches whole tokens;
    // the shared case table holds the boundary cases).
    let prefix: String = fx.session.chars().take(8).collect();
    let searched = fx.get(&format!("/api/v1/inbox?q={prefix}&tag=bios")).await?;
    assert_eq!(only(&searched), vec![(second.clone(), place(&second))]);
    // Nothing matches: nothing listed.
    let searched = fx.get("/api/v1/inbox?q=tag:no-such-tag").await?;
    assert!(only(&searched).is_empty(), "{searched}");
    // Negative control: an empty search is the whole inbox.
    let searched = fx.get("/api/v1/inbox?q=%20%20").await?;
    assert_eq!(
        searched["items"].as_array().map(Vec::len),
        whole["items"].as_array().map(Vec::len)
    );

    // A retag moves an item into the search.
    let (status, _) = patch(
        &fx.http,
        fx.task_tags_url(&first),
        json!({ "add": ["bios"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let searched = fx.get("/api/v1/inbox?q=tag:bios").await?;
    let mut ids: Vec<String> = only(&searched).into_iter().map(|(id, _)| id).collect();
    ids.sort();
    let mut want = vec![first.clone(), second.clone()];
    want.sort();
    assert_eq!(ids, want);
    fx.server.stop().await;
    Ok(())
}

/// A restricted Manager token (FM23) is refused on both tags routes with the
/// allowlist's `403`, and the tags stay as they were; the installer's own
/// token changes them on the same routes (the positive control). The routes
/// are deliberately not on the Manager-token allowlist until the operator
/// decides the Manager-token scope (`specs/Agent-Feedback.md` § Tags).
///
/// Fails if either route is added to `MANAGER_TOKEN_ALLOWLIST`, or if the
/// rule also refused the installer.
#[test]
fn a_manager_token_is_refused_on_both_tags_routes() {
    use ah_local_db::{TenantContext, TenantId};
    use ah_rest_server::manager_consent::{
        MANAGER_TOKEN_REFUSAL, manager_token_may_call, mint_manager_jwt_with,
    };
    use manager_hub::{DUE, Hub, HubSpec, JWT_SECRET, Shape, bearer, manager_choice, run_large};

    const ORG: &str = "11111111-1111-4111-8111-111111111111";

    // The rule itself, without a server.
    for path in [
        "/api/v1/tasks/t-1/feedback/1/tags",
        "/api/v1/sessions/s-1/feedback/1/tags",
    ] {
        assert!(
            !manager_token_may_call(&axum::http::Method::PATCH, path),
            "{path} is not on the Manager-token allowlist"
        );
    }

    run_large("feedback-tags-manager-token", || async {
        let mut log = TestLog::new("manager-token");
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        hub.start_conversation(ORG, "a question for the Manager").await;
        let manager = hub.manager_sessions_within(ORG, 1, DUE).await;
        let manager = manager.first().expect("a Manager session")["id"]
            .as_str()
            .expect("an id")
            .to_string();
        let config = ServerConfig {
            jwt_secret: Some(JWT_SECRET.to_string()),
            ..ServerConfig::default()
        };
        let manager_token = mint_manager_jwt_with(
            &config,
            &format!("installer-of-{ORG}"),
            &TenantContext::new(TenantId::new(ORG).expect("a tenant id")),
            &manager,
            Duration::from_secs(600),
        )
        .expect("mint the Manager's credential");

        // A worker task of the tenant raises a tagged question.
        let choice = manager_choice();
        let (status, task) = hub
            .post(
                ORG,
                "/tasks",
                &json!({
                    "prompt": "an ordinary worker",
                    "repo": { "mode": "none" },
                    "runtime": { "type": "local" },
                    "output": { "format": "text", "flavor": "native" },
                    "agents": [{
                        "agent": { "software": choice.agent },
                        "model": choice.model.clone().unwrap_or_default(),
                    }],
                }),
            )
            .await;
        assert!(
            (200..300).contains(&status),
            "the worker task ({status}): {task}"
        );
        let task_id = task["task_id"].as_str().expect("a task id").to_string();
        let session = task["session_ids"][0].as_str().expect("a session id").to_string();
        let (status, created) = hub
            .post(
                ORG,
                &format!("/tasks/{task_id}/feedback"),
                &json!({
                    "type": "question",
                    "question": "Ship it?",
                    "sessionId": session,
                    "tags": ["bios"],
                }),
            )
            .await;
        assert_eq!(status, 200, "{created}");
        let id = created["id"].as_str().expect("a request id").to_string();
        let routes = [
            format!("/tasks/{task_id}/feedback/{id}/tags"),
            format!("/sessions/{session}/feedback/{id}/tags"),
        ];

        for route in &routes {
            let response = hub
                .client
                .patch(hub.url(route))
                .bearer_auth(&manager_token)
                .json(&json!({ "add": ["by-the-manager"] }))
                .send()
                .await
                .expect("PATCH as the Manager");
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            log.record(format!("manager PATCH {route}: {status} {body}"));
            assert_eq!(status, 403, "{route}: {body}");
            assert!(
                body.contains(MANAGER_TOKEN_REFUSAL),
                "{route}: the allowlist's refusal: {body}"
            );
        }
        let (status, read) = hub.get(ORG, &format!("/tasks/{task_id}/feedback/{id}")).await;
        assert_eq!(status, 200, "{read}");
        assert_eq!(
            tags_of(&read),
            vec!["bios"],
            "a refused change wrote nothing"
        );

        // Positive control: the installer's token changes them on both routes.
        for (route, tag) in routes.iter().zip(["by-the-installer", "by-the-session-route"]) {
            let response = hub
                .client
                .patch(hub.url(route))
                .bearer_auth(bearer(ORG))
                .json(&json!({ "add": [tag] }))
                .send()
                .await
                .expect("PATCH as the installer");
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            log.record(format!("installer PATCH {route}: {status} {body}"));
            assert_eq!(status, 200, "{route}: {body}");
        }
        let (_, read) = hub.get(ORG, &format!("/tasks/{task_id}/feedback/{id}")).await;
        assert_eq!(
            tags_of(&read),
            vec!["bios", "by-the-installer", "by-the-session-route"]
        );
    });
}
