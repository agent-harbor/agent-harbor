// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/tasks` and `POST /api/v1/sessions` refuse a `sandbox` that
//! names `profile: "disabled"` beside any other key, with `400` naming the
//! conflicting keys (`specs/REST-Service/API.md`, `sandbox.profile`; Sandbox
//! Profiles SBP-M3, approved 2026-12-02). `disabled` runs the agents without a
//! sandbox, so its launcher gets `--no-sandbox` alone and a posture key beside
//! it could never apply; before, such keys were dropped without a word.
//!
//! Driven through the real handlers over HTTP, so a refusal that exists in
//! `refuse_posture_with_disabled_sandbox` but is not reached from a route is
//! caught here. The controls: `disabled` alone is accepted, and a sandboxed
//! request (no profile, or `local`) with the same posture keys is accepted as
//! before.
//!
//! Both routes also refuse a hidden or an overlaid place (`blacklist-paths`,
//! `overlay-paths`) in a sandbox mode that does not apply it, naming the
//! setting, the entry and the mode that does.
//!
//! No mocks: the real server, configuration and handlers; the server is the
//! read-only dependency set, which starts no task execution (nothing here
//! needs an agent to run).

use std::path::Path;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

struct Harness {
    base_url: String,
    handle: JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server() -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: DeploymentMode::SingleUser,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Harness {
        base_url,
        handle,
        _tmp: tmp,
    }
}

fn task_body(workspace: &Path, sandbox: Value) -> Value {
    json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
        "sandbox": sandbox,
    })
}

async fn post(harness: &Harness, route: &str, body: &Value) -> (StatusCode, String) {
    let response = Client::new()
        .post(format!("{}{route}", harness.base_url))
        .json(body)
        .send()
        .await
        .expect("post");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// The refusal's own words, so a control can show it was not refused for it.
const REFUSAL: &str = "runs the agents without a sandbox";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_with_a_disabled_sandbox_and_posture_keys_is_refused_naming_them() {
    let harness = spawn_server().await;
    let workspace = tempfile::tempdir().expect("workspace");

    let (status, text) = post(
        &harness,
        "/api/v1/tasks",
        &task_body(
            workspace.path(),
            json!({ "profile": "disabled", "allow-network": true, "rw-paths": ["/srv/cache"] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains(REFUSAL), "{text}");
    assert!(text.contains("sandbox.allow-network"), "{text}");
    assert!(text.contains("sandbox.rw-paths"), "{text}");

    // A top-level `sudo` is a posture key in the request as sent (the route
    // folds it into `sandbox.sudo`), refused beside `disabled` the same way.
    let mut with_sudo = task_body(workspace.path(), json!({ "profile": "disabled" }));
    with_sudo["sudo"] = json!({ "allow-dynamic": true });
    let (status, text) = post(&harness, "/api/v1/tasks", &with_sudo).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains(REFUSAL), "{text}");
    assert!(text.contains("remove sudo"), "{text}");
    // …and a top-level `sudo` beside a sandboxed profile is not refused for its
    // posture; this server has no authentication, so it takes none from anybody.
    let mut sandboxed_sudo = task_body(workspace.path(), json!({ "profile": "local" }));
    sandboxed_sudo["sudo"] = json!({ "allow-dynamic": true });
    let (status, text) = post(&harness, "/api/v1/tasks", &sandboxed_sudo).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert!(!text.contains(REFUSAL), "{text}");

    // `disabled` alone is the explicit request for no sandbox: accepted.
    let (status, text) = post(
        &harness,
        "/api/v1/tasks",
        &task_body(workspace.path(), json!({ "profile": "disabled" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{text}");

    // A sandboxed request with the same posture keys keeps today's behaviour.
    for sandbox in [
        json!({ "allow-network": true, "rw-paths": ["/srv/cache"] }),
        json!({ "profile": "local", "allow-network": true, "rw-paths": ["/srv/cache"] }),
    ] {
        let (status, text) = post(
            &harness,
            "/api/v1/tasks",
            &task_body(workspace.path(), sandbox.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{sandbox}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_with_a_disabled_sandbox_and_posture_keys_is_refused_naming_them() {
    let harness = spawn_server().await;
    let session = |sandbox: Value| json!({ "prompt": "a session", "sandbox": sandbox });

    let (status, text) = post(
        &harness,
        "/api/v1/sessions",
        &session(json!({ "profile": "disabled", "mode": "static" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains(REFUSAL), "{text}");
    assert!(text.contains("sandbox.mode"), "{text}");

    for sandbox in [
        json!({ "profile": "disabled" }),
        json!({ "mode": "static" }),
    ] {
        let (status, text) = post(&harness, "/api/v1/sessions", &session(sandbox.clone())).await;
        assert!(
            !text.contains(REFUSAL),
            "{sandbox} is not refused for the disabled rule: {status} {text}"
        );
    }
}

/// Both routes refuse `blacklist-paths` and `overlay-paths` in the dynamic mode,
/// the default, and accept them in the static mode; an empty list is accepted
/// in either.
#[cfg(target_os = "linux")] // elsewhere no mode applies them
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_list_the_mode_does_not_apply_is_refused_by_both_routes() {
    let harness = spawn_server().await;
    let workspace = tempfile::tempdir().expect("workspace");
    for route in ["/api/v1/tasks", "/api/v1/sessions"] {
        let body = |sandbox: Value| match route {
            "/api/v1/tasks" => task_body(workspace.path(), sandbox),
            _ => json!({ "prompt": "a session", "sandbox": sandbox }),
        };
        for key in ["blacklist-paths", "overlay-paths"] {
            let refusal = format!("sandbox.{key} names");
            for sandbox in [
                json!({ key: ["/srv/place"] }),
                json!({ "mode": "dynamic", key: ["/srv/place"] }),
            ] {
                let (status, text) = post(&harness, route, &body(sandbox.clone())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {sandbox}: {text}");
                for part in [refusal.as_str(), "/srv/place", "the static mode"] {
                    assert!(text.contains(part), "{route} {sandbox}: {part:?}: {text}");
                }
            }
            for sandbox in [
                json!({ "mode": "static", key: ["/srv/place"] }),
                json!({ key: [] }),
            ] {
                let (status, text) = post(&harness, route, &body(sandbox.clone())).await;
                assert!(!text.contains(&refusal), "{route} {sandbox}: {text}");
                if route == "/api/v1/tasks" {
                    assert_eq!(status, StatusCode::CREATED, "{sandbox}: {text}");
                }
            }
        }
    }
}

/// An orchestrated engine starts its sub-sessions itself, without the two
/// lists, so its task is refused in the static mode as well, naming the
/// setting. Controls: the same task without the list, and a native one with it,
/// are not refused for a list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orchestrated_task_with_a_path_list_is_refused() {
    let harness = spawn_server().await;
    let workspace = tempfile::tempdir().expect("workspace");
    for key in ["blacklist-paths", "overlay-paths"] {
        for (engine, entries, refused) in [
            ("agent-harbor", json!(["/srv/place"]), true),
            ("manager-harness", json!(["/srv/place"]), true),
            ("agent-harbor", json!([]), false),
            #[cfg(target_os = "linux")] // elsewhere no mode applies them
            ("native", json!(["/srv/place"]), false),
        ] {
            let sandbox = json!({ "mode": "static", key: entries.clone() });
            let mut body = task_body(workspace.path(), sandbox);
            body["taskExecutor"] = json!({ "engine": engine });
            // An orchestrated task needs a workspace: without one it is turned
            // down after this rule, so no control starts the loop driver.
            body.as_object_mut().expect("an object").remove("workspace_path");
            let (status, text) = post(&harness, "/api/v1/tasks", &body).await;
            let named = text.contains(&format!("sandbox.{key} names"));
            assert_eq!(named, refused, "{engine} {key} {entries}: {status} {text}");
            if refused {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{engine} {key}: {text}");
                assert!(text.contains("an orchestrated task"), "{engine}: {text}");
            }
        }
    }
}

/// Both routes refuse a sandbox profile the server does not support, naming it
/// and what to do instead, also when a task's execution profile names it.
/// Controls: `local` and `disabled` are not refused for the profile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unsupported_sandbox_profile_is_refused_by_both_routes() {
    let harness = spawn_server().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let task = |name: &str| task_body(workspace.path(), json!({ "profile": name }));
    let session = |name: &str| json!({ "prompt": "a session", "sandbox": { "profile": name } });
    let mut by_execution_profile = task("default-tight");
    let fields = by_execution_profile.as_object_mut().expect("an object");
    fields.remove("sandbox");
    fields.insert(
        "executionProfile".to_string(),
        json!({ "overrides": { "sandbox-profile": "default-tight" } }),
    );
    for (what, route, body) in [
        ("a task", "/api/v1/tasks", task("default-tight")),
        (
            "a task's execution profile",
            "/api/v1/tasks",
            by_execution_profile,
        ),
        ("a session", "/api/v1/sessions", session("default-tight")),
    ] {
        let (status, text) = post(&harness, route, &body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{what} must be refused the profile: {text}"
        );
        for part in [
            "default-tight",
            "is not supported by the server",
            "nothing was started",
            "ah agent start --sandbox-profile",
        ] {
            assert!(text.contains(part), "{what}: {part:?}: {text}");
        }
    }
    for name in ["local", "disabled"] {
        let (status, text) = post(&harness, "/api/v1/tasks", &task(name)).await;
        assert_eq!(status, StatusCode::CREATED, "{name}: {text}");
        let (_, text) = post(&harness, "/api/v1/sessions", &session(name)).await;
        assert!(
            !text.contains("is not supported by the server"),
            "{name}: {text}"
        );
    }
}
