// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! `GET /api/v1/autocomplete`, `GET /api/v1/prompt-history` and the fixes to
//! `GET /api/v1/repositories/{id}/autocomplete` (specs/REST-Service/API.md
//! § Composer Autocomplete, § Prompt History, § Repository Autocomplete; the
//! operator, 2026-11-24: "The REST API related to it must be feature
//! complete"), against a real server over a real git checkout.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_core::DatabaseManager;
use ah_rest_api_contract::AutocompleteResponse;
use ah_rest_api_contract::composer_autocomplete::{
    ComposerAutocompleteItemKind, ComposerAutocompleteResponse, ComposerAutocompleteTrigger,
    PromptHistoryResponse,
};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};
use tempfile::TempDir;

struct TestRepo {
    _tempdir: TempDir,
    root: PathBuf,
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed with {status}");
}

/// A checkout with tracked files, a hidden file and three workflows.
fn create_test_repo() -> TestRepo {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let root = tempdir.path().join("repo");
    std::fs::create_dir_all(root.join("src/view_model")).expect("dirs");
    std::fs::create_dir_all(root.join(".agents/workflows")).expect("workflows dir");
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("file");
    std::fs::write(root.join("src/view_model/autocomplete.rs"), "\n").expect("file");
    std::fs::write(root.join(".hidden.txt"), "hidden\n").expect("file");
    std::fs::write(
        root.join(".agents/workflows/review.txt"),
        "Review the branch\n",
    )
    .expect("wf");
    std::fs::write(
        root.join(".agents/workflows/release.yaml"),
        "description: Cut a release\n",
    )
    .expect("wf");
    {
        use std::os::unix::fs::PermissionsExt;
        let script = root.join(".agents/workflows/deploy.sh");
        std::fs::write(&script, "#!/bin/sh\n").expect("wf");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    git(&root, &["init", "--quiet"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "--quiet", "-m", "init"]);
    TestRepo {
        _tempdir: tempdir,
        root,
    }
}

async fn spawn_server_with_repo(repo_root: &Path) -> (String, tokio::task::JoinHandle<()>, i64) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("port");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let repo = ah_repo::VcsRepo::new(repo_root).expect("repo");
    let repo_id = DatabaseManager::with_database((*state.db).clone())
        .get_or_create_repo(&repo)
        .await
        .expect("register repo");
    let server = Server::with_state(config, state).await.expect("server");
    let base = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while client
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .map_or(true, |r| !r.status().is_success())
    {
        assert!(tokio::time::Instant::now() < deadline, "server not healthy");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    (base, handle, repo_id)
}

async fn complete(base: &str, query: &[(&str, &str)]) -> reqwest::Response {
    let mut url = reqwest::Url::parse(&format!("{base}/api/v1/autocomplete")).expect("url");
    url.query_pairs_mut().extend_pairs(query);
    Client::new().get(url).send().await.expect("request")
}

#[tokio::test]
async fn at_completes_tracked_files_with_the_trigger_in_the_replacement_and_a_ghost() {
    let repo = create_test_repo();
    let (base, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let id = repo_id.to_string();

    let resp = complete(
        &base,
        &[
            ("trigger", "at"),
            ("needle", "autoc"),
            ("repository_id", &id),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: ComposerAutocompleteResponse = resp.json().await.expect("json");
    assert_eq!(body.trigger, Some(ComposerAutocompleteTrigger::At));
    let first = body.items.first().expect("an item");
    assert_eq!(first.label, "src/view_model/autocomplete.rs");
    assert_eq!(first.replacement, "@src/view_model/autocomplete.rs");
    assert_eq!(first.kind, ComposerAutocompleteItemKind::File);
    assert!(body.ghost.is_some());
    assert_eq!(body.token_start, None);

    // A directory keeps the menu open.
    let resp = complete(
        &base,
        &[
            ("trigger", "at"),
            ("needle", "view_mo"),
            ("repository_id", &id),
        ],
    )
    .await;
    let body: ComposerAutocompleteResponse = resp.json().await.expect("json");
    assert!(
        body.items.iter().any(|i| i.kind == ComposerAutocompleteItemKind::Directory
            && i.keep_open
            && i.label.ends_with('/')),
        "{body:?}"
    );
    handle.abort();
}

#[tokio::test]
async fn the_line_form_finds_the_token_and_answers_its_span_in_utf16() {
    let repo = create_test_repo();
    let (base, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let id = repo_id.to_string();

    // "é" is one UTF-16 unit and two bytes: the span is in UTF-16 units.
    let resp = complete(&base, &[("line", "é fix @src/ma"), ("repository_id", &id)]).await;
    let body: ComposerAutocompleteResponse = resp.json().await.expect("json");
    assert_eq!(body.trigger, Some(ComposerAutocompleteTrigger::At));
    assert_eq!(body.needle, "src/ma");
    assert_eq!((body.token_start, body.token_end), (Some(6), Some(13)));
    assert!(body.items.iter().any(|i| i.label == "src/main.rs"));

    // On no token: no trigger and no items, never an error.
    let resp = complete(&base, &[("line", "a //x"), ("repository_id", &id)]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: ComposerAutocompleteResponse = resp.json().await.expect("json");
    assert_eq!(body.trigger, None);
    assert!(body.items.is_empty());
    handle.abort();
}

#[tokio::test]
async fn slash_lists_every_workflow_kind_and_backtick_offers_builtins_with_descriptions() {
    let repo = create_test_repo();
    let (base, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let id = repo_id.to_string();

    let resp = complete(
        &base,
        &[("trigger", "slash"), ("needle", ""), ("repository_id", &id)],
    )
    .await;
    let body: ComposerAutocompleteResponse = resp.json().await.expect("json");
    let workflows: Vec<(&str, Option<&str>)> =
        body.items.iter().map(|i| (i.label.as_str(), i.detail.as_deref())).collect();
    assert!(
        workflows.contains(&("review", Some("Review the branch"))),
        "{workflows:?}"
    );
    assert!(
        workflows.contains(&("release", Some("Cut a release"))),
        "{workflows:?}"
    );
    assert!(
        workflows.iter().any(|(n, _)| *n == "deploy"),
        "{workflows:?}"
    );
    assert!(body.items.iter().all(|i| i.kind == ComposerAutocompleteItemKind::Workflow));

    let resp = complete(
        &base,
        &[
            ("trigger", "backtick"),
            ("needle", "c"),
            ("repository_id", &id),
        ],
    )
    .await;
    let body: ComposerAutocompleteResponse = resp.json().await.expect("json");
    let cd = body.items.iter().find(|i| i.label == "cd").expect("the cd builtin");
    assert_eq!(cd.replacement, "`cd`");
    assert!(cd.detail.is_some());
    handle.abort();
}

#[tokio::test]
async fn malformed_requests_are_refused() {
    let repo = create_test_repo();
    let (base, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let id = repo_id.to_string();

    for query in [
        // No context.
        vec![("trigger", "at"), ("needle", "x")],
        // Two contexts.
        vec![
            ("trigger", "at"),
            ("needle", "x"),
            ("repository_id", id.as_str()),
            ("workspace_id", "w"),
        ],
        // Both token forms.
        vec![
            ("trigger", "at"),
            ("needle", "x"),
            ("line", "@x"),
            ("repository_id", id.as_str()),
        ],
        // Session mode without a session.
        vec![
            ("trigger", "at"),
            ("needle", "x"),
            ("mode", "session"),
            ("repository_id", id.as_str()),
        ],
    ] {
        assert_eq!(
            complete(&base, &query).await.status(),
            StatusCode::BAD_REQUEST,
            "{query:?}"
        );
    }
    let resp = complete(
        &base,
        &[
            ("trigger", "at"),
            ("needle", "x"),
            ("repository_id", "999999"),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = complete(
        &base,
        &[
            ("trigger", "at"),
            ("needle", "x"),
            ("session_id", "no-such-session"),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    handle.abort();
}

#[tokio::test]
async fn the_repository_route_ranks_files_fuzzily_hides_dotfiles_on_request_and_lists_all_workflows()
 {
    let repo = create_test_repo();
    let (base, handle, repo_id) = spawn_server_with_repo(&repo.root).await;
    let get = |query: Vec<(&'static str, &'static str)>| {
        let base = base.clone();
        async move {
            let mut url = reqwest::Url::parse(&format!(
                "{base}/api/v1/repositories/{repo_id}/autocomplete"
            ))
            .expect("url");
            url.query_pairs_mut().extend_pairs(query);
            let resp = Client::new().get(url).send().await.expect("request");
            assert_eq!(resp.status(), StatusCode::OK);
            resp.json::<AutocompleteResponse>().await.expect("json")
        }
    };

    let body = get(vec![("q", "vmauto"), ("types", "files")]).await;
    let files = body.files.expect("files");
    assert_eq!(files[0].path, "src/view_model/autocomplete.rs", "{files:?}");

    let body = get(vec![
        ("q", "hid"),
        ("types", "files"),
        ("include_hidden", "false"),
    ])
    .await;
    assert!(!body.files.expect("files").iter().any(|f| f.path == ".hidden.txt"));
    let body = get(vec![("q", "hid"), ("types", "files")]).await;
    assert!(body.files.expect("files").iter().any(|f| f.path == ".hidden.txt"));

    let body = get(vec![("q", ""), ("types", "workflows")]).await;
    let names: Vec<String> =
        body.workflows.expect("workflows").into_iter().map(|w| w.name).collect();
    for name in ["deploy", "release", "review"] {
        assert!(names.iter().any(|n| n == name), "{names:?}");
    }
    handle.abort();
}

#[tokio::test]
async fn prompt_history_answers_newest_first_and_refuses_session_mode_without_a_session() {
    let repo = create_test_repo();
    let (base, handle, _) = spawn_server_with_repo(&repo.root).await;
    let client = Client::new();
    let resp = client
        .get(format!("{base}/api/v1/prompt-history"))
        .send()
        .await
        .expect("request");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: PromptHistoryResponse = resp.json().await.expect("json");
    assert!(body.items.windows(2).all(|w| w[0].at >= w[1].at));
    let resp = client
        .get(format!("{base}/api/v1/prompt-history?mode=session"))
        .send()
        .await
        .expect("request");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    handle.abort();
}
