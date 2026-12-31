// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension's setup plan end to end (milestone VA-I4; `specs/Extensions.md`
//! § "`[setup]`" and § "The setup plan and its operations";
//! `specs/REST-Service/API.md` "Setup").
//!
//! `extension_setup_plan_roundtrip`: a real server with a hermetic `AH_HOME`
//! publishes and installs a fixture Extension that declares `[setup]`, through
//! the one install path. Then:
//!
//! - a plan writing a forbidden section, and one naming a binding, are refused
//!   at submission, and nothing is stored for them;
//! - an accepted plan raises a `setup_plan` approval request bound to its hash,
//!   and no operation applies before a person approves it;
//! - the failure rule: an approved plan whose second operation fails stops,
//!   and its first operation is reverted;
//! - an operation outside the approved plan, or out of its order, is refused,
//!   and the plan's operations apply in order with their before-values;
//! - while the Extension's folder is missing from the store and its install
//!   record is there, as during an update, an operation is refused (409), and
//!   while its manifest does not load it fails (500), and a plan submitted
//!   then is refused for that manifest (500); so while the store has a link in
//!   the folder's place, or a folder whose manifest has another name; each time
//!   nothing is written, and the plan still applies afterwards;
//! - the user changes one target; removing the Extension restores every
//!   before-value the user did not change since and lists the changed one;
//! - a plan still pending when the Extension is removed, approved afterwards,
//!   fails and writes nothing: the install record decides, though the
//!   folder stays.
//!
//! # Mocks
//!
//! The server runs on `MockServerDependencies` (no task launcher: setup routes
//! launch nothing) with a hermetic `AH_HOME`. The person who decides the plan
//! is the approval tests' `ScriptedPresence` (an OS prompt that confirms),
//! with a stub grantee resolver giving that person `org.change`; the decision
//! is made through the real decision handler against the same server state.
//! Everything else (install, the setup routes, the database, the files) is
//! real.

#[path = "common/person_presence.rs"]
mod person_presence;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{ConfigFragmentsStore, FragmentScope, TenantContext};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalDecisionRequest, ApprovalStepKind, ApprovalVerdict, ExtensionInstallPlanResponse,
};
use ah_rest_server::auth::Claims;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::approvals::decide_approval_request;
use ah_rest_server::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use axum::extract::{Path as AxPath, State};
use axum::{Extension, Json};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const EXT: &str = "setup-fixture";

/// Process-global environment for this single-test binary.
struct EnvGuard(&'static str, Option<String>);
impl EnvGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var(key).ok();
        // SAFETY: this binary holds one test; nothing else reads the variable concurrently.
        unsafe { std::env::set_var(key, value) };
        Self(key, previous)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }
}

struct DirGuard(PathBuf);
impl DirGuard {
    fn set(path: &Path) -> Self {
        let previous = std::env::current_dir().expect("cwd");
        std::env::set_current_dir(path).expect("enter workspace");
        Self(previous)
    }
}
impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

fn write_source(root: &Path) {
    std::fs::create_dir_all(root.join("skills")).unwrap();
    std::fs::create_dir_all(root.join("setup")).unwrap();
    std::fs::write(
        root.join("extra.toml"),
        format!(
            "name = \"{EXT}\"\nversion = \"1.0.0\"\ndescription = \"setup fixture\"\n\n\
             [[skills]]\npath = \"skills/{EXT}.md\"\n\n\
             [[options]]\nkey = \"room\"\ntype = \"string\"\n\n\
             [setup]\nprompt = \"setup/setup.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(root.join(format!("skills/{EXT}.md")), "# setup fixture\n").unwrap();
    std::fs::write(root.join("setup/setup.md"), "Configure the toy room.\n").unwrap();
}

async fn call(client: &Client, request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = client.execute(request.build().unwrap()).await.expect("send");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// Ask to apply `operation`, then submit a plan of one state file: the status
/// and the `error` of each answer.
async fn apply_and_submit(
    client: &Client,
    apply: &str,
    plans: &str,
    operation: &Value,
) -> [(StatusCode, Value); 2] {
    let (applied, apply_body) = call(
        client,
        client.post(apply).json(&json!({"operation": operation})),
    )
    .await;
    let (submitted, submit_body) = call(
        client,
        client.post(plans).json(&json!({"operations": [
            {"kind": "state_file", "path": "ok", "contents": ""}
        ]})),
    )
    .await;
    [
        (applied, apply_body["error"].clone()),
        (submitted, submit_body["error"].clone()),
    ]
}

/// What [`apply_and_submit`] answers while the installed manifest does not load.
fn does_not_load() -> [(StatusCode, Value); 2] {
    let answer = (
        StatusCode::INTERNAL_SERVER_ERROR,
        json!("the installed manifest of Extension setup-fixture does not load"),
    );
    [answer.clone(), answer]
}

async fn decide(state: &AppState, ui_token: &str, request_id: &str) {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        format!("AhUiToken {ui_token}").parse().unwrap(),
    );
    let claims = Claims {
        sub: "person-1".into(),
        exp: usize::MAX,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: Vec::new(),
        active_team_id: None,
    };
    let _decided = decide_approval_request(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(Some(claims))),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(state.clone()),
        AxPath(request_id.to_string()),
        headers,
        Json(ApprovalDecisionRequest {
            decision: ApprovalVerdict::Approve,
            edited_text: None,
            reason: None,
        }),
    )
    .await
    .expect("the person approves the plan");
}

async fn org_layer(state: &AppState) -> Value {
    let org = TenantContext::default().org_id().as_str().to_string();
    ConfigFragmentsStore::for_database(&state.db)
        .assemble_layer_document(&org, FragmentScope::Org, "")
        .await
        .expect("org layer")
        .0
}

#[tokio::test(flavor = "multi_thread")]
async fn extension_setup_plan_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let ah_home = temp.path().join("ah-home");
    let workspace = temp.path().join("workspace");
    let source = temp.path().join("source");
    let registry = temp.path().join("registry");
    std::fs::create_dir_all(&ah_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    write_source(&source);
    let _home = EnvGuard::set("AH_HOME", &ah_home);
    let _cwd = DirGuard::set(&workspace);

    // A server whose person confirms every prompt and holds org.change.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..Default::default()
    };
    let mut state = MockServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let presence = person_presence::ScriptedPresence::confirming();
    state.person_credentials = presence.credentials();
    state.grantee_resolver = Arc::new(StubGranteeResolver::with(
        WorkspaceRole::Operator,
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [RequestCategory::OrgChange].into_iter().collect::<BTreeSet<_>>(),
            wildcard: false,
            spend_envelope: None,
        },
    ));
    let ui_token = state
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
        .expect("UI token");
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}/api/v1", bound.local_addr());
    let serving = tokio::spawn(async move { bound.serve().await.expect("serve") });
    let client = Client::new();
    let api = |path: &str| format!("{base}{path}");
    for _ in 0..200 {
        if client.get(api("/healthz")).send().await.is_ok_and(|r| r.status().is_success()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Publish and install through the one install path.
    let (status, _) = call(
        &client,
        client
            .post(api("/extensions/publish"))
            .json(&json!({"path": source, "requester": "t", "marketplace": registry})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, plan) = call(
        &client,
        client
            .post(api("/extensions/install/plan"))
            .json(&json!({"name": EXT, "marketplace": registry})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let plan: ExtensionInstallPlanResponse = serde_json::from_value(plan).unwrap();
    let approvals: Vec<Value> = plan
        .parts
        .iter()
        .map(|p| json!({"partType": p.part_type, "partId": p.part_id, "approved": p.requested}))
        .collect();
    let (status, body) = call(
        &client,
        client
            .post(api("/extensions/install"))
            .json(&json!({"name": EXT, "marketplace": registry, "approvals": approvals})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let plans = api(&format!("/extensions/{EXT}/setup/plans"));
    let state_dir = ah_home.join("extension-state").join(EXT);

    // Forbidden plans are refused whole, naming the operation.
    let (status, body) = call(
        &client,
        client.post(&plans).json(&json!({"operations": [
            {"kind": "state_file", "path": "ok", "contents": ""},
            {"kind": "config_key", "scope": "org", "key": "capability_policy.effects", "value": 1}
        ]})),
    )
    .await;
    assert_eq!(
        (status, body["operation"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!(1)),
        "{body}"
    );
    let (status, _) = call(
        &client,
        client
            .post(&plans)
            .json(&json!({"operations": [{"kind": "binding", "id": "b"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, setup) = call(
        &client,
        client.get(api(&format!("/extensions/{EXT}/setup"))),
    )
    .await;
    assert_eq!(
        setup["plan"],
        Value::Null,
        "nothing stored for a refused plan"
    );

    // The failure rule: the second operation fails (its parent is a file), so
    // the plan stops and the first is reverted.
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(state_dir.join("blocker"), "a file").unwrap();
    let failing = json!([
        {"kind": "state_file", "path": "c.md", "contents": "C"},
        {"kind": "state_file", "path": "blocker/x", "contents": "X"}
    ]);
    let (status, submitted) = call(
        &client,
        client.post(&plans).json(&json!({"operations": failing})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{submitted}");
    let apply1 = api(&format!(
        "/extensions/{EXT}/setup/plans/{}/apply",
        submitted["planId"].as_str().unwrap()
    ));
    let (status, _) = call(
        &client,
        client.post(&apply1).json(&json!({"operation": failing[0]})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "nothing applies before a person approves"
    );
    decide(
        &state,
        &ui_token,
        submitted["approvalRequestId"].as_str().unwrap(),
    )
    .await;
    let (status, body) = call(
        &client,
        client.post(&apply1).json(&json!({"operation": failing[0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        std::fs::read_to_string(state_dir.join("c.md")).unwrap(),
        "C"
    );
    let (status, body) = call(
        &client,
        client.post(&apply1).json(&json!({"operation": failing[1]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["revert"]["reverted"],
        json!(["state file c.md"]),
        "{body}"
    );
    assert!(
        !state_dir.join("c.md").exists(),
        "the failure rule reverted the applied operation"
    );

    // The main plan. b.md exists before setup; a.md does not.
    std::fs::create_dir_all(state_dir.join("notes")).unwrap();
    std::fs::write(state_dir.join("notes/b.md"), "before-B").unwrap();
    let ops = json!([
        {"kind": "config_key", "scope": "org", "key": "extensions.setup-fixture.options.room", "value": "kitchen"},
        {"kind": "state_file", "path": "notes/a.md", "contents": "A"},
        {"kind": "state_file", "path": "notes/b.md", "contents": "B"}
    ]);
    let (status, submitted) = call(
        &client,
        client.post(&plans).json(&json!({"operations": ops})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{submitted}");
    let request_id = submitted["approvalRequestId"].as_str().unwrap().to_string();
    let (_, request) = call(
        &client,
        client.get(api(&format!("/approval-requests/{request_id}"))),
    )
    .await;
    assert_eq!(
        request["step"]["kind"],
        json!(ApprovalStepKind::SetupPlan),
        "{request}"
    );
    decide(&state, &ui_token, &request_id).await;
    let apply = api(&format!(
        "/extensions/{EXT}/setup/plans/{}/apply",
        submitted["planId"].as_str().unwrap()
    ));

    // Outside the plan, or out of order: refused, nothing written.
    let (status, _) = call(
        &client,
        client.post(&apply).json(&json!({"operation": ops[1]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let outside = json!({"kind": "config_key", "scope": "org", "key": "extensions.setup-fixture.options.room", "value": "attic"});
    let (status, _) = call(
        &client,
        client.post(&apply).json(&json!({"operation": outside})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!state_dir.join("notes/a.md").exists());
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        None
    );

    // The folder missing while the install record is there, as during an
    // update: refused, nothing written, and the plan stays approved.
    let store_dir = ah_home.join("extensions").join(EXT);
    let aside = temp.path().join("store-aside");
    assert!(
        store_dir.is_dir(),
        "the installed Extension's folder: {}",
        store_dir.display()
    );
    std::fs::rename(&store_dir, &aside).unwrap();
    let (status, body) = call(
        &client,
        client.post(&apply).json(&json!({"operation": ops[0]})),
    )
    .await;
    std::fs::rename(&aside, &store_dir).unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        None
    );

    // The manifest there but not loading: 500, nothing written, and the plan
    // stays approved.
    let manifest_file = ["extension.toml", "extra.toml"]
        .iter()
        .map(|name| store_dir.join(name))
        .find(|path| path.is_file())
        .expect("the installed manifest");
    let manifest_text = std::fs::read_to_string(&manifest_file).unwrap();
    std::fs::write(&manifest_file, "this is not [a manifest").unwrap();
    let (status, body) = call(
        &client,
        client.post(&apply).json(&json!({"operation": ops[0]})),
    )
    .await;
    // A plan submitted meanwhile is refused for the manifest, which is there
    // and does not load, not for a `[setup]` it would not declare.
    let (submit_status, submit_body) = call(
        &client,
        client.post(&plans).json(&json!({"operations": [
            {"kind": "state_file", "path": "ok", "contents": ""}
        ]})),
    )
    .await;
    std::fs::write(&manifest_file, &manifest_text).unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        (submit_status, submit_body["error"].clone()),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("the installed manifest of Extension setup-fixture does not load")
        ),
        "a plan submitted while the manifest does not load"
    );
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        None
    );

    // An entry that the store does not use, a link in the folder's place or a
    // manifest of another name, though the manifest itself would load: an
    // operation and a new plan are refused as for a manifest that does not load,
    // nothing is written, and the plan stays approved.
    #[cfg(unix)]
    {
        std::fs::rename(&store_dir, &aside).unwrap();
        std::os::unix::fs::symlink(&aside, &store_dir).unwrap();
        let answers = apply_and_submit(&client, &apply, &plans, &ops[0]).await;
        std::fs::remove_file(&store_dir).unwrap();
        std::fs::rename(&aside, &store_dir).unwrap();
        assert_eq!(answers, does_not_load(), "a link in the folder's place");
    }
    std::fs::write(
        &manifest_file,
        "name = \"other-fixture\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
         [[options]]\nkey = \"room\"\ntype = \"string\"\n\n\
         [setup]\nprompt = \"setup/setup.md\"\n",
    )
    .unwrap();
    let answers = apply_and_submit(&client, &apply, &plans, &ops[0]).await;
    std::fs::write(&manifest_file, &manifest_text).unwrap();
    assert_eq!(answers, does_not_load(), "a manifest of another name");
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        None
    );

    // In order: each applies with its before-value.
    let mut done = false;
    for op in ops.as_array().unwrap() {
        let (status, body) =
            call(&client, client.post(&apply).json(&json!({"operation": op}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        done = body["done"].as_bool().unwrap();
    }
    assert!(done);
    let (status, _) = call(
        &client,
        client.post(&apply).json(&json!({"operation": ops[0]})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a complete plan applies nothing more"
    );
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        Some(&json!("kitchen"))
    );
    let (_, setup) = call(
        &client,
        client.get(api(&format!("/extensions/{EXT}/setup"))),
    )
    .await;
    let records = setup["plan"]["records"].as_array().unwrap();
    assert_eq!(setup["plan"]["state"], "applied");
    assert_eq!(records[1]["before"], Value::Null, "a.md was absent");
    assert_eq!(records[2]["before"], json!("before-B"));

    // A plan that is still pending when the Extension is removed.
    let pending_ops = json!([
        {"kind": "config_key", "scope": "org", "key": "extensions.setup-fixture.options.room", "value": "attic"}
    ]);
    let (status, pending) = call(
        &client,
        client.post(&plans).json(&json!({"operations": pending_ops})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{pending}");

    // The user changes a.md; removal restores the rest and lists a.md.
    std::fs::write(state_dir.join("notes/a.md"), "user-A").unwrap();
    let (status, removed) = call(
        &client,
        client.post(api("/extensions/uninstall")).json(&json!({"name": EXT})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(
        removed["setupReverted"],
        json!([
            "state file notes/b.md",
            "config org: extensions.setup-fixture.options.room"
        ]),
        "{removed}"
    );
    assert_eq!(
        removed["setupLeft"][0]["target"], "state file notes/a.md",
        "{removed}"
    );
    assert_eq!(removed["setupLeft"][0]["found"], json!("\"user-A\""));
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        None,
        "the config key is gone"
    );
    assert_eq!(
        std::fs::read_to_string(state_dir.join("notes/b.md")).unwrap(),
        "before-B"
    );
    assert_eq!(
        std::fs::read_to_string(state_dir.join("notes/a.md")).unwrap(),
        "user-A"
    );

    // The pending plan, approved after the removal, fails and writes nothing.
    // The folder stays; the install record decides.
    assert!(store_dir.is_dir(), "removal leaves the folder");
    decide(
        &state,
        &ui_token,
        pending["approvalRequestId"].as_str().unwrap(),
    )
    .await;
    let (status, body) = call(
        &client,
        client
            .post(api(&format!(
                "/extensions/{EXT}/setup/plans/{}/apply",
                pending["planId"].as_str().unwrap()
            )))
            .json(&json!({"operation": pending_ops[0]})),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!("Extension setup-fixture is not installed")
        ),
        "{body}"
    );
    assert_eq!(
        org_layer(&state).await.pointer("/extensions/setup-fixture/options/room"),
        None,
        "nothing is written"
    );
    serving.abort();
}
