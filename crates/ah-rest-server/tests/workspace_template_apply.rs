// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/workspaces/{id}/template` (Workspace Templates M7,
//! `specs/Workspace-Templates.md` §"Server-Side Template Apply") over a real
//! REST server, a real workspace catalog and the real filesystem.
//!
//! No mocks of the unit under test. The `MockServerDependencies` fixture only
//! supplies the in-process database and the local single-user wiring, as in every
//! sibling REST test; the hosted checkout is a real temporary directory with a
//! real `.ah-workspace`; the templates are the REAL embedded built-ins; and the
//! parity test runs the REAL CLI library (`ah_cli::workspace_cmd::init_with`,
//! the code behind `ah workspace init --template`) on a twin directory, so
//! "the endpoint result equals the CLI result" is a comparison of two real
//! executions, not of a stub.
//!
//! What a single-user test server cannot be is a multi-tenant one (no team
//! membership or JWT organization roles exist without the hosted platform
//! stack), so the cross-team and cross-organization cases insert catalog rows
//! owned by another team and another organization with the real
//! `WorkspaceCatalog` store and call as the local owner, and the multi-tenant
//! hosting refusal, the member-role refusal and the symlinked-marker refusal are
//! unit-tested where the code lives (`handlers/workspace_template_apply.rs`,
//! `handlers/workspaces.rs`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_cli::workspace_cmd::{InitArgs, init_with};
use ah_cli::workspace_template::VaultCredentialProbe;
use ah_core::workspace::{WorkspaceConfig, WorkspaceUid, write_workspace_config};
use ah_extensions::builtin::InstalledWithBuiltins;
use ah_local_db::{CreateOutcome, TenantContext, WorkspaceCatalog};
use ah_rest_api_contract::{CreateWorkspaceRequest, Workspace};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use config_core::provenance::Provenance;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

async fn spawn_server(
    workspace_root: Option<PathBuf>,
) -> (String, tokio::task::JoinHandle<()>, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        workspace_root,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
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
    (base, handle, state_for_test)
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

async fn post_template(base: &str, uid: &str, body: Value) -> (StatusCode, Value) {
    let response = Client::new()
        .post(format!("{base}/api/v1/workspaces/{uid}/template"))
        .json(&body)
        .send()
        .await
        .expect("apply request");
    let status = response.status();
    let text = response.text().await.expect("body");
    let json = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, json)
}

/// Every file under `root` (relative path to contents), skipping `.git`.
fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let file_type = entry.file_type().expect("file type");
            if file_type.is_dir() {
                out.insert(format!("{relative}/"), Vec::new());
                walk(root, &path, out);
            } else if file_type.is_file() {
                out.insert(relative, std::fs::read(&path).expect("read"));
            } else {
                out.insert(format!("{relative} (link)"), Vec::new());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn store() -> InstalledWithBuiltins {
    InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots())
}

/// Run the real CLI library (`ah workspace init --template ... --json`) on `root`.
fn cli_init(root: &Path, template: &str, set: &[&str], dry_run: bool) -> Value {
    let args = InitArgs {
        path: Some(root.to_path_buf()),
        template: Some(template.to_string()),
        set: set.iter().map(|s| s.to_string()).collect(),
        dry_run,
        json: true,
        ..InitArgs::default()
    };
    let mut out = Vec::new();
    init_with(
        &args,
        root,
        &store(),
        &VaultCredentialProbe::new(None),
        &Provenance::default(),
        &mut out,
    )
    .expect("the CLI init succeeds");
    serde_json::from_slice(&out).expect("the CLI prints JSON")
}

fn relative_plan(mut plan: Value) -> Value {
    plan["root"] = json!(".");
    plan["configuration"]["path"] = json!(".agents/workspace.toml");
    plan
}

// ---------------------------------------------------------------------------
// Parity, preview and idempotency
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_endpoint_result_equals_the_cli_init_result() {
    // The server hosts directory A for the workspace; B is its twin (same
    // `.ah-workspace`), initialized by the CLI library with the same inputs.
    let cell = tempfile::tempdir().unwrap();
    let hosted = cell.path().join("hosted");
    let twin = cell.path().join("twin");
    std::fs::create_dir_all(&hosted).unwrap();
    std::fs::create_dir_all(&twin).unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.clone())).await;
    let workspace = create_workspace(&base, "parity").await;
    write_marker(&hosted, &workspace.id);
    write_marker(&twin, &workspace.id);

    let (status, answer) = post_template(
        &base,
        &workspace.id,
        json!({
            "template": "solo-full-company",
            "overrides": { "monthly_spend_cap_usd": "1000" },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let cli = cli_init(
        &twin,
        "solo-full-company",
        &["monthly_spend_cap_usd=1000"],
        false,
    );

    assert_eq!(answer["dryRun"], false);
    assert_eq!(
        answer["plan"],
        relative_plan(cli["plan"].clone()),
        "the plans differ"
    );
    assert_eq!(
        answer["applied"], cli["applied"],
        "the apply reports differ"
    );
    assert_eq!(
        answer["applied"]["configuration_changed"], true,
        "the template wrote its configuration"
    );
    // Same bytes on disk: the workspace file, the directories and the READMEs.
    assert_eq!(snapshot(&hosted), snapshot(&twin));
    assert!(hosted.join(".agents/workspace.toml").is_file());
    // The merged file carries the override, through the shared merge.
    let file = std::fs::read_to_string(hosted.join(".agents/workspace.toml")).unwrap();
    assert!(file.contains("1000"), "{file}");
    // No host path leaves the server.
    let wire = answer.to_string();
    assert!(!wire.contains(hosted.to_str().unwrap()), "{wire}");
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_dry_run_previews_exactly_what_the_real_run_does() {
    let cell = tempfile::tempdir().unwrap();
    let hosted = cell.path().join("hosted");
    let twin = cell.path().join("twin");
    std::fs::create_dir_all(&hosted).unwrap();
    std::fs::create_dir_all(&twin).unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.clone())).await;
    let workspace = create_workspace(&base, "preview").await;
    write_marker(&hosted, &workspace.id);
    write_marker(&twin, &workspace.id);
    let before = snapshot(&hosted);

    let request = json!({ "template": "finance-and-legal", "dryRun": true });
    let (status, preview) = post_template(&base, &workspace.id, request).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["dryRun"], true);
    assert!(preview["applied"].is_null());
    assert_eq!(snapshot(&hosted), before, "a dry run must write nothing");
    // The dry run is the CLI's dry run.
    let cli_dry = cli_init(&twin, "finance-and-legal", &[], true);
    assert_eq!(preview["plan"], relative_plan(cli_dry["plan"].clone()));

    // The real run acts on exactly the plan that was shown.
    let (status, applied) = post_template(
        &base,
        &workspace.id,
        json!({ "template": "finance-and-legal" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["plan"], preview["plan"]);
    assert_eq!(applied["applied"]["configuration_changed"], true);
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_is_idempotent_and_preserves_existing_content() {
    let hosted = tempfile::tempdir().unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.path().to_path_buf())).await;
    let workspace = create_workspace(&base, "idempotent").await;
    write_marker(hosted.path(), &workspace.id);
    // A user-authored workspace file and README exist before the first apply.
    std::fs::create_dir_all(hosted.path().join(".agents")).unwrap();
    std::fs::write(
        hosted.path().join(".agents/workspace.toml"),
        "# my own settings\neditor = \"mine\" # keep\n",
    )
    .unwrap();
    std::fs::create_dir_all(hosted.path().join("specs")).unwrap();
    std::fs::write(
        hosted.path().join("specs/README.md"),
        "mine, do not touch\n",
    )
    .unwrap();

    let body = json!({ "template": "solo-full-company" });
    let (status, first) = post_template(&base, &workspace.id, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["applied"]["configuration_changed"], true);
    let after_first = snapshot(hosted.path());
    let file = std::fs::read_to_string(hosted.path().join(".agents/workspace.toml")).unwrap();
    assert!(file.contains("# my own settings"), "{file}");
    assert!(file.contains("editor = \"mine\" # keep"), "{file}");
    assert_eq!(
        std::fs::read_to_string(hosted.path().join("specs/README.md")).unwrap(),
        "mine, do not touch\n",
        "an existing README is never overwritten"
    );

    let (status, second) = post_template(&base, &workspace.id, body).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["applied"]["configuration_changed"], false);
    assert_eq!(second["applied"]["directories_created"], json!([]));
    assert_eq!(second["applied"]["readmes_created"], json!([]));
    assert_eq!(second["applied"]["marker_written"], false);
    for change in second["plan"]["configuration"]["changes"].as_array().unwrap() {
        assert_eq!(change["change"], "unchanged", "{change}");
    }
    assert_eq!(
        snapshot(hosted.path()),
        after_first,
        "re-applying changes nothing"
    );
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_refuses_unknown_templates_and_bad_overrides_without_writing() {
    let hosted = tempfile::tempdir().unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.path().to_path_buf())).await;
    let workspace = create_workspace(&base, "refusals").await;
    write_marker(hosted.path(), &workspace.id);
    let before = snapshot(hosted.path());

    for body in [
        json!({ "template": "no-such-template" }),
        json!({ "template": "solo-full-company", "overrides": { "monthly_spend_cap_usd": "lots" } }),
        json!({ "template": "solo-full-company", "overrides": { "unknown_key": "1" } }),
        json!({ "template": "solo-full-company", "connectors": ["no-such-connector"] }),
    ] {
        let (status, answer) = post_template(&base, &workspace.id, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {answer}");
        assert_eq!(snapshot(hosted.path()), before, "{body} must write nothing");
        assert!(
            !answer.to_string().contains(hosted.path().to_str().unwrap()),
            "a refusal must not name the host path: {answer}"
        );
    }
    handle.abort();
}

// ---------------------------------------------------------------------------
// Path trust: traversal, symlinks, caller-supplied paths
// ---------------------------------------------------------------------------

// Unix symlinks.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_refuses_symlinks_leaving_the_workspace() {
    let cell = tempfile::tempdir().unwrap();
    let outside = cell.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();

    // Each case: a managed path (or a template directory) is a symlink out of
    // the workspace. The apply is refused and nothing is written through it.
    for linked in [".agents", "specs", "departments"] {
        let hosted = cell.path().join(format!("hosted-{}", linked.trim_start_matches('.')));
        std::fs::create_dir_all(&hosted).unwrap();
        let (base, handle, _state) = spawn_server(Some(hosted.clone())).await;
        let workspace = create_workspace(&base, "symlink-dir").await;
        write_marker(&hosted, &workspace.id);
        std::os::unix::fs::symlink(&outside, hosted.join(linked)).unwrap();

        let (status, answer) = post_template(
            &base,
            &workspace.id,
            json!({ "template": "solo-full-company" }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{linked}: {answer}"
        );
        assert!(
            std::fs::read_dir(&outside).unwrap().next().is_none(),
            "{linked}: nothing may be written through the link"
        );
        let text = answer.to_string();
        assert!(text.contains("symlink"), "{linked}: {text}");
        assert!(!text.contains(hosted.to_str().unwrap()), "{linked}: {text}");
        handle.abort();
    }

    // `.agents/workspace.toml` itself a symlink to a file outside.
    let hosted = cell.path().join("hosted-file");
    std::fs::create_dir_all(hosted.join(".agents")).unwrap();
    let target = cell.path().join("outside-file.toml");
    std::fs::write(&target, "victim = true\n").unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.clone())).await;
    let workspace = create_workspace(&base, "symlink-file").await;
    write_marker(&hosted, &workspace.id);
    std::os::unix::fs::symlink(&target, hosted.join(".agents/workspace.toml")).unwrap();
    let (status, answer) = post_template(
        &base,
        &workspace.id,
        json!({ "template": "solo-full-company" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "victim = true\n");
    handle.abort();
}

// Unix symlinks.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_does_not_trust_a_marker_that_is_a_symlink_or_dangles() {
    let cell = tempfile::tempdir().unwrap();
    let hosted = cell.path().join("hosted");
    std::fs::create_dir_all(&hosted).unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.clone())).await;
    let workspace = create_workspace(&base, "marker-link").await;

    // A marker elsewhere that claims this workspace's identity, linked in.
    let elsewhere = cell.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    write_marker(&elsewhere, &workspace.id);
    std::os::unix::fs::symlink(
        elsewhere.join(".ah-workspace"),
        hosted.join(".ah-workspace"),
    )
    .unwrap();
    let before = snapshot(&hosted);
    let (status, answer) = post_template(
        &base,
        &workspace.id,
        json!({ "template": "solo-full-company" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(snapshot(&hosted), before);

    // A dangling marker.
    std::fs::remove_file(hosted.join(".ah-workspace")).unwrap();
    std::os::unix::fs::symlink(cell.path().join("missing"), hosted.join(".ah-workspace")).unwrap();
    let (status, answer) = post_template(
        &base,
        &workspace.id,
        json!({ "template": "solo-full-company" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert!(!hosted.join(".agents").exists());
    handle.abort();
}

// Unix symlinks.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_resolves_a_symlinked_hosted_root_to_its_real_directory() {
    let cell = tempfile::tempdir().unwrap();
    let real = cell.path().join("real");
    let link = cell.path().join("link");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let (base, handle, _state) = spawn_server(Some(link.clone())).await;
    let workspace = create_workspace(&base, "root-link").await;
    write_marker(&real, &workspace.id);

    let (status, answer) = post_template(
        &base,
        &workspace.id,
        json!({ "template": "marketing-and-docs" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(real.join(".agents/workspace.toml").is_file());
    let wire = answer.to_string();
    assert!(
        !wire.contains(real.to_str().unwrap()) && !wire.contains(link.to_str().unwrap()),
        "{wire}"
    );
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_request_cannot_name_a_path_or_a_malformed_identity() {
    let cell = tempfile::tempdir().unwrap();
    let hosted = cell.path().join("hosted");
    let victim = cell.path().join("victim");
    std::fs::create_dir_all(&hosted).unwrap();
    std::fs::create_dir_all(&victim).unwrap();
    let (base, handle, _state) = spawn_server(Some(hosted.clone())).await;
    let workspace = create_workspace(&base, "no-paths").await;
    write_marker(&hosted, &workspace.id);
    let hosted_before = snapshot(&hosted);

    // A body that names a path is not a request the endpoint understands.
    for field in ["path", "root", "workspace", "dir"] {
        let mut body = json!({ "template": "solo-full-company" });
        body[field] = json!(victim.to_str().unwrap());
        let (status, answer) = post_template(&base, &workspace.id, body).await;
        assert!(status.is_client_error(), "{field}: {status} {answer}");
        assert!(
            std::fs::read_dir(&victim).unwrap().next().is_none(),
            "{field}"
        );
        assert_eq!(snapshot(&hosted), hosted_before, "{field}");
    }

    // An identity that is a path, or traversal, is a 400 (or unroutable), never
    // a lookup of that path.
    for id in [
        "..%2F..%2Fetc",
        "%2Fetc%2Fpasswd",
        "ws_..%2F..",
        "not-a-workspace-id",
    ] {
        let (status, answer) =
            post_template(&base, id, json!({ "template": "solo-full-company" })).await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{id}: {status} {answer}"
        );
    }
    assert_eq!(snapshot(&hosted), hosted_before);

    // Override keys that would be re-keyed by `KEY=VALUE` splitting, a blank
    // template, and an empty key are 400s.
    for body in [
        json!({ "template": "solo-full-company", "overrides": { "a=b": "c" } }),
        json!({ "template": "solo-full-company", "overrides": { "": "c" } }),
        json!({ "template": "  " }),
    ] {
        let (status, answer) = post_template(&base, &workspace.id, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    assert_eq!(snapshot(&hosted), hosted_before);
    handle.abort();
}

// ---------------------------------------------------------------------------
// Tenancy and hosting
// ---------------------------------------------------------------------------

/// Insert a catalog row owned by another team of the default organization, and
/// one owned by another organization, with the real store.
async fn foreign_workspaces(state: &AppState) -> (String, String) {
    let team_uid = WorkspaceUid::generate().as_str().to_string();
    let org_uid = WorkspaceUid::generate().as_str().to_string();
    let default_org = TenantContext::default().org_id().as_str().to_string();
    let other_org = "22222222-2222-2222-2222-222222222222";
    for (org, team, uid, name) in [
        (
            default_org.as_str(),
            Some("team-other"),
            team_uid.as_str(),
            "other team ws",
        ),
        (other_org, None, org_uid.as_str(), "other org ws"),
    ] {
        let mut tx = state.db.begin_tenant_tx(org).await.expect("tx");
        let outcome = WorkspaceCatalog::create(tx.as_mut(), org, team, uid, name)
            .await
            .expect("create foreign workspace");
        assert!(
            matches!(outcome, CreateOutcome::Created(_)),
            "{uid} is created"
        );
        tx.commit().await.expect("commit");
    }
    (team_uid, org_uid)
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_fails_closed_for_another_teams_or_unknown_workspaces() {
    let hosted = tempfile::tempdir().unwrap();
    let (base, handle, state) = spawn_server(Some(hosted.path().to_path_buf())).await;
    let (team_uid, org_uid) = foreign_workspaces(&state).await;
    // A well-formed identity the catalog has never seen.
    let unknown = WorkspaceUid::generate().as_str().to_string();

    for uid in [&team_uid, &org_uid, &unknown] {
        // The hosted checkout claims this very identity: the tenant check, not
        // the marker, must stop the request, so the identity is no probe.
        write_marker(hosted.path(), uid);
        let marker_only = snapshot(hosted.path());
        let (status, answer) =
            post_template(&base, uid, json!({ "template": "solo-full-company" })).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uid}: {answer}");
        assert_eq!(
            snapshot(hosted.path()),
            marker_only,
            "{uid}: nothing may be written"
        );
    }
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn test_apply_template_is_a_conflict_when_the_server_hosts_no_such_checkout() {
    let hosted = tempfile::tempdir().unwrap();

    // (a) No hosted root configured: not defaulted to the working directory.
    let (base, handle, _state) = spawn_server(None).await;
    let workspace = create_workspace(&base, "no-root").await;
    let (status, answer) = post_template(
        &base,
        &workspace.id,
        json!({ "template": "solo-full-company" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    handle.abort();

    // (b) The hosted checkout is another workspace's, has no identity, or has
    // no marker at all.
    let (base, handle, _state) = spawn_server(Some(hosted.path().to_path_buf())).await;
    let workspace = create_workspace(&base, "elsewhere").await;
    let other = create_workspace(&base, "other").await;
    for setup in 0..3 {
        match setup {
            0 => write_marker(hosted.path(), &other.id),
            1 => {
                let config = WorkspaceConfig {
                    name: Some("unenrolled".into()),
                    ..WorkspaceConfig::default()
                };
                write_workspace_config(hosted.path(), &config).unwrap();
            }
            _ => std::fs::remove_file(hosted.path().join(".ah-workspace")).unwrap(),
        }
        let before = snapshot(hosted.path());
        let (status, answer) = post_template(
            &base,
            &workspace.id,
            json!({ "template": "solo-full-company" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "setup {setup}: {answer}");
        assert_eq!(
            snapshot(hosted.path()),
            before,
            "setup {setup}: nothing is written"
        );
        assert!(
            answer.to_string().contains("not hosted"),
            "setup {setup}: the refusal says why: {answer}"
        );
    }
    handle.abort();
}
