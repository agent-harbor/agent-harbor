// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Infinite-Canvas Multi-Session Replay REST API
//! (`ICSR-AREQ10`):
//!   - `POST /api/v1/replay/canvas/build`
//!   - `GET  /api/v1/replay/canvas/{bundle_id}/status`
//!   - `GET  /api/v1/replay/canvas/{bundle_id}/manifest`
//!   - `GET  /api/v1/replay/canvas/{bundle_id}/chunks/{*path}` (HTTP `Range` ->
//!     `206 Partial Content`, `416 Range Not Satisfiable`, `immutable` caching,
//!     path-traversal guard, and multi-tenant isolation).

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use ah_canvas_replay::{AHCR_MAGIC, ReplayManifest};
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

const TEST_JWT_SECRET: &str = "test-secret-for-canvas-replay-rest-api";
const TENANT_A: &str = "11111111-2222-3333-4444-555555555555";
const TENANT_B: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

#[derive(Debug, Serialize, Deserialize)]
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
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_owned()),
        project_id: None,
        roles: vec!["user".to_owned(), "operator".to_owned()],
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

#[tokio::test(flavor = "multi_thread")]
async fn test_rest_canvas_replay_manifest_and_range_endpoints() {
    let temp = TempDir::new().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");

    let (base_url, state, handle) = spawn_multitenant_server(temp.path()).await;
    let recordings_dir = state.config.recordings_dir.clone().expect("recordings dir configured");

    // Seed two real sessions owned by TENANT_A in the session store + local `.ahr` files.
    let req_a1 = sample_task_request(&workspace, "Canvas replay session alpha", TENANT_A);
    let ids_a1 = state.session_store.create_session(&req_a1).await.expect("create session a1");
    let sid_a1 = ids_a1.into_iter().next().expect("session a1 id");

    let req_a2 = sample_task_request(&workspace, "Canvas replay session beta", TENANT_A);
    let ids_a2 = state.session_store.create_session(&req_a2).await.expect("create session a2");
    let sid_a2 = ids_a2.into_iter().next().expect("session a2 id");

    let base_ts_ns = 1_797_300_000_000_000_000u64;
    write_test_recording(&recordings_dir, &sid_a1, "alpha", base_ts_ns);
    write_test_recording(&recordings_dir, &sid_a2, "beta", base_ts_ns + 1_000_000_000);

    let client = Client::new();
    let token_a = mint_jwt(TENANT_A);
    let token_b = mint_jwt(TENANT_B);

    // 1. Unauthenticated caller must be rejected (401).
    let unauth_resp = client
        .post(format!("{base_url}/api/v1/replay/canvas/build"))
        .json(&json!({ "session_ids": [sid_a1, sid_a2] }))
        .send()
        .await
        .expect("unauth build request");
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. TENANT_B cannot build a bundle from TENANT_A's sessions.
    let cross_tenant_build = client
        .post(format!("{base_url}/api/v1/replay/canvas/build"))
        .header(header::AUTHORIZATION, format!("Bearer {token_b}"))
        .json(&json!({ "session_ids": [sid_a1] }))
        .send()
        .await
        .expect("cross-tenant build request");
    assert!(
        cross_tenant_build.status() == StatusCode::NOT_FOUND
            || cross_tenant_build.status() == StatusCode::FORBIDDEN,
        "TENANT_B must be denied building TENANT_A sessions, got {}",
        cross_tenant_build.status()
    );

    // 3. TENANT_A triggers async directory bundle build and polls until ready.
    let build_resp = client
        .post(format!("{base_url}/api/v1/replay/canvas/build"))
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .json(&json!({
            "bundle_id": "m5-dir-bundle",
            "title": "M5 Directory Replay",
            "session_ids": [sid_a1, sid_a2],
            "mode": "directory",
            "compression": "gzip"
        }))
        .send()
        .await
        .expect("build dir bundle");
    assert!(
        build_resp.status() == StatusCode::ACCEPTED || build_resp.status() == StatusCode::OK,
        "expected 202 or 200, got {}",
        build_resp.status()
    );
    let build_body: CanvasReplayBuildResponse =
        build_resp.json().await.expect("parse build response");
    assert_eq!(build_body.bundle_id, "m5-dir-bundle");
    assert_eq!(
        build_body.manifest_url,
        "/api/v1/replay/canvas/m5-dir-bundle/manifest"
    );

    // Poll status until ready.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let status_resp = client
            .get(format!("{base_url}{}", build_body.status_url))
            .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
            .send()
            .await
            .expect("poll status");
        assert_eq!(status_resp.status(), StatusCode::OK);
        let status_body: CanvasReplayBuildResponse = status_resp.json().await.expect("status json");
        if status_body.status == CanvasReplayBuildStatus::Ready {
            break;
        }
        assert_ne!(
            status_body.status,
            CanvasReplayBuildStatus::Failed,
            "bundle build failed: {:?}",
            status_body.error
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for async bundle build"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 4. TENANT_A fetches manifest -> 200 OK with both sessions.
    let manifest_resp = client
        .get(format!(
            "{base_url}/api/v1/replay/canvas/m5-dir-bundle/manifest"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .send()
        .await
        .expect("fetch manifest");
    assert_eq!(manifest_resp.status(), StatusCode::OK);
    let manifest: ReplayManifest = manifest_resp.json().await.expect("parse ReplayManifest");
    assert_eq!(manifest.bundle_id, "m5-dir-bundle");
    assert_eq!(manifest.sessions.len(), 2);

    let first_chunk_path = manifest.sessions[0].frame_chunks[0].path.clone();
    // Manifest paths start with `chunks/frames/...`; strip leading `chunks/` when calling `/chunks/*path`.
    let rel_chunk_path = first_chunk_path.strip_prefix("chunks/").unwrap_or(&first_chunk_path);

    // 5. Full chunk fetch returns 200 OK with Accept-Ranges + immutable cache header.
    let chunk_url =
        format!("{base_url}/api/v1/replay/canvas/m5-dir-bundle/chunks/{rel_chunk_path}");
    let full_chunk_resp = client
        .get(&chunk_url)
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .send()
        .await
        .expect("fetch full chunk");
    assert_eq!(full_chunk_resp.status(), StatusCode::OK);
    assert_eq!(
        full_chunk_resp
            .headers()
            .get(header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    let cache_control = full_chunk_resp
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cache_control.contains("immutable"),
        "expected immutable Cache-Control, got '{cache_control}'"
    );
    let full_bytes = full_chunk_resp.bytes().await.expect("full chunk bytes");
    assert!(full_bytes.len() > 16);

    // 6. HTTP Range request returns 206 Partial Content with exact byte slice.
    let range_resp = client
        .get(&chunk_url)
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .header(header::RANGE, "bytes=0-15")
        .send()
        .await
        .expect("fetch range chunk");
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()),
        Some(format!("bytes 0-15/{}", full_bytes.len()).as_str())
    );
    let partial_bytes = range_resp.bytes().await.expect("partial chunk bytes");
    assert_eq!(partial_bytes.as_ref(), &full_bytes[..16]);

    // 7. Out-of-bounds Range returns 416 Range Not Satisfiable.
    let oob_resp = client
        .get(&chunk_url)
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .header(header::RANGE, "bytes=9999999-99999999")
        .send()
        .await
        .expect("oob range request");
    assert_eq!(oob_resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // 8. Path traversal attempt is rejected.
    let traversal_resp = client
        .get(format!(
            "{base_url}/api/v1/replay/canvas/m5-dir-bundle/chunks/..%2F..%2Fetc%2Fpasswd"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .send()
        .await
        .expect("traversal request");
    assert!(
        traversal_resp.status() == StatusCode::BAD_REQUEST
            || traversal_resp.status() == StatusCode::NOT_FOUND,
        "path traversal must be rejected, got {}",
        traversal_resp.status()
    );

    // 9. Tenant isolation: TENANT_B cannot read TENANT_A's manifest or chunks.
    let b_manifest = client
        .get(format!(
            "{base_url}/api/v1/replay/canvas/m5-dir-bundle/manifest"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {token_b}"))
        .send()
        .await
        .expect("tenant b manifest");
    assert_eq!(b_manifest.status(), StatusCode::NOT_FOUND);

    let b_chunk = client
        .get(&chunk_url)
        .header(header::AUTHORIZATION, format!("Bearer {token_b}"))
        .header(header::RANGE, "bytes=0-15")
        .send()
        .await
        .expect("tenant b chunk");
    assert_eq!(b_chunk.status(), StatusCode::NOT_FOUND);

    // 10. Single-file `.ahrc` bundle build (`wait: true`) + 24-byte AHCR header Range fetch.
    let ahrc_build = client
        .post(format!("{base_url}/api/v1/replay/canvas/build"))
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .json(&json!({
            "bundle_id": "m5-single-ahrc",
            "session_ids": [sid_a1, sid_a2],
            "mode": "ahrc",
            "compression": "gzip",
            "wait": true
        }))
        .send()
        .await
        .expect("build ahrc bundle");
    assert_eq!(ahrc_build.status(), StatusCode::OK);
    let ahrc_body: CanvasReplayBuildResponse = ahrc_build.json().await.expect("ahrc build json");
    let ahrc_url = ahrc_body.ahrc_url.expect("ahrc_url present");

    let ahcr_hdr_resp = client
        .get(format!("{base_url}{ahrc_url}"))
        .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
        .header(header::RANGE, "bytes=0-23")
        .send()
        .await
        .expect("fetch ahcr header range");
    assert_eq!(ahcr_hdr_resp.status(), StatusCode::PARTIAL_CONTENT);
    let ahcr_hdr = ahcr_hdr_resp.bytes().await.expect("ahcr header bytes");
    assert_eq!(ahcr_hdr.len(), 24);
    assert_eq!(&ahcr_hdr[..4], &AHCR_MAGIC);

    handle.abort();
}
