// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M5 (`milestones/2026-12-15-Cloud-Environments.milestones.org`):
//! `CursorService`, Cursor cloud agents and Grok Build as a `CloudService`,
//! against a mock of Cursor's Cloud Agents API.
//!
//! # Mocks
//!
//! - **Cursor's API** is `tests/common/cursor_mock.rs`, a real HTTP server on
//!   127.0.0.1 answering in the OpenAPI's shapes (see its module comment for
//!   why the real service is not used by default). Everything on this side
//!   is real: the golden declaration, the renderer, the digest, the binding
//!   store on disk, and the production reqwest client.
//! - **`grok`** is a shell script standing in for unified `grok 2.0.21`
//!   (whose `cloud send` launched agent `bc-caeb5905-…` on 2026-12-15,
//!   Cursor-Cloud.md) and for the stable `grok 1.0.x` without `cloud`, whose
//!   refusal text is the one `grok 1.0.77` prints on this host. The real
//!   program cannot be used: the one installed has no `cloud`, and a real
//!   send launches a billed agent.

#![allow(clippy::disallowed_methods)] // The failure log prints its path.

#[path = "common/cursor_mock.rs"]
mod cursor_mock;

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use ah_cloud_sessions::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, PendingRequest, ServiceError, SessionRef,
    TaskResult, TaskSpec, UserMessage,
};
use ah_cloud_sessions::cursor_cloud::client::{ApiKey, CursorClient};
use ah_cloud_sessions::cursor_cloud::{CursorService, GrokCloudCli, environment_json};
use ah_cloud_sessions::state::CloudState;
use ah_cloud_sessions::{
    ApplyOutcome, BindingStore, Declaration, RenderedEnvironment, ServiceId, binding, render,
    resolve_access,
};
use axum::http::Method;
use cursor_mock::{CursorMock, KEY};
use serde_json::{Value, json};

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cloud-sessions-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cursor-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture() -> String {
    std::fs::read_to_string(crate_dir().join("tests/fixtures/cloud-environments.toml")).unwrap()
}

fn rendered(text: &str) -> RenderedEnvironment {
    let decl = Declaration::parse(text).unwrap();
    let env = decl.environment("reprobuild").unwrap();
    let access = resolve_access(env, decl.family_of(env), ServiceId::Cursor, &crate_dir()).unwrap();
    render(ServiceId::Cursor, env, &access).unwrap()
}

fn changed_fixture() -> String {
    fixture().replace(
        "\"repro hooks ensure --vcs\"",
        "\"repro hooks ensure --vcs\", \"just warm\"",
    )
}

fn service(mock: &CursorMock) -> CursorService {
    let client = CursorClient::new(mock.base.parse().unwrap(), ApiKey::new(KEY).unwrap()).unwrap();
    CursorService::new(Ok(client))
}

fn task(prompt: &str) -> TaskSpec {
    TaskSpec {
        prompt: prompt.to_owned(),
        repos: vec!["metacraft-labs/reprobuild@agents".to_owned()],
        batch_id: "b1".to_owned(),
        task_key: "issue-42".to_owned(),
    }
}

fn session(id: &str) -> SessionRef {
    SessionRef {
        service: ServiceId::Cursor,
        account: "work".to_owned(),
        session_id: id.to_owned(),
    }
}

fn code(error: &ServiceError) -> String {
    error.code().to_owned()
}

/// Every request carried the key as a bearer, and no text the client
/// produced holds it.
fn assert_key_only_in_authorization(mock: &CursorMock, texts: &[String]) {
    let state = mock.lock();
    assert!(!state.requests.is_empty(), "no request reached the mock");
    for r in &state.requests {
        assert_eq!(
            r.authorization.as_deref(),
            Some(format!("Bearer {KEY}").as_str()),
            "{} {}",
            r.method,
            r.path
        );
        assert!(
            !r.body.to_string().contains(KEY),
            "the key in a body: {}",
            r.path
        );
        assert!(!r.query.contains(KEY), "the key in a query: {}", r.path);
    }
    for text in texts {
        assert!(!text.contains(KEY), "the key in {text}");
    }
}

// ---------------------------------------------------------------------------
// apply

#[tokio::test]
async fn cursor_env_apply_creates_once_then_patches_only_on_drift() {
    let mut log = TestLog::new("apply");
    let mock = CursorMock::start().await;
    let svc = service(&mock);
    let dir = tempfile::tempdir().unwrap();
    let store = BindingStore::at(dir.path().join("bindings.json"));
    let acct = Account("work".into());
    let first = rendered(&fixture());

    let outcome = binding::apply(&svc, &store, &acct, &first, false, false, 10).await.unwrap();
    log.line(format!("{outcome:?}"));
    let ApplyOutcome::Applied { binding: written } = outcome else {
        panic!("expected a write, got {outcome:?}");
    };
    let creates = mock.requests(&Method::POST, "/v1/environments");
    let creates: Vec<_> = creates.iter().filter(|r| r.path == "/v1/environments").collect();
    assert_eq!(creates.len(), 1, "one environment created");
    let body = &creates[0].body;
    assert_eq!(body["owner"], "personal");
    assert_eq!(body["name"], first.service_name.as_str());
    assert_eq!(
        body["repos"],
        json!([{"url": "https://github.com/metacraft-labs/reprobuild"}, {"url": "https://github.com/metacraft-labs/reprobuild-pm"}])
    );
    // The environmentJson is the rendered `.cursor/environment.json`, whose
    // install runs the committed setup (which restores the bundle).
    let sent = body["environmentJson"].as_str().unwrap();
    assert_eq!(sent, environment_json(&first).unwrap());
    let parsed: Value = serde_json::from_str(sent).unwrap();
    assert_eq!(parsed["install"], "bash .cursor/ah-setup.sh");
    assert_eq!(parsed["start"], "repro hooks ensure --vcs");

    let env = mock
        .lock()
        .environments
        .get(&written.environment_id)
        .cloned()
        .expect("the bound environment exists");
    assert_eq!(env.builds, 1, "a build starts after the write");
    assert_eq!(written.digest, first.digest());
    assert_eq!(
        store.get(ServiceId::Cursor, "work", "reprobuild").unwrap(),
        Some(written.clone())
    );

    // Unchanged: no request at all reaches Cursor.
    let before = mock.lock().requests.len();
    let again = binding::apply(&svc, &store, &acct, &rendered(&fixture()), false, false, 20)
        .await
        .unwrap();
    assert!(matches!(again, ApplyOutcome::Unchanged { .. }), "{again:?}");
    assert_eq!(
        mock.lock().requests.len(),
        before,
        "an unchanged digest contacts nobody"
    );

    // Drift: the bound environment is patched in place, not recreated.
    let changed = rendered(&changed_fixture());
    let third = binding::apply(&svc, &store, &acct, &changed, false, false, 30).await.unwrap();
    let ApplyOutcome::Applied { binding: rewritten } = third else {
        panic!("expected a write, got {third:?}");
    };
    assert_eq!(rewritten.environment_id, written.environment_id);
    let patches = mock.requests(&Method::PATCH, "/v1/environments/");
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0].path,
        format!("/v1/environments/{}", written.environment_id)
    );
    assert_eq!(
        patches[0].body,
        json!({"environmentJson": environment_json(&changed).unwrap()})
    );
    assert_eq!(mock.lock().environments.len(), 1, "no second environment");
    assert_eq!(mock.lock().environments[&written.environment_id].builds, 2);
    assert_eq!(
        serde_json::from_str::<Value>(
            &mock.lock().environments[&written.environment_id].environment_json
        )
        .unwrap()["start"],
        "repro hooks ensure --vcs && just warm"
    );
    assert_key_only_in_authorization(&mock, &[format!("{rewritten:?}")]);
}

#[tokio::test]
async fn cursor_env_apply_adopts_an_environment_of_the_same_name_across_pages() {
    let mock = CursorMock::start().await;
    let first = rendered(&fixture());
    // Another environment whose name contains ours comes first, and pages
    // hold one environment each, so the exact match is on the second page.
    mock.add_environment(&format!("{} (old)", first.service_name), "{}");
    let id = mock.add_environment(&first.service_name, "{}");
    mock.lock().env_page_size = 1;
    let svc = service(&mock);
    let dir = tempfile::tempdir().unwrap();
    let store = BindingStore::at(dir.path().join("bindings.json"));

    let outcome = binding::apply(
        &svc,
        &store,
        &Account("work".into()),
        &first,
        false,
        false,
        1,
    )
    .await
    .unwrap();
    let ApplyOutcome::Applied { binding } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        binding.environment_id, id,
        "the existing environment is adopted"
    );
    assert!(
        mock.requests(&Method::POST, "/v1/environments")
            .iter()
            .all(|r| r.path != "/v1/environments"),
        "nothing is created"
    );
    let lists = mock.requests(&Method::GET, "/v1/environments");
    assert!(
        lists.iter().any(|r| r.query.contains("cursor=")),
        "the second page was read"
    );
    assert!(
        lists.iter().all(|r| r.query.contains("query=")),
        "the listing is narrowed by name"
    );
    assert_eq!(
        mock.lock().environments[&id].environment_json,
        environment_json(&first).unwrap()
    );
}

#[tokio::test]
async fn cursor_env_apply_recreates_a_bound_environment_deleted_in_the_dashboard() {
    let mock = CursorMock::start().await;
    let svc = service(&mock);
    let first = rendered(&fixture());
    let stale = Binding {
        service: ServiceId::Cursor,
        account: "work".into(),
        environment: "reprobuild".into(),
        environment_id: "8f14e45f-ceea-4e6b-9c3a-1d2e3f4a5b6c".into(),
        digest: "sha256:old".into(),
        applied_at_ms: 1,
        allow_unfit: false,
    };
    let fresh = svc
        .apply_environment(&Account("work".into()), &first, Some(&stale))
        .await
        .unwrap();
    assert_ne!(fresh.environment_id, stale.environment_id);
    assert_eq!(
        mock.requests(&Method::PATCH, "/v1/environments/").len(),
        1,
        "the bound id was tried first"
    );
    assert!(mock.lock().environments.contains_key(&fresh.environment_id));
}

#[tokio::test]
async fn cursor_env_apply_takes_the_id_a_name_conflict_answers() {
    let mock = CursorMock::start().await;
    let svc = service(&mock);
    let first = rendered(&fixture());
    let id = mock.add_environment(&first.service_name, "{}");
    // The listing misses it (Cursor's listing may skip unverified team
    // environments), so the create meets the name.
    mock.inject(Method::GET, "/v1/environments", 200, json!({"items": []}));
    let bound = svc.apply_environment(&Account("work".into()), &first, None).await.unwrap();
    assert_eq!(bound.environment_id, id);
    assert_eq!(mock.lock().environments.len(), 1);
}

#[tokio::test]
async fn cursor_env_apply_failures_record_no_binding() {
    let mock = CursorMock::start().await;
    let svc = service(&mock);
    let dir = tempfile::tempdir().unwrap();
    let store = BindingStore::at(dir.path().join("bindings.json"));
    let first = rendered(&fixture());
    mock.inject(
        Method::POST,
        "/v1/environments",
        400,
        json!({"error": {"code": "repository_access", "message": "Cursor cannot reach metacraft-labs/reprobuild"}}),
    );
    let err = binding::apply(
        &svc,
        &store,
        &Account("work".into()),
        &first,
        false,
        false,
        1,
    )
    .await
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("repository_access"), "{text}");
    assert!(store.load().unwrap().is_empty());

    // The write succeeded but the build was refused: still no binding, so the
    // next apply writes (idempotently) again.
    let created_id = {
        let svc2 = service(&mock);
        mock.inject(Method::GET, "/v1/environments", 200, json!({"items": []}));
        let probe = svc2.apply_environment(&Account("work".into()), &first, None).await.unwrap();
        probe.environment_id
    };
    mock.inject(
        Method::POST,
        &format!("/v1/environments/{created_id}/builds"),
        403,
        json!({"error": {"code": "plan_required", "message": "Cloud agents need a paid plan"}}),
    );
    let err = binding::apply(
        &svc,
        &store,
        &Account("work".into()),
        &first,
        false,
        false,
        2,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("plan_required"), "{err}");
    assert!(store.load().unwrap().is_empty());

    // A rendering of another service is refused before any call.
    let before = mock.lock().requests.len();
    let decl = Declaration::parse(&fixture()).unwrap();
    let env = decl.environment("reprobuild").unwrap();
    let access = resolve_access(env, decl.family_of(env), ServiceId::Codex, &crate_dir()).unwrap();
    let codex = render(ServiceId::Codex, env, &access).unwrap();
    let err = svc.apply_environment(&Account("work".into()), &codex, None).await.unwrap_err();
    assert_eq!(code(&err), "invalid_declaration");
    assert_eq!(mock.lock().requests.len(), before);
}

// ---------------------------------------------------------------------------
// launch, follow, send, result

#[tokio::test]
async fn cursor_launch_in_the_bound_environment_then_follow_and_read_the_pull_request() {
    let mut log = TestLog::new("launch");
    let mock = CursorMock::start().await;
    let svc = service(&mock).with_model(Some("grok-4.7".to_owned()));
    let acct = Account("work".into());
    let bound = svc.apply_environment(&acct, &rendered(&fixture()), None).await.unwrap();

    let s = svc.launch(&acct, &bound, &task("Fix issue 42")).await.unwrap();
    log.line(format!("{s:?}"));
    assert!(s.session_id.starts_with("bc-"), "{s:?}");
    let agent = mock.only_agent();
    assert_eq!(agent.id, s.session_id);
    assert_eq!(
        agent.env_name.as_deref(),
        Some(rendered(&fixture()).service_name.as_str())
    );
    assert!(
        agent.repos.is_empty(),
        "a named environment carries the repositories"
    );
    assert!(
        agent.auto_create_pr,
        "Cursor opens the pull request land reads"
    );
    assert_eq!(agent.name.as_deref(), Some("issue-42"));
    assert_eq!(agent.model.as_deref(), Some("grok-4.7"));
    assert_eq!(agent.runs[0].prompt, "Fix issue 42");

    // Follow: one event per change of state, none while it holds.
    let (events, cursor) = svc.poll(&s, Cursor::default()).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, CloudState::Running);
    assert_eq!(events[0].detail, "CREATING");
    assert!(events[0].at_ms.is_some());
    let (events, cursor) = svc.poll(&s, cursor).await.unwrap();
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(svc.result(&s).await.unwrap(), TaskResult::None);

    mock.push_branch(
        &s.session_id,
        "github.com/metacraft-labs/reprobuild",
        "cursor/fix-42-a1b2",
        None,
    );
    mock.set_run_status(&s.session_id, "FINISHED", Some("Fixed."));
    let (events, cursor) = svc.poll(&s, cursor).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, CloudState::Finished);
    assert_eq!(
        svc.result(&s).await.unwrap(),
        TaskResult::Branch {
            repo: Some("https://github.com/metacraft-labs/reprobuild".to_owned()),
            branch: "cursor/fix-42-a1b2".to_owned()
        }
    );
    mock.push_branch(
        &s.session_id,
        "github.com/metacraft-labs/reprobuild",
        "cursor/fix-42-a1b2",
        Some("https://github.com/metacraft-labs/reprobuild/pull/9"),
    );
    assert_eq!(
        svc.result(&s).await.unwrap(),
        TaskResult::PullRequest {
            url: "https://github.com/metacraft-labs/reprobuild/pull/9".to_owned()
        }
    );

    // Archived in the dashboard: archived, whatever the run says.
    mock.archive(&s.session_id);
    let (events, _) = svc.poll(&s, cursor).await.unwrap();
    assert_eq!(events[0].state, CloudState::Archived);
    assert_key_only_in_authorization(&mock, &[]);
}

#[tokio::test]
async fn cursor_launch_without_a_bound_environment_names_the_repositories() {
    let mock = CursorMock::start().await;
    let svc = service(&mock);
    let unbound = Binding {
        service: ServiceId::Cursor,
        account: "work".into(),
        environment: String::new(),
        environment_id: String::new(),
        digest: String::new(),
        applied_at_ms: 0,
        allow_unfit: false,
    };
    svc.launch(&Account("work".into()), &unbound, &task("Do it")).await.unwrap();
    let agent = mock.only_agent();
    assert_eq!(agent.env_name, None);
    assert_eq!(
        agent.repos,
        vec![
            json!({"url": "https://github.com/metacraft-labs/reprobuild", "startingRef": "agents"})
        ]
    );
    assert_eq!(agent.model, None, "no model: Cursor's configured default");

    // An empty prompt, or no repository and no environment, is refused
    // before any call.
    let before = mock.lock().requests.len();
    let err = svc.launch(&Account("work".into()), &unbound, &task("  ")).await.unwrap_err();
    assert_eq!(code(&err), "usage");
    let mut no_repo = task("x");
    no_repo.repos.clear();
    let err = svc.launch(&Account("work".into()), &unbound, &no_repo).await.unwrap_err();
    assert_eq!(code(&err), "usage");
    assert_eq!(mock.lock().requests.len(), before);
}

#[tokio::test]
async fn cursor_send_steers_an_active_run_and_follows_up_a_finished_one() {
    let mock = CursorMock::start().await;
    let svc = service(&mock);
    let acct = Account("work".into());
    let bound = svc.apply_environment(&acct, &rendered(&fixture()), None).await.unwrap();
    let s = svc.launch(&acct, &bound, &task("Start")).await.unwrap();

    // Active run: the plain follow-up is refused (agent_busy) and steered.
    svc.send(&s, &UserMessage("Also add a test".into())).await.unwrap();
    let agent = mock.only_agent();
    assert_eq!(agent.steers, vec!["Also add a test".to_owned()]);
    assert_eq!(agent.runs.len(), 1);
    let posts = mock.requests(&Method::POST, &format!("/v1/agents/{}/runs", s.session_id));
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[0].body,
        json!({"prompt": {"text": "Also add a test"}})
    );
    assert_eq!(
        posts[1].body,
        json!({"prompt": {"text": "Also add a test"}, "delivery": "steer"})
    );

    // Finished: a new run.
    mock.set_run_status(&s.session_id, "FINISHED", None);
    svc.send(&s, &UserMessage("Now the docs".into())).await.unwrap();
    let agent = mock.only_agent();
    assert_eq!(agent.runs.len(), 2);
    assert_eq!(agent.runs[1].prompt, "Now the docs");
    let (events, _) = svc.poll(&s, Cursor::default()).await.unwrap();
    assert_eq!(
        events[0].state,
        CloudState::Running,
        "the newest run is followed"
    );

    // Archived: refused with the stable code.
    mock.set_run_status(&s.session_id, "FINISHED", None);
    mock.archive(&s.session_id);
    let err = svc.send(&s, &UserMessage("more".into())).await.unwrap_err();
    assert_eq!(code(&err), "session_archived");

    // No approvals on Cursor.
    let err = svc
        .answer(
            &s,
            &PendingRequest {
                request_id: "r".into(),
                tool: None,
                input: None,
            },
            Answer::Allow,
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), "unsupported");
    assert!(
        !svc.capabilities().answer
            && svc.capabilities().launch
            && svc.capabilities().apply_environment
    );
}

// ---------------------------------------------------------------------------
// auth and errors

#[tokio::test]
async fn cursor_auth_and_error_paths_have_stable_codes_and_never_show_the_key() {
    let mock = CursorMock::start().await;

    // A refused key: Cursor's 401 form.
    let wrong = CursorClient::new(
        mock.base.parse().unwrap(),
        ApiKey::new("key_wrong").unwrap(),
    )
    .unwrap();
    let svc = CursorService::new(Ok(wrong));
    let err = svc
        .poll(
            &session("bc-00000000-0000-4000-8000-000000000001"),
            Cursor::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), "login_expired");
    assert!(err.to_string().contains("Invalid User API Key"), "{err}");

    // No key: refused before any request.
    let before = mock.lock().requests.len();
    let lookup = |name: &str| match name {
        "AH_CURSOR_API_BASE_URL" => Some(mock.base.clone()),
        _ => None,
    };
    let svc = CursorService::from_lookup(&lookup, None);
    let err = svc.launch(&Account("w".into()), &unbound(), &task("x")).await.unwrap_err();
    assert_eq!(code(&err), "login_missing");
    assert!(err.to_string().contains("CURSOR_API_KEY"), "{err}");
    assert_eq!(mock.lock().requests.len(), before);

    // A base URL that would send the key in the clear is refused.
    let lookup = |name: &str| match name {
        "AH_CURSOR_API_BASE_URL" => Some("http://api.example.com".to_owned()),
        "CURSOR_API_KEY" => Some(KEY.to_owned()),
        _ => None,
    };
    let err = CursorService::from_lookup(&lookup, None).api().unwrap_err();
    assert_eq!(code(&err), "invalid_base_url");

    let svc = service(&mock);
    // Not found, and an id that cannot be Cursor's (no request).
    let err = svc
        .result(&session("bc-00000000-0000-4000-8000-00000000dead"))
        .await
        .unwrap_err();
    assert_eq!(code(&err), "not_found");
    let before = mock.lock().requests.len();
    let err = svc.result(&session("../v1/me")).await.unwrap_err();
    assert_eq!(code(&err), "invalid_session_id");
    assert_eq!(mock.lock().requests.len(), before);

    // A server error echoing the key: the key is scrubbed from the text.
    mock.inject(
        Method::GET,
        "/v1/environments",
        500,
        json!({"error": {"code": "internal_error", "message": format!("boom for {KEY}")}}),
    );
    let err = svc.list_environments(&Account("w".into())).await.unwrap_err();
    assert_eq!(code(&err), "service_error");
    assert!(!err.to_string().contains(KEY), "{err}");
    assert!(err.to_string().contains("<redacted>"), "{err}");

    // Rate limited.
    mock.inject(
        Method::GET,
        "/v1/environments",
        429,
        json!({"error": {"code": "rate_limit_exceeded", "message": "slow down"}}),
    );
    let err = svc.list_environments(&Account("w".into())).await.unwrap_err();
    assert_eq!(code(&err), "rate_limited");

    // A body that is not the API's: the reason names the call.
    mock.inject(Method::GET, "/v1/me", 200, json!(["not", "an", "object"]));
    let api = svc.api().unwrap();
    assert!(api.me().await.is_ok(), "me answers any JSON value");
    mock.inject(Method::GET, "/v1/agents", 200, json!({"no_items": true}));
    let err = api.list_agents(5).await.unwrap_err();
    assert_eq!(err.code(), "invalid_response");

    // Unreachable.
    let dead = CursorClient::new(
        "http://127.0.0.1:9".parse().unwrap(),
        ApiKey::new(KEY).unwrap(),
    )
    .unwrap();
    let err = CursorService::new(Ok(dead))
        .list_environments(&Account("w".into()))
        .await
        .unwrap_err();
    assert_eq!(code(&err), "transport");
    assert!(!err.to_string().contains(KEY));
}

fn unbound() -> Binding {
    Binding {
        service: ServiceId::Cursor,
        account: "w".into(),
        environment: String::new(),
        environment_id: String::new(),
        digest: String::new(),
        applied_at_ms: 0,
        allow_unfit: false,
    }
}

// ---------------------------------------------------------------------------
// the `grok cloud send` route

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn cursor_launch_without_a_key_goes_through_grok_cloud_send() {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    let args_log = dir.path().join("args.log");
    let grok = script(
        dir.path(),
        "grok",
        &format!(
            "pwd > '{log}'; for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{log}'; done\n\
             echo 'Cloud agent started: https://cursor.com/agents/bc-caeb5905-553e-4dbd-995b-f2df9a483a70'\n",
            log = args_log.display()
        ),
    );
    let lookup = |name: &str| match name {
        "AH_CURSOR_GROK_BIN" => Some(grok.display().to_string()),
        "AH_CURSOR_MODEL" => Some("grok-4.7".to_owned()),
        _ => None,
    };
    let svc = CursorService::from_lookup(&lookup, Some(checkout.clone()));
    let s = svc
        .launch(&Account("x".into()), &unbound(), &task("Measure the VM"))
        .await
        .unwrap();
    assert_eq!(s.session_id, "bc-caeb5905-553e-4dbd-995b-f2df9a483a70");
    let logged = std::fs::read_to_string(&args_log).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(
        Path::new(lines[0]).canonicalize().unwrap(),
        checkout.canonicalize().unwrap()
    );
    assert_eq!(
        &lines[1..],
        [
            "cloud",
            "send",
            "--model",
            "grok-4.7",
            "-m",
            "Measure the VM"
        ]
    );

    // Following still needs the API key.
    let err = svc.poll(&s, Cursor::default()).await.unwrap_err();
    assert_eq!(code(&err), "login_missing");

    // No model: refused before running grok.
    std::fs::remove_file(&args_log).unwrap();
    let lookup_no_model = |name: &str| match name {
        "AH_CURSOR_GROK_BIN" => Some(grok.display().to_string()),
        _ => None,
    };
    let err = CursorService::from_lookup(&lookup_no_model, Some(checkout.clone()))
        .launch(&Account("x".into()), &unbound(), &task("x"))
        .await
        .unwrap_err();
    assert_eq!(code(&err), "usage");
    assert!(!args_log.exists(), "grok was not run");
}

#[tokio::test]
async fn cursor_grok_without_cloud_or_without_an_id_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    // grok 1.0.77's own refusal (this host, 2026-12-17).
    let old = script(
        dir.path(),
        "grok-1",
        "echo \"error: unexpected argument 'send' found\" >&2; echo >&2; echo 'Usage: grok [OPTIONS] [PROMPT] [COMMAND]' >&2; exit 2\n",
    );
    let cli = GrokCloudCli {
        program: old,
        checkout: dir.path().to_path_buf(),
    };
    let svc = CursorService::new(Err(
        ah_cloud_sessions::cursor_cloud::CursorError::LoginMissing,
    ))
    .with_model(Some("grok-4.7".into()))
    .with_cli(Some(cli));
    let err = svc.launch(&Account("x".into()), &unbound(), &task("x")).await.unwrap_err();
    assert_eq!(code(&err), "unsupported");
    assert!(err.to_string().contains("2.0.21"), "{err}");

    let silent = script(dir.path(), "grok-2", "echo 'queued'\n");
    let svc = svc.with_cli(Some(GrokCloudCli {
        program: silent,
        checkout: dir.path().to_path_buf(),
    }));
    let err = svc.launch(&Account("x".into()), &unbound(), &task("x")).await.unwrap_err();
    assert_eq!(code(&err), "invalid_response");

    let failing = script(
        dir.path(),
        "grok-3",
        "echo 'error: branch main is not on the remote' >&2; exit 1\n",
    );
    let svc = svc.with_cli(Some(GrokCloudCli {
        program: failing,
        checkout: dir.path().to_path_buf(),
    }));
    let err = svc.launch(&Account("x".into()), &unbound(), &task("x")).await.unwrap_err();
    assert_eq!(code(&err), "launch_refused");
    assert!(err.to_string().contains("not on the remote"), "{err}");
}
