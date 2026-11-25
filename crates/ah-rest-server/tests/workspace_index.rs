// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's in-memory index of a hosted checkout's issues and AREQs
//! (`specs/Agentic-Issue-Tracking.md` § The Daemon's In-Memory Index), over a
//! real server, database and checkout.
//!
//! No mocks of the unit under test: a real REST server (the
//! `MockServerDependencies` fixture only supplies the in-process database and
//! local-mode wiring, as in every sibling REST test), a real workspace catalog
//! row, a real `.ah-workspace` marker, and real `issues/`, `specs/` and
//! `milestones/` files written in the formats of `ah-lib/specs/Issue-Files.md`,
//! the AREQ card rule and `ah-lib/specs/Milestones-Files.md`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_core::workspace::{WorkspaceConfig, WorkspaceUid, write_workspace_config};
use ah_rest_api_contract::workspace_index::{
    WorkspaceAreqDetail, WorkspaceAreqList, WorkspaceAreqStatus, WorkspaceIndexSummary,
    WorkspaceIssueDetail, WorkspaceIssueList, WorkspaceIssueStatus,
};
use ah_rest_api_contract::{CreateWorkspaceRequest, Workspace};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};

async fn spawn_server(workspace_root: Option<PathBuf>) -> (String, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        workspace_root,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while client.get(format!("{base}/api/v1/healthz")).send().await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, handle)
}

async fn create_workspace(base: &str, name: &str) -> Workspace {
    Client::new()
        .post(format!("{base}/api/v1/workspaces"))
        .json(&CreateWorkspaceRequest {
            name: name.to_string(),
        })
        .send()
        .await
        .expect("create workspace")
        .json()
        .await
        .expect("workspace json")
}

fn write_marker(root: &Path, uid: &str) {
    let config = WorkspaceConfig {
        id: Some(WorkspaceUid::parse(uid).expect("a valid workspace identity")),
        name: Some("hosted".into()),
        ..WorkspaceConfig::default()
    };
    write_workspace_config(root, &config).expect("write .ah-workspace");
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn issue(title: &str, status: &str, recorded: &str) -> String {
    format!(
        "#+TITLE: {title}\n\n* Issue\n  :PROPERTIES:\n  :status: {status}\n  :recorded: {recorded}\n  \
         :observed_in: agent-harbor @ 0123456789\n  :area: crates/ah-cli\n  :END:\n\n* Observed\n\n  It broke.\n\n\
         * Expected\n\n  Not specified. Proposed: it works.\n\n* Evidence\n\n  A run.\n\n* Related\n\n  None.\n"
    )
}

/// A checkout with every case the rules distinguish.
fn checkout(root: &Path) {
    write(
        root,
        "issues/2026-11-01-open.org",
        &issue("An open defect", "open (narrowed)", "2026-11-01"),
    );
    write(
        root,
        "issues/2026-11-02-filed.org",
        &issue("A filed defect", "filed", "2026-11-02"),
    );
    write(
        root,
        "issues/2026-11-03-legacy.org",
        &issue("Being fixed", "in-progress (branch x)", "2026-11-03"),
    );
    write(
        root,
        "issues/2026-11-04-fixed.org",
        &issue("Says fixed", "fixed (2026-11-05)", "2026-11-04"),
    );
    write(
        root,
        "issues/2026-10-01-old.md",
        "# An old Markdown issue\n",
    );
    write(
        root,
        "specs/Feature.md",
        "# Feature\n\n## Requirements\n\n\
         ### FX-AREQ1: Proposed one `[status:proposed]`\n\nOrigin: operator.\n\n\
         ### FX-AREQ2: Untagged and unplanned\n\nIt holds.\n\n\
         ### FX-AREQ3: Planned by an open milestone\n\nBody three.\n\n\
         ### FX-AREQ4: Done `[status:approved]`\n\nBody four.\n\n\
         #### FX-AREQ5: Not a card at this level\n\n\
         ```\n### FX-AREQ6: inside a fence\n```\n\n## Elsewhere\n\nText.\n",
    );
    write(
        root,
        "milestones/2026-11-01-Feature.milestones.org",
        "#+TITLE: Feature Milestones\n\n* Milestones\n\n** M1: Build three\n   :PROPERTIES:\n   :status: in_progress\n   :END:\n\n\
         *** Spec Changes\n\n    FX-AREQ3\n\n** M2: Build four\n   :PROPERTIES:\n   :status: completed\n   :END:\n\n\
         *** Spec Changes\n\n    FX-AREQ4\n",
    );
}

async fn get<T: serde::de::DeserializeOwned>(base: &str, path: &str) -> T {
    let response = Client::new().get(format!("{base}/api/v1{path}")).send().await.expect("get");
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    response.json().await.expect("json")
}

async fn status_of(base: &str, path: &str) -> StatusCode {
    Client::new()
        .get(format!("{base}/api/v1{path}"))
        .send()
        .await
        .expect("get")
        .status()
}

#[tokio::test]
async fn workspace_index_counts_lists_and_details_a_hosted_checkout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    let (base, server) = spawn_server(Some(root.clone())).await;
    let workspace = create_workspace(&base, "indexed").await;
    write_marker(&root, &workspace.id);
    checkout(&root);
    let id = &workspace.id;

    let summary: WorkspaceIndexSummary = get(&base, &format!("/workspaces/{id}/index")).await;
    assert_eq!(summary.issues.total, 4);
    assert_eq!(
        summary.issues.live, 3,
        "open, filed and in-progress; `fixed` is not live"
    );
    assert_eq!(summary.issues.by_status["nonconforming"], 1);
    assert_eq!(
        summary.issues.by_status["in_progress"], 1,
        "`in-progress` reads as in_progress"
    );
    assert_eq!(summary.issues.legacy_markdown, 1);
    assert_eq!(summary.areqs.total, 4, "the fenced heading is not a card");
    assert_eq!(
        summary.areqs.uncarded, 1,
        "the #### heading is counted, not listed"
    );
    assert_eq!(
        summary.areqs.outstanding, 3,
        "proposed, approved and planned"
    );
    assert_eq!(summary.areqs.by_status["implemented"], 1);

    let issues: WorkspaceIssueList = get(&base, &format!("/workspaces/{id}/issues")).await;
    let names: Vec<&str> = issues.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names[0], "2026-11-04-fixed", "newest recorded first");
    let open = issues.items.iter().find(|i| i.name == "2026-11-01-open").expect("open issue");
    assert_eq!(open.status, WorkspaceIssueStatus::Open);
    assert_eq!(open.status_text.as_deref(), Some("open (narrowed)"));
    assert_eq!(open.area.as_deref(), Some("crates/ah-cli"));
    assert_eq!(
        open.observed_in.as_deref(),
        Some("agent-harbor @ 0123456789")
    );

    let detail: WorkspaceIssueDetail =
        get(&base, &format!("/workspaces/{id}/issues/2026-11-01-open")).await;
    assert!(detail.text.starts_with("#+TITLE: An open defect"));
    assert_eq!(detail.issue.title, "An open defect");

    let areqs: WorkspaceAreqList = get(&base, &format!("/workspaces/{id}/areqs")).await;
    let by_id = |want: &str| areqs.items.iter().find(|a| a.id == want).expect("card");
    assert_eq!(by_id("FX-AREQ1").status, WorkspaceAreqStatus::Proposed);
    assert_eq!(by_id("FX-AREQ1").status_tag.as_deref(), Some("proposed"));
    assert_eq!(by_id("FX-AREQ1").title, "Proposed one");
    assert_eq!(by_id("FX-AREQ2").status, WorkspaceAreqStatus::Approved);
    assert_eq!(by_id("FX-AREQ3").status, WorkspaceAreqStatus::Planned);
    assert_eq!(by_id("FX-AREQ3").milestones[0].id, "M1");
    assert_eq!(by_id("FX-AREQ4").status, WorkspaceAreqStatus::Implemented);
    assert!(!by_id("FX-AREQ4").outstanding);
    assert_eq!(by_id("FX-AREQ3").text, "Body three.");
    assert_eq!(by_id("FX-AREQ3").line, 13);

    let card: WorkspaceAreqDetail = get(&base, &format!("/workspaces/{id}/areqs/FX-AREQ2")).await;
    assert_eq!(card.section.heading, "Requirements");
    assert_eq!(card.section.start_line, 3);
    assert!(card.section.text.contains("FX-AREQ4"));
    assert!(!card.section.text.contains("## Elsewhere"));

    assert_eq!(
        status_of(&base, &format!("/workspaces/{id}/issues/nope")).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status_of(&base, &format!("/workspaces/{id}/areqs/FX-AREQ6")).await,
        StatusCode::NOT_FOUND
    );
    server.abort();
}

#[tokio::test]
async fn workspace_index_is_never_stale_and_unchanged_files_keep_the_revision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    let (base, server) = spawn_server(Some(root.clone())).await;
    let workspace = create_workspace(&base, "fresh").await;
    write_marker(&root, &workspace.id);
    checkout(&root);
    let path = format!("/workspaces/{}/index", workspace.id);

    let first: WorkspaceIndexSummary = get(&base, &path).await;
    let again: WorkspaceIndexSummary = get(&base, &path).await;
    assert_eq!(
        first.revision, again.revision,
        "nothing changed, nothing re-indexed"
    );

    write(
        &root,
        "issues/2026-11-09-new.org",
        &issue("A new defect", "open", "2026-11-09"),
    );
    let added: WorkspaceIndexSummary = get(&base, &path).await;
    assert_eq!(added.issues.live, first.issues.live + 1);
    assert_ne!(added.revision, first.revision);

    // Closure is deletion.
    std::fs::remove_file(root.join("issues/2026-11-02-filed.org")).expect("remove");
    let closed: WorkspaceIndexSummary = get(&base, &path).await;
    assert_eq!(closed.issues.by_status["filed"], 0);
    server.abort();
}

#[tokio::test]
async fn workspace_index_refuses_a_checkout_the_server_does_not_host() {
    let (base, server) = spawn_server(None).await;
    let workspace = create_workspace(&base, "elsewhere").await;
    assert_eq!(
        status_of(&base, &format!("/workspaces/{}/index", workspace.id)).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        status_of(&base, "/workspaces/ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6/issues").await,
        StatusCode::NOT_FOUND,
        "another team's or a missing workspace is not found"
    );
    server.abort();
}
