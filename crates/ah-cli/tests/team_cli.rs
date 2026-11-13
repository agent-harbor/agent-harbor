// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification for the `ah team` command group (Org-Team OT7).
//!
//! Two layers, per the task's verification requirement:
//!
//!   * `verify_ah_team_cli_crud_against_mock` drives the REAL `ah` binary
//!     against an in-process axum stub that mirrors the platform
//!     team-management routes (`/api/v1/orgs/:org/teams…`). It asserts the exact
//!     HTTP method + path + JSON body the CLI emits for each operation and that
//!     `--json` output is well-formed.
//!   * `team_cli_parses_every_subcommand` unit-tests clap parsing for every
//!     `ah team …` subcommand shape.

use ah_process_output::ReliableOutput;
use std::{
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{OriginalUri, State},
    http::{Method, StatusCode},
    routing::{get, patch, post},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

/// One captured request: method, full request path, and JSON body (Null when
/// the request had no body).
#[derive(Debug, Clone)]
struct Call {
    method: String,
    path: String,
    body: Value,
}

#[derive(Clone, Default)]
struct Capture {
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Capture {
    fn record(&self, method: &Method, path: &str, body: Value) {
        self.calls.lock().expect("capture mutex").push(Call {
            method: method.to_string(),
            path: path.to_string(),
            body,
        });
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().expect("capture mutex").clone()
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
    capture: Capture,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_stub() -> Result<RunningServer> {
    let capture = Capture::default();
    let app = Router::new()
        .route("/api/v1/orgs/:org/teams", get(list_teams).post(create_team))
        .route(
            "/api/v1/orgs/:org/teams/:team",
            patch(rename_team).delete(delete_team),
        )
        .route(
            "/api/v1/orgs/:org/teams/:team/members",
            get(list_members).post(add_member),
        )
        .route(
            "/api/v1/orgs/:org/teams/:team/members/:user",
            patch(change_role).delete(remove_member),
        )
        .route(
            "/api/v1/orgs/:org/workspaces/:workspace/team",
            patch(move_workspace),
        )
        .route(
            "/api/v1/orgs/:org/teams/:team/executors/:executor",
            post(enroll_executor).delete(revoke_executor),
        )
        .route("/api/v1/orgs/:org/team/invitations", post(send_invitation))
        .with_state(capture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock team server");
    });
    Ok(RunningServer {
        base_url,
        handle,
        capture,
    })
}

fn team_body() -> Value {
    json!({
        "id": "team-1",
        "name": "Platform Team",
        "slug": "platform-team",
        "status": "active",
        "memberCount": 2,
    })
}

fn member_body() -> Value {
    json!({
        "userId": "user-1",
        "email": "dev@example.com",
        "name": "Dev One",
        "role": "member",
    })
}

async fn list_teams(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
) -> Json<Value> {
    cap.record(&method, uri.path(), Value::Null);
    Json(json!([team_body()]))
}

async fn create_team(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cap.record(&method, uri.path(), body);
    (StatusCode::CREATED, Json(team_body()))
}

async fn rename_team(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
    Json(body): Json<Value>,
) -> Json<Value> {
    cap.record(&method, uri.path(), body);
    Json(team_body())
}

async fn delete_team(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
) -> StatusCode {
    cap.record(&method, uri.path(), Value::Null);
    StatusCode::NO_CONTENT
}

async fn list_members(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
) -> Json<Value> {
    cap.record(&method, uri.path(), Value::Null);
    Json(json!([member_body()]))
}

async fn add_member(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
    Json(body): Json<Value>,
) -> Json<Value> {
    cap.record(&method, uri.path(), body);
    Json(member_body())
}

async fn change_role(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
    Json(body): Json<Value>,
) -> Json<Value> {
    cap.record(&method, uri.path(), body);
    let mut m = member_body();
    m["role"] = json!("team_admin");
    Json(m)
}

async fn remove_member(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
) -> StatusCode {
    cap.record(&method, uri.path(), Value::Null);
    StatusCode::NO_CONTENT
}

async fn move_workspace(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
    Json(body): Json<Value>,
) -> StatusCode {
    cap.record(&method, uri.path(), body);
    StatusCode::NO_CONTENT
}

async fn enroll_executor(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
) -> StatusCode {
    cap.record(&method, uri.path(), Value::Null);
    StatusCode::NO_CONTENT
}

async fn revoke_executor(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
) -> StatusCode {
    cap.record(&method, uri.path(), Value::Null);
    StatusCode::NO_CONTENT
}

async fn send_invitation(
    method: Method,
    OriginalUri(uri): OriginalUri,
    State(cap): State<Capture>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    cap.record(&method, uri.path(), body);
    (
        StatusCode::CREATED,
        Json(json!({
            "id": "inv-1",
            "email": "new@example.com",
            "role": "operator",
            "token": "raw-accept-token",
            "expiresAt": "2026-08-01T00:00:00Z",
            "createdAt": "2026-07-24T00:00:00Z",
        })),
    )
}

fn ah_home() -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("ah-cli-team-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&p).expect("mkdtemp");
    p
}

const ORG: &str = "org-1";

fn run_ah(
    ah_home: &std::path::Path,
    base_url: &str,
    args: &[&str],
) -> Result<(bool, String, String)> {
    // Every team command needs the platform base URL + org + a bearer token.
    // The stub ignores auth, but the CLI must attach one for a real deployment.
    let mut full: Vec<&str> = vec!["team"];
    full.extend_from_slice(args);
    full.extend_from_slice(&[
        "--org",
        ORG,
        "--remote-server",
        base_url,
        "--bearer-token",
        "test-token",
    ]);
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(&full)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_PLATFORM_ORG")
        .reliable_output()?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    ))
}

fn find_call<'a>(calls: &'a [Call], method: &str, path: &str) -> &'a Call {
    calls
        .iter()
        .find(|c| c.method == method && c.path == path)
        .unwrap_or_else(|| panic!("no {method} {path} in captured calls: {calls:#?}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn verify_ah_team_cli_crud_against_mock() {
    let server = start_stub().await.expect("start stub");
    let home = ah_home();
    let base = server.base_url.clone();

    // create --json (well-formed JSON output).
    let (ok, stdout, stderr) = run_ah(
        &home,
        &base,
        &[
            "create",
            "--name",
            "Platform Team",
            "--slug",
            "platform-team",
            "--json",
        ],
    )
    .expect("run create");
    assert!(ok, "create failed.\nstdout: {stdout}\nstderr: {stderr}");
    let parsed: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|_| panic!("create --json not JSON: {stdout}"));
    assert_eq!(parsed["slug"], "platform-team");
    assert_eq!(parsed["memberCount"], 2);

    // list --json (array output).
    let (ok, stdout, stderr) = run_ah(&home, &base, &["list", "--json"]).expect("run list");
    assert!(ok, "list failed.\nstdout: {stdout}\nstderr: {stderr}");
    let listed: Value =
        serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("list --json not JSON: {stdout}"));
    assert!(
        listed.as_array().is_some_and(|a| a.len() == 1),
        "list should be a 1-item array: {stdout}"
    );

    // rename.
    let (ok, _o, e) =
        run_ah(&home, &base, &["rename", "team-1", "--name", "Renamed"]).expect("run rename");
    assert!(ok, "rename failed: {e}");

    // member add (with explicit role).
    let (ok, _o, e) = run_ah(
        &home,
        &base,
        &[
            "member", "add", "team-1", "--user", "user-1", "--role", "member",
        ],
    )
    .expect("run member add");
    assert!(ok, "member add failed: {e}");

    // member role.
    let (ok, _o, e) = run_ah(
        &home,
        &base,
        &[
            "member",
            "role",
            "team-1",
            "--user",
            "user-1",
            "--role",
            "team_admin",
        ],
    )
    .expect("run member role");
    assert!(ok, "member role failed: {e}");

    // member remove.
    let (ok, _o, e) = run_ah(
        &home,
        &base,
        &["member", "remove", "team-1", "--user", "user-1"],
    )
    .expect("run member remove");
    assert!(ok, "member remove failed: {e}");

    // member invite (new person by email).
    let (ok, stdout, e) = run_ah(
        &home,
        &base,
        &[
            "member",
            "invite",
            "team-1",
            "--email",
            "new@example.com",
            "--role",
            "member",
            "--json",
        ],
    )
    .expect("run member invite");
    assert!(ok, "member invite failed: {e}");
    let inv: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|_| panic!("invite --json not JSON: {stdout}"));
    assert_eq!(inv["token"], "raw-accept-token");

    // executor enroll.
    let (ok, _o, e) = run_ah(
        &home,
        &base,
        &["executor", "enroll", "team-1", "--executor", "exec-9"],
    )
    .expect("run enroll");
    assert!(ok, "executor enroll failed: {e}");

    // workspace move to a team, and back to org level.
    let (ok, _o, e) = run_ah(
        &home,
        &base,
        &["workspace", "move", "ws-7", "--to-team", "team-1"],
    )
    .expect("run ws move");
    assert!(ok, "workspace move failed: {e}");
    let (ok, _o, e) = run_ah(
        &home,
        &base,
        &["workspace", "move", "ws-7", "--to-org-level"],
    )
    .expect("run ws move org");
    assert!(ok, "workspace move to org failed: {e}");

    // ---- Assert the exact method + path + body the CLI emitted. ----
    let calls = server.capture.calls();

    let create = find_call(&calls, "POST", &format!("/api/v1/orgs/{ORG}/teams"));
    assert_eq!(create.body["name"], "Platform Team");
    assert_eq!(create.body["slug"], "platform-team");

    find_call(&calls, "GET", &format!("/api/v1/orgs/{ORG}/teams"));

    let rename = find_call(&calls, "PATCH", &format!("/api/v1/orgs/{ORG}/teams/team-1"));
    assert_eq!(rename.body["name"], "Renamed");

    let add = find_call(
        &calls,
        "POST",
        &format!("/api/v1/orgs/{ORG}/teams/team-1/members"),
    );
    assert_eq!(add.body["userId"], "user-1");
    assert_eq!(add.body["role"], "member");

    let role = find_call(
        &calls,
        "PATCH",
        &format!("/api/v1/orgs/{ORG}/teams/team-1/members/user-1"),
    );
    assert_eq!(role.body["role"], "team_admin");

    find_call(
        &calls,
        "DELETE",
        &format!("/api/v1/orgs/{ORG}/teams/team-1/members/user-1"),
    );

    let invite = find_call(
        &calls,
        "POST",
        &format!("/api/v1/orgs/{ORG}/team/invitations"),
    );
    assert_eq!(invite.body["email"], "new@example.com");
    assert_eq!(invite.body["teamId"], "team-1");
    assert_eq!(invite.body["teamRole"], "member");
    assert_eq!(invite.body["role"], "operator"); // default org role

    find_call(
        &calls,
        "POST",
        &format!("/api/v1/orgs/{ORG}/teams/team-1/executors/exec-9"),
    );

    let move_to_team = calls
        .iter()
        .find(|c| {
            c.method == "PATCH"
                && c.path == format!("/api/v1/orgs/{ORG}/workspaces/ws-7/team")
                && c.body["teamId"] == "team-1"
        })
        .unwrap_or_else(|| panic!("no workspace move to team-1 in: {calls:#?}"));
    assert_eq!(move_to_team.body["teamId"], "team-1");

    // The org-level move omits `teamId` entirely (skip_serializing_if None).
    let move_to_org = calls
        .iter()
        .find(|c| {
            c.method == "PATCH"
                && c.path == format!("/api/v1/orgs/{ORG}/workspaces/ws-7/team")
                && c.body.get("teamId").is_none()
        })
        .unwrap_or_else(|| panic!("no org-level workspace move in: {calls:#?}"));
    assert!(
        move_to_org.body.get("teamId").is_none(),
        "org-level move must omit teamId: {:?}",
        move_to_org.body
    );

    server.stop().await;
}

#[test]
fn team_cli_parses_every_subcommand() {
    use ah_cli::Commands;

    let cases: &[&[&str]] = &[
        &["ah", "team", "list"],
        &["ah", "team", "list", "--org", "o"],
        &["ah", "team", "create", "--name", "X"],
        &["ah", "team", "create", "--name", "X", "--slug", "x"],
        &["ah", "team", "rename", "t", "--name", "Y"],
        &["ah", "team", "delete", "t"],
        &["ah", "team", "member", "list", "t"],
        &["ah", "team", "member", "add", "t", "--user", "u"],
        &[
            "ah", "team", "member", "add", "t", "--user", "u", "--role", "viewer",
        ],
        &["ah", "team", "member", "invite", "t", "--email", "e@x.com"],
        &[
            "ah",
            "team",
            "member",
            "invite",
            "t",
            "--email",
            "e@x.com",
            "--role",
            "member",
            "--org-role",
            "viewer",
        ],
        &[
            "ah",
            "team",
            "member",
            "role",
            "t",
            "--user",
            "u",
            "--role",
            "team_admin",
        ],
        &["ah", "team", "member", "remove", "t", "--user", "u"],
        &["ah", "team", "workspace", "move", "w", "--to-team", "t"],
        &["ah", "team", "workspace", "move", "w", "--to-org-level"],
        &["ah", "team", "executor", "enroll", "t", "--executor", "x"],
        &["ah", "team", "executor", "revoke", "t", "--executor", "x"],
    ];
    for argv in cases {
        let cli = ah_cli::try_parse_on_ah_main_stack(argv.iter().copied())
            .unwrap_or_else(|e| panic!("failed to parse {argv:?}: {e}"));
        assert!(
            matches!(cli.command, Some(Commands::Team(_))),
            "expected Team command for {argv:?}"
        );
    }

    // `--to-team` and `--to-org-level` are mutually exclusive.
    assert!(
        ah_cli::try_parse_on_ah_main_stack([
            "ah",
            "team",
            "workspace",
            "move",
            "w",
            "--to-team",
            "t",
            "--to-org-level"
        ])
        .is_err(),
        "conflicting workspace destinations must be rejected"
    );
}
