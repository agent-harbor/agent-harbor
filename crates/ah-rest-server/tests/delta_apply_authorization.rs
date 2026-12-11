// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may apply a workspace delta, and where (`POST /api/v1/delta/apply`;
//! `specs/REST-Service/API.md` § Workspace Delta Application, "Who may apply,
//! and where"; the audit's delta/apply finding).
//!
//! Every test runs a real `ah-rest-server` (the production router and its
//! middleware) on an ephemeral port, real git checkouts in a temporary
//! directory, and asserts both the status and the checkout on disk: a refused
//! request must leave no file behind.
//!
//! Falsifying mutations (each turns the named tests red; recorded in the issue):
//! - mount `/delta/apply` unconditionally in `server.rs` (drop the
//!   single-user, non-hosted gate): `multi_tenant_server_does_not_serve_delta_apply_to_another_tenant`
//!   answers `403` from the handler instead of `404`;
//! - drop the handler's multi-tenant refusal:
//!   `handler_refuses_multi_tenant_even_when_mounted_with_a_principal` writes the file;
//! - make `authorize_delta_apply` admit every request as the owner:
//!   `local_server_without_rest_auth_refuses_delta_apply` writes the file, and
//!   `local_server_refuses_non_owner_credentials` gets `401` from the tenant
//!   middleware where it expects `403` (its no-credential and wrong-key cases
//!   stay `401`: the tenant middleware still rejects them);
//! - make `within_roots` always true (both the path and the repository-root
//!   checks): the outside, `..`, symlink and sibling cases write the file;
//! - drop the repository-root check: `local_server_refuses_a_repository_enclosing_the_root`
//!   writes the file;
//! - make `metadata_within_roots` always true: `local_server_refuses_a_worktree_whose_git_dir_is_outside`
//!   writes into the outside repository's index;
//! - drop the `.git` component refusal in `ah_workspace_delta`:
//!   `local_server_refuses_delta_entries_inside_dot_git` writes the hook.
//!
//! Vacuity guard: `local_server_applies_owner_delta_inside_its_root` is the
//! control. The same request shape, credential and server reach `200` and
//! write the file, so the refusals above are not an artefact of a broken
//! request.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_process_output::ReliableOutput;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, data_auth::DataPrincipal,
    mock_dependencies::MockServerDependencies,
};
use ah_workspace_delta::compute::{UntrackedFile, WorkspaceDelta};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::json;
use serial_test::serial;
use tokio::task::JoinHandle;

const OWNER_API_KEY: &str = "delta-apply-owner-key";
const JWT_SECRET: &str = "delta-apply-authorization-test-secret";
const TENANT_A: &str = "11111111-1111-1111-1111-111111111111";
const TENANT_B: &str = "22222222-2222-2222-2222-222222222222";
const PLANTED: &str = "PLANTED_BY_DELTA";

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A git checkout with one commit; returns its HEAD.
fn init_repo(repo: &Path) -> String {
    std::fs::create_dir_all(repo).expect("create repo dir");
    git(repo, &["init", "-q"]);
    git(repo, &["config", "user.email", "test@example.com"]);
    git(repo, &["config", "user.name", "Test User"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "initial\n").expect("write readme");
    git(repo, &["add", "README.md"]);
    git(repo, &["commit", "-q", "-m", "initial"]);
    git(repo, &["rev-parse", "HEAD"])
}

/// A delta at `head` that writes one untracked file, [`PLANTED`].
fn planting_delta(head: String) -> WorkspaceDelta {
    WorkspaceDelta {
        ancestor_commit: head.clone(),
        head_commit: head,
        committed_patch: None,
        staged_patch: None,
        unstaged_patch: None,
        untracked_files: vec![UntrackedFile {
            path: PLANTED.to_string(),
            content: b"written by POST /api/v1/delta/apply\n".to_vec(),
            is_executable: false,
        }],
        binary_files: Vec::new(),
    }
}

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn mint_jwt(org_id: &str) -> String {
    let claims = Claims {
        sub: format!("user-{org_id}"),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

struct Running {
    base_url: String,
    handle: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn(config: ServerConfig) -> Running {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        ..config
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    let base_url = format!("http://{addr}");
    wait_for_health(&base_url).await;
    Running { base_url, handle }
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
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
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A single-user server with the owner's API key configured and `roots` as
/// its workspace prefixes.
fn local_config(roots: Option<Vec<PathBuf>>, with_auth: bool) -> ServerConfig {
    let mut config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        api_key: with_auth.then(|| OWNER_API_KEY.to_string()),
        ..Default::default()
    };
    config.execution.allowed_workspace_prefixes = roots;
    config
}

async fn post_delta(
    base_url: &str,
    authorization: Option<&str>,
    workspace_path: &Path,
    delta: &WorkspaceDelta,
) -> (StatusCode, String) {
    let mut request = Client::new()
        .post(format!("{base_url}/api/v1/delta/apply"))
        .json(&json!({ "workspace_path": workspace_path.to_string_lossy(), "delta": delta }));
    if let Some(authorization) = authorization {
        request = request.header("Authorization", authorization);
    }
    let response = request.send().await.expect("send delta");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// The owner's REST credential (`OWNER_API_KEY`).
fn owner() -> Option<&'static str> {
    Some("ApiKey delta-apply-owner-key")
}

fn assert_untouched(repo: &Path, head: &str, context: &str) {
    assert!(
        !repo.join(PLANTED).exists(),
        "{context}: the refused delta wrote {PLANTED} into {}",
        repo.display()
    );
    assert_eq!(
        git(repo, &["rev-parse", "HEAD"]),
        head,
        "{context}: HEAD moved"
    );
    assert_eq!(
        git(repo, &["status", "--porcelain"]),
        "",
        "{context}: the checkout is not clean"
    );
}

/// Two tenants on a multi-tenant server: tenant B aims a delta at tenant A's
/// checkout, which lies inside the server's configured workspace prefix.
/// Before the fix this answered `200` and wrote the file into A's checkout.
/// The route is not mounted on a multi-tenant server, so it is `404`, and A's
/// checkout is unchanged. Tenant A's own request is refused the same way: the
/// route is not a tenant's.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn multi_tenant_server_does_not_serve_delta_apply_to_another_tenant() {
    let temp = tempfile::tempdir().expect("tempdir");
    let tenant_a_repo = temp.path().join("tenant-a").join("repo");
    let head = init_repo(&tenant_a_repo);

    let mut config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..Default::default()
    };
    config.execution.allowed_workspace_prefixes = Some(vec![temp.path().to_path_buf()]);
    let server = spawn(config).await;

    for (tenant, label) in [(TENANT_B, "tenant B"), (TENANT_A, "tenant A")] {
        let bearer = format!("Bearer {}", mint_jwt(tenant));
        let (status, body) = post_delta(
            &server.base_url,
            Some(&bearer),
            &tenant_a_repo,
            &planting_delta(head.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{label}: a multi-tenant server must not serve delta apply; body={body}"
        );
        assert_untouched(&tenant_a_repo, &head, label);
    }
}

/// The handler refuses a multi-tenant server itself, even when a router mounts
/// it and the request carries the principal the data-auth layer would insert.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn handler_refuses_multi_tenant_even_when_mounted_with_a_principal() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let head = init_repo(&repo);

    let mut config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..Default::default()
    };
    config.execution.allowed_workspace_prefixes = Some(vec![temp.path().to_path_buf()]);
    let state = MockServerDependencies::new(config).await.expect("deps").into_state();
    let app = axum::Router::new()
        .route(
            "/api/v1/delta/apply",
            axum::routing::post(ah_rest_server::handlers::delta::apply_delta_handler),
        )
        .layer(axum::Extension(DataPrincipal::RestCredential))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    let (status, body) = post_delta(&base_url, None, &repo, &planting_delta(head.clone())).await;
    handle.abort();
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert_untouched(&repo, &head, "multi-tenant handler");
}

/// Control: the owner's verified REST credential, a checkout inside the
/// configured root, on a single-user server, applies the delta.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_applies_owner_delta_inside_its_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let repo = root.join("repo");
    let head = init_repo(&repo);
    let server = spawn(local_config(Some(vec![root]), true)).await;

    let (status, body) = post_delta(&server.base_url, owner(), &repo, &planting_delta(head)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let response: serde_json::Value = serde_json::from_str(&body).expect("json body");
    assert_eq!(response["success"], json!(true), "body={body}");
    assert!(
        repo.join(PLANTED).is_file(),
        "the owner's delta was not written"
    );
}

/// No credential at all on a single-user server with REST authentication.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_refuses_non_owner_credentials() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let repo = root.join("repo");
    let head = init_repo(&repo);
    let server = spawn(local_config(Some(vec![root]), true)).await;

    let (status, body) =
        post_delta(&server.base_url, None, &repo, &planting_delta(head.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body={body}");
    assert_untouched(&repo, &head, "no credential");

    let (status, body) = post_delta(
        &server.base_url,
        Some("AhSessionToken not-the-owner"),
        &repo,
        &planting_delta(head.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "session token; body={body}");
    assert_untouched(&repo, &head, "session token");

    let (status, body) = post_delta(
        &server.base_url,
        Some("ApiKey wrong-key"),
        &repo,
        &planting_delta(head.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "wrong key; body={body}");
    assert_untouched(&repo, &head, "wrong key");

    // A UI or SDK credential is never the owner's REST credential here.
    for authorization in [
        "AhUiToken not-a-rest-credential",
        "AhSdkToken not-a-rest-credential",
    ] {
        let (status, body) = post_delta(
            &server.base_url,
            Some(authorization),
            &repo,
            &planting_delta(head.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{authorization}; body={body}"
        );
        assert_untouched(&repo, &head, authorization);
    }

    // The WebUI session cookie, with no Authorization header.
    let response = Client::new()
        .post(format!("{}/api/v1/delta/apply", server.base_url))
        .header("Cookie", "ah_ui_session=not-a-rest-credential")
        .json(&json!({ "workspace_path": repo.to_string_lossy(), "delta": planting_delta(head.clone()) }))
        .send()
        .await
        .expect("send delta");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(status, StatusCode::FORBIDDEN, "WebUI cookie; body={body}");
    assert_untouched(&repo, &head, "WebUI cookie");
}

/// A single-user server without REST authentication cannot verify an owner,
/// so it refuses every delta, credential or not.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_without_rest_auth_refuses_delta_apply() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let repo = root.join("repo");
    let head = init_repo(&repo);
    let server = spawn(local_config(Some(vec![root]), false)).await;

    for authorization in [None, owner()] {
        let (status, body) = post_delta(
            &server.base_url,
            authorization,
            &repo,
            &planting_delta(head.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{authorization:?}; body={body}"
        );
        assert_untouched(&repo, &head, "no REST auth");
    }
}

/// No workspace root configured: every delta is refused.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_without_a_root_refuses_delta_apply() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let head = init_repo(&repo);
    let server = spawn(local_config(None, true)).await;

    let (status, body) = post_delta(
        &server.base_url,
        owner(),
        &repo,
        &planting_delta(head.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert_untouched(&repo, &head, "no root");
}

/// A checkout outside the root, reached directly, through `..`, and through a
/// symbolic link inside the root.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_refuses_paths_outside_its_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).expect("root");
    let outside = temp.path().join("outside");
    let head = init_repo(&outside);
    // `root-evil` shares the root's name as a string prefix.
    let sibling = temp.path().join("root-evil");
    let sibling_head = init_repo(&sibling);
    let link = root.join("link");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    let server = spawn(local_config(Some(vec![root.clone()]), true)).await;

    let dotdot = root.join("..").join("outside");
    for (path, label) in [
        (outside.clone(), "outside"),
        (dotdot, "dot-dot escape"),
        (link, "symlink escape"),
    ] {
        let (status, body) = post_delta(
            &server.base_url,
            owner(),
            &path,
            &planting_delta(head.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}; body={body}");
        assert_untouched(&outside, &head, label);
    }

    let (status, body) = post_delta(
        &server.base_url,
        owner(),
        &sibling,
        &planting_delta(sibling_head.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "string-prefix sibling; body={body}"
    );
    assert_untouched(&sibling, &sibling_head, "string-prefix sibling");
}

/// The root is a directory inside a repository that lies outside it: the path
/// is inside the root, but the repository the server would open is not.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_refuses_a_repository_enclosing_the_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("enclosing");
    let head = init_repo(&repo);
    let root = repo.join("sub");
    std::fs::create_dir_all(&root).expect("root inside the repo");
    let server = spawn(local_config(Some(vec![root.clone()]), true)).await;

    let (status, body) = post_delta(
        &server.base_url,
        owner(),
        &root,
        &planting_delta(head.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert!(!root.join(PLANTED).exists(), "wrote into the root");
    assert_untouched(&repo, &head, "enclosing repository");
}

/// A delta entry inside `.git` (here an executable hook, in either case) is
/// refused and not written, even for the owner inside the root.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_refuses_delta_entries_inside_dot_git() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let repo = root.join("repo");
    let head = init_repo(&repo);
    let server = spawn(local_config(Some(vec![root]), true)).await;

    for entry in [
        ".git/hooks/pre-commit",
        ".GIT/hooks/pre-commit",
        "sub/.git/config",
    ] {
        let mut delta = planting_delta(head.clone());
        delta.untracked_files = vec![UntrackedFile {
            path: entry.to_string(),
            content: b"#!/bin/sh\necho hooked\n".to_vec(),
            is_executable: true,
        }];
        let (status, body) = post_delta(&server.base_url, owner(), &repo, &delta).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{entry}; body={body}");
        assert!(
            !repo.join(".git/hooks/pre-commit").exists() && !repo.join("sub").exists(),
            "{entry}: the refused delta wrote into the repository's metadata"
        );
    }
}

/// A linked worktree inside the root whose repository (and so its git
/// directory, index and objects) lies outside the root.
#[tokio::test]
#[serial(delta_apply_authorization)]
async fn local_server_refuses_a_worktree_whose_git_dir_is_outside() {
    let temp = tempfile::tempdir().expect("tempdir");
    let outside = temp.path().join("outside-main");
    let head = init_repo(&outside);
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).expect("root");
    let worktree = root.join("wt");
    git(
        &outside,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &worktree.to_string_lossy(),
            "HEAD",
        ],
    );
    let index_before = std::fs::read(outside.join(".git/worktrees/wt/index")).ok();
    let server = spawn(local_config(Some(vec![root]), true)).await;

    let (status, body) = post_delta(
        &server.base_url,
        owner(),
        &worktree,
        &planting_delta(head.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert!(!worktree.join(PLANTED).exists(), "wrote into the worktree");
    assert_eq!(
        std::fs::read(outside.join(".git/worktrees/wt/index")).ok(),
        index_before,
        "the worktree's index outside the root changed"
    );
    assert_untouched(&outside, &head, "outside main checkout");
}
