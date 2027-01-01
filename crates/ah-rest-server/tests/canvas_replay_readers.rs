// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who reads a canvas replay bundle (`specs/Infinite-Canvas-Session-Replay.md`
//! § 7.1, "Who reads a bundle"): its status, manifest and chunks are served
//! only to the caller that built it, and only while that caller may address
//! every included session by the session routes' own rule, asked at every
//! read. Every refusal is the answer an unknown bundle gets.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use ah_canvas_replay::ReplayManifest;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_recorder::format::{RecData, RecResize, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    handlers::canvas_replay::{CanvasReplayBuildResponse, CanvasReplayBuildStatus},
    state::AppState,
};
use chrono::Utc;
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::JoinHandle;

const TEST_JWT_SECRET: &str = "test-secret-for-canvas-replay-readers";
const ORG: &str = "11111111-2222-3333-4444-555555555555";

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

/// A token of `user` in [`ORG`] with `roles`. An `operator` addresses the
/// organization-level sessions these tests create; a plain `user` does not.
fn token(user: &str, roles: &[&str]) -> String {
    let claims = Claims {
        sub: user.to_owned(),
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(ORG.to_owned()),
        project_id: None,
        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode test JWT")
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "REST server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn spawn_multitenant_server(temp_dir: &Path) -> (String, AppState, JoinHandle<()>) {
    let recordings_dir = temp_dir.join("recordings");
    fs::create_dir_all(&recordings_dir).expect("create recordings dir");

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_owned()),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        database_path: temp_dir.join("canvas-replay.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir),
        enable_cors: true,
        ..ServerConfig::default()
    };

    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("default server deps");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state.clone()).await.expect("create server");
    let bound = server.bind().await.expect("bind server");
    let base_url = format!("http://{}", bound.local_addr());

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    wait_for_health(&base_url).await;
    (base_url, state, handle)
}

fn sample_task_request(workspace: &Path, prompt: &str, org_id: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some(org_id.to_owned()),
        project_id: None,
        prompt: prompt.to_owned(),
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
        working_copy_mode: Some("in_place".to_owned()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_owned(),
            },
            model: "sonnet".to_owned(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_owned()),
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

fn write_test_recording(recordings_dir: &Path, session_id: &str, banner: &str, start_ns: u64) {
    let sess_dir = recordings_dir.join(session_id);
    fs::create_dir_all(&sess_dir).expect("create session recording dir");
    let ahr_path = sess_dir.join(ah_core::SESSION_RECORDING_AHR_FILE_NAME);

    let mut writer = AhrWriter::create(&ahr_path, WriterConfig::default()).expect("create ahr");
    writer
        .append_record(Record::Resize(RecResize::new(start_ns, 100, 30)))
        .expect("append resize");

    let mut offset = 0u64;
    for step in 0..8u64 {
        let line = format!(
            "\x1b[36m[{banner}]\x1b[0m step={step:02} compiling crate-mod-{step} ... \x1b[32mOK\x1b[0m\r\n"
        );
        writer
            .append_record(Record::Data(RecData::new(
                start_ns + (step + 1) * 500_000_000,
                offset,
                line.as_bytes().to_vec(),
            )))
            .expect("append data");
        offset += line.len() as u64;
    }
    writer.finalize().expect("finalize ahr");
}

/// Two organization-level sessions of [`ORG`] with recordings on disk.
async fn two_sessions(state: &AppState, workspace: &Path) -> (String, String) {
    let recordings_dir = state.config.recordings_dir.clone().expect("recordings dir configured");
    let mut ids = Vec::new();
    for (n, banner) in ["first", "second"].iter().enumerate() {
        let req = sample_task_request(workspace, &format!("Canvas replay {banner}"), ORG);
        let id = state
            .session_store
            .create_session(&req)
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("session id");
        write_test_recording(
            &recordings_dir,
            &id,
            banner,
            1_797_300_000_000_000_000u64 + n as u64 * 1_000_000_000,
        );
        ids.push(id);
    }
    (ids.remove(0), ids.remove(0))
}

/// Build the directory bundle `bundle_id` of `sessions` as `builder` and wait for it.
async fn build(base_url: &str, builder: &str, bundle_id: &str, sessions: &[&str]) {
    let resp = Client::new()
        .post(format!("{base_url}/api/v1/replay/canvas/build"))
        .header(header::AUTHORIZATION, format!("Bearer {builder}"))
        .json(&json!({
            "bundle_id": bundle_id,
            "session_ids": sessions,
            "mode": "directory",
            "wait": true
        }))
        .send()
        .await
        .expect("build request");
    assert_eq!(resp.status(), StatusCode::OK, "build of {bundle_id}");
    let body: CanvasReplayBuildResponse = resp.json().await.expect("build response");
    assert_eq!(body.status, CanvasReplayBuildStatus::Ready);
}

/// A build request as `caller`, its status and body.
async fn build_raw(
    base_url: &str,
    caller: &str,
    request: serde_json::Value,
) -> (StatusCode, String) {
    let resp = Client::new()
        .post(format!("{base_url}/api/v1/replay/canvas/build"))
        .header(header::AUTHORIZATION, format!("Bearer {caller}"))
        .json(&request)
        .send()
        .await
        .expect("build request");
    let status = resp.status();
    (status, resp.text().await.expect("build body"))
}

/// The three reads of a bundle: status, manifest, and its first chunk.
fn read_urls(base_url: &str, bundle_id: &str, chunk: &str) -> [String; 3] {
    let api = format!("{base_url}/api/v1/replay/canvas/{bundle_id}");
    [
        format!("{api}/status"),
        format!("{api}/manifest"),
        format!("{api}/chunks/{chunk}"),
    ]
}

/// The first chunk's path below `/chunks/`, read by `builder`.
async fn first_chunk(base_url: &str, builder: &str, bundle_id: &str) -> String {
    let resp = Client::new()
        .get(format!(
            "{base_url}/api/v1/replay/canvas/{bundle_id}/manifest"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {builder}"))
        .send()
        .await
        .expect("manifest request");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the builder reads the manifest"
    );
    let manifest: ReplayManifest = resp.json().await.expect("manifest");
    let path = manifest.sessions[0].frame_chunks[0].path.clone();
    path.strip_prefix("chunks/").unwrap_or(&path).to_owned()
}

async fn get(url: &str, caller: &str) -> (StatusCode, String) {
    let resp = Client::new()
        .get(url)
        .header(header::AUTHORIZATION, format!("Bearer {caller}"))
        .send()
        .await
        .expect("read request");
    let status = resp.status();
    (status, resp.text().await.expect("read body"))
}

/// Every read of `bundle_id` by `caller` succeeds.
async fn assert_reads(base_url: &str, caller: &str, bundle_id: &str, chunk: &str) {
    for url in read_urls(base_url, bundle_id, chunk) {
        let (status, _) = get(&url, caller).await;
        assert_eq!(status, StatusCode::OK, "{url}");
    }
}

/// Every read of `bundle_id` by `caller` is answered exactly as the same read of
/// a bundle that does not exist: the refusal does not tell that it exists.
async fn assert_refused_as_unknown(base_url: &str, caller: &str, bundle_id: &str, chunk: &str) {
    const UNKNOWN: &str = "no-such-bundle";
    assert_eq!(
        UNKNOWN.len(),
        bundle_id.len(),
        "the ids differ only in their text"
    );
    let refused = read_urls(base_url, bundle_id, chunk);
    let unknown = read_urls(base_url, UNKNOWN, chunk);
    for (refused, unknown) in refused.iter().zip(unknown.iter()) {
        let (status, body) = get(refused, caller).await;
        let (unknown_status, unknown_body) = get(unknown, caller).await;
        assert_eq!(unknown_status, StatusCode::NOT_FOUND, "{unknown}");
        assert_eq!(status, unknown_status, "{refused}");
        assert_eq!(body.replace(bundle_id, UNKNOWN), unknown_body, "{refused}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_is_read_by_its_builder_alone() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");
    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let (first, second) = two_sessions(&state, &workspace).await;

    let builder = token("builder", &["operator"]);
    build(&base_url, &builder, "the-bundle-id1", &[&first, &second]).await;
    let chunk = first_chunk(&base_url, &builder, "the-bundle-id1").await;
    assert_reads(&base_url, &builder, "the-bundle-id1", &chunk).await;

    // A colleague who may read both sessions, and one who may read neither.
    let colleague = token("colleague", &["operator"]);
    assert_refused_as_unknown(&base_url, &colleague, "the-bundle-id1", &chunk).await;
    let member = token("member", &["user"]);
    assert_refused_as_unknown(&base_url, &member, "the-bundle-id1", &chunk).await;
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_builder_who_loses_a_right_to_an_included_session_reads_nothing() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");
    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let (first, second) = two_sessions(&state, &workspace).await;

    let as_operator = token("builder", &["operator"]);
    build(
        &base_url,
        &as_operator,
        "the-bundle-id2",
        &[&first, &second],
    )
    .await;
    let chunk = first_chunk(&base_url, &as_operator, "the-bundle-id2").await;

    // The same user without the role that reaches organization-level sessions.
    let as_member = token("builder", &["user"]);
    assert_refused_as_unknown(&base_url, &as_member, "the-bundle-id2", &chunk).await;
    // Asked at every read: with the role back, the bundle reads again.
    assert_reads(&base_url, &as_operator, "the-bundle-id2", &chunk).await;
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_session_closes_the_bundles_that_include_it() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");
    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let (first, second) = two_sessions(&state, &workspace).await;

    let builder = token("builder", &["operator"]);
    build(&base_url, &builder, "the-bundle-id3", &[&first, &second]).await;
    let chunk = first_chunk(&base_url, &builder, "the-bundle-id3").await;

    // The second of the two: every included session is asked, not the first only.
    state
        .session_store
        .delete_session(&second)
        .await
        .expect("delete the second session");
    assert_refused_as_unknown(&base_url, &builder, "the-bundle-id3", &chunk).await;
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_on_disk_that_records_no_builder_is_read_by_nobody() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");
    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let (first, second) = two_sessions(&state, &workspace).await;

    let builder = token("builder", &["operator"]);
    build(&base_url, &builder, "the-bundle-id4", &[&first, &second]).await;
    let chunk = first_chunk(&base_url, &builder, "the-bundle-id4").await;

    // A record as it was written before builders were recorded, found on disk
    // under a new id (as after a restart: nothing of it is in memory).
    let recordings_dir = state.config.recordings_dir.clone().expect("recordings dir");
    let bundles = recordings_dir.join("canvas-replay-bundles").join(ORG);
    let old_root = bundles.join("old-bundle-id4");
    fs::create_dir_all(&old_root).expect("create old bundle dir");
    let mut meta: serde_json::Value = serde_json::from_slice(
        &fs::read(bundles.join("the-bundle-id4").join("bundle-meta.json")).expect("read meta"),
    )
    .expect("parse meta");
    let meta_obj = meta.as_object_mut().expect("meta object");
    assert!(
        meta_obj.remove("built_by").is_some(),
        "a new record names its builder"
    );
    meta_obj.insert("bundle_id".into(), json!("old-bundle-id4"));
    meta_obj.insert("bundle_root".into(), json!(old_root));
    fs::write(
        old_root.join("bundle-meta.json"),
        serde_json::to_vec(&meta).expect("encode meta"),
    )
    .expect("write old meta");
    // Its content is not copied: the refusal comes before any of it is read,
    // and without the refusal its status alone answers `200 OK`.
    assert_refused_as_unknown(&base_url, &builder, "old-bundle-id4", &chunk).await;
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_id_is_built_once() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");
    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let (first, second) = two_sessions(&state, &workspace).await;

    let builder = token("builder", &["operator"]);
    let (status, _) = build_raw(
        &base_url,
        &builder,
        json!({ "bundle_id": "the-bundle-id5", "session_ids": [first, second], "mode": "ahrc", "wait": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the first build");

    // A second build of the id, even of fewer sessions, is refused: it would
    // otherwise write into the first build's directory, whose container still
    // holds both sessions.
    state
        .session_store
        .delete_session(&second)
        .await
        .expect("delete the second session");
    let (status, _) = build_raw(
        &base_url,
        &builder,
        json!({ "bundle_id": "the-bundle-id5", "session_ids": [first], "mode": "directory", "wait": true }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a second build of the same id"
    );
    assert_refused_as_unknown(&base_url, &builder, "the-bundle-id5", "bundle.ahrc").await;
    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_takes_only_sessions_its_builder_may_address() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");
    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let (first, second) = two_sessions(&state, &workspace).await;

    // A member who may address neither organization-level session: a named one
    // is answered as a session that does not exist, and "all sessions" finds none.
    let member = token("member", &["user"]);
    const UNKNOWN_SESSION: &str = "no-such-session";
    let (status, body) = build_raw(
        &base_url,
        &member,
        json!({ "session_ids": [first], "wait": true }),
    )
    .await;
    let (unknown_status, unknown_body) = build_raw(
        &base_url,
        &member,
        json!({ "session_ids": [UNKNOWN_SESSION], "wait": true }),
    )
    .await;
    assert_eq!(unknown_status, StatusCode::NOT_FOUND);
    assert_eq!(
        status, unknown_status,
        "a named session the member may not address"
    );
    assert_eq!(body.replace(&first, UNKNOWN_SESSION), unknown_body);
    let (status, _) = build_raw(&base_url, &member, json!({ "wait": true })).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "no session for the member to index"
    );

    // An operator's "all sessions" build takes both.
    let operator = token("builder", &["operator"]);
    let (status, body) = build_raw(&base_url, &operator, json!({ "wait": true })).await;
    assert_eq!(status, StatusCode::OK);
    let built: CanvasReplayBuildResponse = serde_json::from_str(&body).expect("build response");
    assert_eq!(built.session_count, 2, "both of {first} and {second}");
    handle.abort();
}
