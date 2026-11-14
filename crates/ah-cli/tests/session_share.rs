// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI e2e tests for `ah session share` (Session-Sharing **M12**).
//!
//! These run the real `ah` binary against a stub REST server that implements
//! the M6 mint / list / revoke endpoints with in-memory state and the M11 scope
//! ceiling, mirroring `rest_branch_share_cli.rs`. The stub returns permalinks
//! under a configured origin so the CLI's "print the server-resolved permalink"
//! behavior is exercised end-to-end (M5 origin parity), and enforces
//! `sharing.max-scope` so the audited-refusal path is genuine.
//!
//! * `test_session_share_mints_and_prints_permalink` — `ah session share <ID>
//!   --mode view --scope signed-in` posts to the shares endpoint and prints the
//!   resolved permalink under the server's configured origin.
//! * `test_session_share_scope_ceiling_and_anyone_confirm` — a scope broader
//!   than `sharing.max-scope` is refused with the audited error; minting
//!   `anyone-with-link` without `--yes` is refused client-side, with `--yes` it
//!   mints.
//! * `test_session_share_list_and_revoke` — `share list` shows the active link
//!   and `share revoke --link` removes it (roundtrip against the stub).
//!
//! @tag session-sharing cli

use ah_process_output::ReliableOutput;
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

use ah_rest_api_contract::sharing::{
    MintShareRequest, MintShareResponse, ShareGrant, ShareListResponse, ShareScope,
    visibility_preview,
};
use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{Path as AxPath, State},
    http::StatusCode,
    routing::{get, post},
};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

/// In-memory stub state: the configured share origin, the operator scope
/// ceiling, and the persisted grants.
#[derive(Clone)]
struct StubState {
    origin: String,
    max_scope: Option<ShareScope>,
    grants: Arc<Mutex<Vec<ShareGrant>>>,
    minted: Arc<Mutex<Vec<MintShareRequest>>>,
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_stub(
    origin: &str,
    max_scope: Option<ShareScope>,
) -> Result<(RunningServer, StubState)> {
    let state = StubState {
        origin: origin.to_string(),
        max_scope,
        grants: Arc::new(Mutex::new(Vec::new())),
        minted: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route(
            "/api/v1/sessions/:id/shares",
            post(mint_share).get(list_shares),
        )
        .route(
            "/api/v1/sessions/:id/shares/:grant_id",
            axum::routing::delete(revoke_share),
        )
        // A harmless health route in case discovery probes it.
        .route("/api/v1/healthz", get(|| async { "ok" }))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("stub server");
    });
    Ok((RunningServer { base_url, handle }, state))
}

async fn mint_share(
    State(state): State<StubState>,
    AxPath(session_id): AxPath<String>,
    Json(req): Json<MintShareRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    state.minted.lock().unwrap().push(req.clone());

    // Enforce the operator scope ceiling (Session-Sharing M11) with the same
    // audited error the real server returns.
    if let Some(ceiling) = state.max_scope {
        if req.scope > ceiling {
            let body = serde_json::json!({
                "type": "about:blank",
                "title": "Forbidden",
                "status": 403,
                "detail": format!(
                    "share scope {:?} exceeds this server's sharing.max-scope ceiling of {:?}",
                    req.scope, ceiling
                ),
            });
            return (StatusCode::FORBIDDEN, Json(body));
        }
    }

    let id = Uuid::new_v4().to_string();
    let token = Uuid::new_v4().simple().to_string();
    let grant = ShareGrant {
        id: id.clone(),
        session_id: session_id.clone(),
        org_id: "default".to_string(),
        created_by: None,
        mode: req.mode,
        scope: req.scope,
        expires_at: req.expires_at,
        revoked_at: None,
        max_drivers: req.max_drivers,
        approval_policy: req.approval_policy,
        created_at: 1,
    };
    state.grants.lock().unwrap().push(grant.clone());

    let response = MintShareResponse {
        grant,
        token: token.clone(),
        permalink: format!("{}/s/{}?st={}", state.origin, session_id, token),
        preview: visibility_preview(req.scope),
    };
    (
        StatusCode::CREATED,
        Json(serde_json::to_value(response).unwrap()),
    )
}

async fn list_shares(
    State(state): State<StubState>,
    AxPath(_session_id): AxPath<String>,
) -> Json<ShareListResponse> {
    let shares = state.grants.lock().unwrap().clone();
    Json(ShareListResponse { shares })
}

async fn revoke_share(
    State(state): State<StubState>,
    AxPath((_session_id, grant_id)): AxPath<(String, String)>,
) -> StatusCode {
    let mut grants = state.grants.lock().unwrap();
    let before = grants.len();
    grants.retain(|g| g.id != grant_id);
    if grants.len() == before {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::NO_CONTENT
    }
}

fn run_ah(ah_home: &Path, cwd: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))
}

fn run_ah_stdout(ah_home: &Path, cwd: &Path, args: &[&str]) -> Result<String> {
    let output = run_ah(ah_home, cwd, args)?;
    if !output.status.success() {
        bail!(
            "ah {} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn run_ah_failure(ah_home: &Path, cwd: &Path, args: &[&str]) -> Result<String> {
    let output = run_ah(ah_home, cwd, args)?;
    if output.status.success() {
        bail!(
            "ah {} unexpectedly succeeded\nstdout:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout)
        );
    }
    Ok(String::from_utf8(output.stderr)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_session_share_mints_and_prints_permalink() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;
    let origin = "https://ah.example.com";
    let (server, state) = start_stub(origin, None).await?;

    let stdout = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "sess-123",
            "--mode",
            "view",
            "--scope",
            "signed-in",
            "--remote-server",
            &server.base_url,
        ],
    )?;

    // The printed permalink is the server-resolved one under the configured origin.
    let permalink = stdout.trim();
    assert!(
        permalink.starts_with(&format!("{origin}/s/sess-123?st=")),
        "permalink must be under the configured origin; got {permalink:?}"
    );

    // The CLI posted the mapped mode + scope.
    let minted = state.minted.lock().unwrap().clone();
    assert_eq!(minted.len(), 1);
    assert_eq!(
        minted[0].mode,
        ah_rest_api_contract::sharing::ShareMode::View
    );
    assert_eq!(minted[0].scope, ShareScope::SignedIn);

    server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_session_share_scope_ceiling_and_anyone_confirm() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;

    // Ceiling case: max-scope = org_members refuses a broader signed-in mint with
    // the audited error (signed-in needs no confirmation, so the request reaches
    // the server).
    let (ceiling_server, _s1) =
        start_stub("https://ah.example.com", Some(ShareScope::OrgMembers)).await?;
    let stderr = run_ah_failure(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "sess-ceiling",
            "--scope",
            "signed-in",
            "--remote-server",
            &ceiling_server.base_url,
        ],
    )?;
    assert!(
        stderr.contains("ceiling") || stderr.contains("max-scope"),
        "ceiling refusal must carry the audited error; got: {stderr}"
    );
    ceiling_server.stop().await;

    // Confirmation case: a permissive server (max-scope = anyone_with_link). Even
    // so, the CLI refuses an anyone-with-link mint without --yes (stdin is not a
    // TTY under the test harness) BEFORE calling the server.
    let (open_server, open_state) =
        start_stub("https://ah.example.com", Some(ShareScope::AnyoneWithLink)).await?;
    let stderr = run_ah_failure(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "sess-anyone",
            "--scope",
            "anyone-with-link",
            "--remote-server",
            &open_server.base_url,
        ],
    )?;
    assert!(
        stderr.contains("--yes"),
        "anyone-with-link without --yes must be refused; got: {stderr}"
    );
    assert!(
        open_state.minted.lock().unwrap().is_empty(),
        "no request should reach the server without confirmation"
    );

    // With --yes the anyone-with-link mint proceeds.
    let stdout = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "sess-anyone",
            "--scope",
            "anyone-with-link",
            "--yes",
            "--remote-server",
            &open_server.base_url,
        ],
    )?;
    assert!(stdout.trim().starts_with("https://ah.example.com/s/sess-anyone?st="));
    assert_eq!(open_state.minted.lock().unwrap().len(), 1);
    assert_eq!(
        open_state.minted.lock().unwrap()[0].scope,
        ShareScope::AnyoneWithLink
    );

    open_server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_session_share_list_and_revoke() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;
    let (server, _state) = start_stub("https://ah.example.com", None).await?;

    // Mint a link.
    let permalink = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "sess-lr",
            "--mode",
            "view",
            "--scope",
            "org-members",
            "--remote-server",
            &server.base_url,
        ],
    )?;
    let permalink = permalink.trim().to_string();
    assert!(permalink.contains("/s/sess-lr?st="));

    // list shows the active link; capture its grant id (first column).
    let list = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "list",
            "sess-lr",
            "--remote-server",
            &server.base_url,
        ],
    )?;
    let line = list.lines().next().expect("list should show one active link");
    let grant_id = line.split('\t').next().expect("grant id column").to_string();
    assert!(!grant_id.is_empty());
    assert!(line.contains("view"));
    assert!(line.contains("org-members"));

    // revoke --link removes it.
    let revoke_out = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "revoke",
            "sess-lr",
            "--link",
            &grant_id,
            "--remote-server",
            &server.base_url,
        ],
    )?;
    assert!(revoke_out.contains(&grant_id));

    // list is now empty.
    let list_after = run_ah_stdout(
        &ah_home,
        temp.path(),
        &[
            "session",
            "share",
            "list",
            "sess-lr",
            "--remote-server",
            &server.base_url,
        ],
    )?;
    assert!(
        list_after.trim().is_empty(),
        "revoked link must not appear in the active list; got: {list_after:?}"
    );

    server.stop().await;
    Ok(())
}
