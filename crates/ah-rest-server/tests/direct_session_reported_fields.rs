// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prompt, working directory and repository a daemon reports with a
//! direct session's registration (`PUT /api/v1/sessions/{id}/direct`), read
//! back by `GET /api/v1/sessions/{id}` and `GET /api/v1/sessions`
//! (`specs/Auto-Daemonization.md` AD-AREQ6, operator decision of 2026-11-18:
//! "The fields should be uploaded to all hubs"; `specs/REST-Service/API.md`
//! `PUT /api/v1/sessions/{id}/direct` and `Session.withheld`).
//!
//! Nothing is mocked: a real single-user server (`RestHarness`: database
//! session store, authentication middleware, router) is called over HTTP with
//! the API key it was started with, as a machine's daemon calls it. Each test
//! writes the requests it made and the answers it read to its own log file,
//! and names that file (with its size) only on failure.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, SESSION_WITHHELD_PROMPT, SESSION_WITHHELD_VCS,
    SESSION_WITHHELD_WORKSPACE,
};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};

const API_KEY: &str = "direct-reported-fields-fixture-key";
const ORIGIN: &str = "reported-fields-origin";
const PROMPT: &str = "Find why checkout_test flakes and fix it";
const WORKDIR: &str = "/home/dev/src/storefront";
const REPO_URL: &str = "https://github.com/acme/storefront.git";
const BRANCH: &str = "fix/flaky-checkout";
const COMMIT: &str = "3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d";

/// The test's own log: every request and answer, kept out of the console.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!(
            "direct-session-reported-fields-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::File::create(&path).expect("create the test log");
        Self { path }
    }

    fn record(&self, text: impl AsRef<str>) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.path) {
            let _ = writeln!(file, "{}", text.as_ref());
        }
    }

    /// Where to read the log, for an assertion's message.
    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", self.path.display())
    }
}

async fn harness() -> RestHarness {
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

/// `PUT /api/v1/sessions/{id}/direct` with `body`, as the machine [`ORIGIN`]:
/// the answer's status and body.
async fn register(harness: &RestHarness, id: &str, body: &Value, log: &TestLog) -> (u16, String) {
    let response = reqwest::Client::new()
        .put(format!("{}/api/v1/sessions/{id}/direct", harness.rest_url))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
        .json(body)
        .send()
        .await
        .expect("register");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    log.record(format!("PUT {id} {body}\n-> {status} {text}"));
    (status, text)
}

/// `GET <path>`: the answer's status and JSON body (`null` when it has none).
async fn get(harness: &RestHarness, path: &str, log: &TestLog) -> (u16, Value) {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", harness.rest_url))
        .header("Authorization", format!("ApiKey {API_KEY}"))
        .send()
        .await
        .expect("get");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    log.record(format!("GET {path}\n-> {status} {text}"));
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// A registration as a current daemon sends it, with the three fields.
fn reported(status: &str) -> Value {
    json!({
        "agent": "claude-code",
        "host": "build-07",
        "description": "nightly flaky-test triage",
        "prompt": PROMPT,
        "workingDirectory": WORKDIR,
        "repo": {"url": REPO_URL, "branch": BRANCH, "commit": COMMIT},
        "status": status,
    })
}

/// A registration from a daemon that predates the operator decision of
/// 2026-11-18: none of the three fields.
fn identity_only(status: &str) -> Value {
    json!({
        "agent": "claude-code",
        "host": "build-07",
        "description": "nightly flaky-test triage",
        "status": status,
    })
}

/// The session `id` of `GET /api/v1/sessions`.
async fn listed(harness: &RestHarness, id: &str, log: &TestLog) -> Value {
    let (status, body) = get(harness, "/api/v1/sessions?perPage=100", log).await;
    assert_eq!(status, 200, "list; {}", log.hint());
    body["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == id))
        .cloned()
        .unwrap_or_else(|| panic!("the list carries {id}; {}", log.hint()))
}

/// `session` (a `Session` as JSON) carries the reported prompt, working
/// directory and repository.
fn assert_reported(session: &Value, what: &str, log: &TestLog) {
    let parsed: ah_rest_api_contract::Session = serde_json::from_value(session.clone())
        .unwrap_or_else(|error| panic!("{what} is a Session: {error}; {}", log.hint()));
    assert_eq!(parsed.task.prompt, PROMPT, "{what}; {}", log.hint());
    assert_eq!(
        parsed.workspace.mount_path,
        WORKDIR,
        "{what}; {}",
        log.hint()
    );
    assert_eq!(
        (
            parsed.vcs.repo_url.as_deref(),
            parsed.vcs.branch.as_deref(),
            parsed.vcs.commit.as_deref()
        ),
        (Some(REPO_URL), Some(BRANCH), Some(COMMIT)),
        "{what}; {}",
        log.hint()
    );
    assert_eq!(
        parsed.workspace.host.as_deref(),
        Some("build-07"),
        "{what}; {}",
        log.hint()
    );
}

/// A registration that carries the prompt, working directory and repository
/// is read back with them, by the session's detail and by the list, and with
/// no `withheld` at all: nothing is withheld. The session is still another
/// machine's: its detail names the daemon that registered it (`origin`), and
/// the upgrade mark that daemon reported is shown as reported, not judged by
/// this server, which does not run it.
#[tokio::test]
async fn a_registration_with_prompt_workdir_and_repo_reads_back_with_them_and_nothing_withheld() {
    let log = TestLog::new("reads-back");
    let harness = harness().await;
    let id = uuid::Uuid::new_v4().to_string();
    let mut body = reported("running");
    body["runnerBehind"] = json!(true);
    let (status, _) = register(&harness, &id, &body, &log).await;
    assert_eq!(status, 201, "{}", log.hint());

    let (status, detail) = get(&harness, &format!("/api/v1/sessions/{id}"), &log).await;
    assert_eq!(status, 200, "{}", log.hint());
    assert_reported(&detail, "the detail", &log);
    assert!(
        detail.get("withheld").is_none(),
        "nothing is withheld: {detail}; {}",
        log.hint()
    );
    assert!(
        detail["origin"].is_object(),
        "the detail names the registering daemon: {detail}; {}",
        log.hint()
    );
    assert_eq!(
        detail["runner_behind"],
        true,
        "the reported mark is shown: {detail}; {}",
        log.hint()
    );

    let item = listed(&harness, &id, &log).await;
    assert_reported(&item, "the list", &log);
    assert!(item.get("withheld").is_none(), "{item}; {}", log.hint());
    assert_eq!(item["runner_behind"], true, "{item}; {}", log.hint());
    harness.shutdown();
}

/// Like the agent's model, a re-registration that omits the prompt, the
/// working directory or the repository keeps the stored one; a repository it
/// carries replaces the stored one whole.
#[tokio::test]
async fn a_re_registration_that_omits_the_reported_fields_keeps_them() {
    let log = TestLog::new("kept");
    let harness = harness().await;
    let id = uuid::Uuid::new_v4().to_string();
    let (status, _) = register(&harness, &id, &reported("running"), &log).await;
    assert_eq!(status, 201, "{}", log.hint());
    let (status, _) = register(&harness, &id, &identity_only("completed"), &log).await;
    assert_eq!(status, 200, "{}", log.hint());

    let (_, detail) = get(&harness, &format!("/api/v1/sessions/{id}"), &log).await;
    assert_eq!(detail["status"], "completed", "{detail}; {}", log.hint());
    assert_reported(&detail, "the detail after a re-registration", &log);
    assert!(detail.get("withheld").is_none(), "{detail}; {}", log.hint());

    // A new repository replaces the stored one whole: no branch is kept
    // beside a commit it does not name.
    let new_commit = "a".repeat(40);
    let mut detached = identity_only("completed");
    detached["repo"] = json!({"commit": new_commit});
    let (status, _) = register(&harness, &id, &detached, &log).await;
    assert_eq!(status, 200, "{}", log.hint());
    let (_, detail) = get(&harness, &format!("/api/v1/sessions/{id}"), &log).await;
    let session: ah_rest_api_contract::Session =
        serde_json::from_value(detail.clone()).expect("a Session");
    assert_eq!(
        (
            session.vcs.repo_url.as_deref(),
            session.vcs.branch.as_deref(),
            session.vcs.commit.as_deref()
        ),
        (None, None, Some(new_commit.as_str())),
        "{detail}; {}",
        log.hint()
    );
    assert_eq!(session.task.prompt, PROMPT, "{}", log.hint());
    assert_eq!(session.workspace.mount_path, WORKDIR, "{}", log.hint());
    harness.shutdown();
}

/// A registration from a daemon that predates the operator decision of
/// 2026-11-18 sends none of the fields, and still reads withheld: empty, never
/// a placeholder. One that knows only some lists only the others.
#[tokio::test]
async fn an_old_style_registration_still_reads_withheld() {
    let log = TestLog::new("old-style");
    let harness = harness().await;
    let id = uuid::Uuid::new_v4().to_string();
    let (status, _) = register(&harness, &id, &identity_only("running"), &log).await;
    assert_eq!(status, 201, "{}", log.hint());
    let (_, detail) = get(&harness, &format!("/api/v1/sessions/{id}"), &log).await;
    let session: ah_rest_api_contract::Session =
        serde_json::from_value(detail.clone()).expect("a Session");
    assert_eq!(
        session.withheld,
        [
            SESSION_WITHHELD_WORKSPACE,
            SESSION_WITHHELD_PROMPT,
            SESSION_WITHHELD_VCS
        ],
        "{detail}; {}",
        log.hint()
    );
    assert_eq!(session.task.prompt, "", "{}", log.hint());
    assert_eq!(session.workspace.mount_path, "", "{}", log.hint());
    assert_eq!(
        (session.vcs.repo_url, session.vcs.branch, session.vcs.commit),
        (None, None, None),
        "{}",
        log.hint()
    );

    // A session outside a repository, launched with a prompt.
    let partial_id = uuid::Uuid::new_v4().to_string();
    let mut partial = identity_only("running");
    partial["prompt"] = json!(PROMPT);
    let (status, _) = register(&harness, &partial_id, &partial, &log).await;
    assert_eq!(status, 201, "{}", log.hint());
    let (_, detail) = get(&harness, &format!("/api/v1/sessions/{partial_id}"), &log).await;
    let session: ah_rest_api_contract::Session =
        serde_json::from_value(detail.clone()).expect("a Session");
    assert_eq!(
        session.withheld,
        [SESSION_WITHHELD_WORKSPACE, SESSION_WITHHELD_VCS],
        "{detail}; {}",
        log.hint()
    );
    assert_eq!(session.task.prompt, PROMPT, "{}", log.hint());
    harness.shutdown();
}

/// A malformed commit, a relative working directory or a credential-bearing
/// repository URL is refused `400`, naming the field and never echoing the
/// value, and creates nothing.
#[tokio::test]
async fn a_malformed_commit_or_relative_working_directory_is_refused_naming_the_field() {
    let log = TestLog::new("refused");
    let harness = harness().await;
    let cases = [
        ("repo.commit", json!({"repo": {"commit": "SECRETnothex"}})),
        (
            "repo.commit",
            json!({"repo": {"commit": COMMIT.to_uppercase()}}),
        ),
        (
            "workingDirectory",
            json!({"workingDirectory": "SECRET/relative/dir"}),
        ),
        (
            "repo.url",
            json!({"repo": {"url": "https://dev:SECRET@github.com/acme/storefront.git"}}),
        ),
        // A prompt with a terminal escape sequence (an OSC 52 clipboard
        // write) or a carriage return; newline and tab are its only controls.
        (
            "prompt",
            json!({"prompt": "SECRET\u{1b}]52;c;cGF5bG9hZA==\u{7}"}),
        ),
        ("prompt", json!({"prompt": "shown\rSECRET"})),
    ];
    for (field, extra) in cases {
        let id = uuid::Uuid::new_v4().to_string();
        let mut body = reported("running");
        for (key, value) in extra.as_object().expect("an object") {
            body[key] = value.clone();
        }
        let (status, text) = register(&harness, &id, &body, &log).await;
        assert_eq!(status, 400, "{field}: {text}; {}", log.hint());
        assert!(text.contains(field), "{field}: {text}; {}", log.hint());
        assert!(!text.contains("SECRET"), "{field}: {text}; {}", log.hint());
        let (status, _) = get(&harness, &format!("/api/v1/sessions/{id}"), &log).await;
        assert_eq!(status, 404, "{field}: nothing is created; {}", log.hint());
    }
    harness.shutdown();
}
