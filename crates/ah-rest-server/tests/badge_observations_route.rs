// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M6** verification of `POST
//! /api/v1/user/badge-observations` (`specs/Public-Telemetry-Badges.md`
//! § "HTTP Endpoints & Caching Contract", item 4): a daemon's periodic
//! detector delivers its session-less merge observations to the server that
//! holds the user's badge ledger, and the route applies each to the
//! **caller's own rows only** through the ledger's update-only rule.
//!
//! The real server bound in process over its in-memory SQLite database (the
//! single-database plane) in multi-tenant mode, so two users can be told
//! apart. Requests carry HS256 JWTs signed in the test with the server's
//! configured secret, exactly as the tenant middleware validates them; no
//! identity provider is involved because the no-outside-world rule forbids a
//! real one, and the JWT path is the deployment's own credential. The
//! recording-upload and SDK tokens are minted with the server's own signers
//! (`RecordingUploadTokens` over the same secret, the state's
//! `SdkTokenIssuer`), as an executor and a session's agent hold them. The
//! ledger rows are written with the real `BadgeLedgerStore`, as recording
//! ingest writes them. Nothing is mocked.
//!
//! The handler's own refusal of the two tokens is also checked by calling
//! `post_badge_observations` directly, with the credential the tenant
//! middleware attaches for each (the recording token's claims validated by
//! the server's own signer): the middleware refuses both on this path
//! first, so over HTTP the handler's check is never reached, and only a
//! direct call shows that it holds should a middleware change let one
//! through.
//!
//! The real-hosted plane (the write on the badge service pool, under forced
//! row-level security) is `hosted_badge_observations_change_only_the_callers_rows`
//! in `tests/hosted_rls_boot.rs`, which needs the ephemeral PostgreSQL of
//! `just test-hosted-serving-split-pg`.

use ah_domain_types::telemetry_badge::{
    BadgeOrgExclusions, BadgePullRequestAction, BadgePullRequestObservation, BadgePullRequestStatus,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, BadgeUserRollupStore, CreateTaskParams,
    MaterializedBadgeRollup, TaskId, TaskStore, TenantContext, TenantId,
};
use ah_rest_server::Server;
use ah_rest_server::ServerError;
use ah_rest_server::config::{DeploymentMode, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::badges::post_badge_observations;
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::recording_upload_auth::RecordingUploadAuthorization;
use ah_rest_server::recording_upload_auth::{RecordingUploadTokens, SessionImportGrant};
use ah_rest_server::sdk_auth::SdkAuthContext;
use ah_rest_server::state::AppState;
use axum::extract::{Extension, State};
use jsonwebtoken::{EncodingKey, Header, encode};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const JWT_SECRET: &str = "badge-observations-route-test-secret";
const ALICE: &str = "user-alice";
const BOB: &str = "user-bob";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(dir: &Path, name: &str) -> Self {
        let path = dir.join(format!("{name}.log"));
        let file = std::fs::File::create(&path).expect("test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn hint(&self) -> String {
        format!(
            "log: {} ({} bytes)",
            self.path.display(),
            std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
        )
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

fn token(user: &str, org: &str) -> String {
    encode(
        &Header::default(),
        &Claims {
            sub: user.to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id: Some(org.to_string()),
            project_id: None,
            roles: vec!["member".to_string()],
        },
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

fn unix_now() -> u64 {
    ah_badge_attribution::unix_now()
}

struct Harness {
    state: AppState,
    base: String,
    http: reqwest::Client,
    serve: tokio::task::JoinHandle<()>,
    org: String,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

impl Harness {
    async fn start() -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: ":memory:".to_string(),
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(JWT_SECRET.to_string()),
            ..ServerConfig::default()
        };
        let state = DefaultServerDependencies::new(config.clone())
            .await
            .expect("dependencies")
            .into_state();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            state,
            base,
            http: reqwest::Client::new(),
            serve,
            org: uuid::Uuid::new_v4().to_string(),
        }
    }

    /// POST `body` (raw bytes) with `Authorization: <authorization>`.
    async fn post(&self, authorization: &str, body: Vec<u8>) -> (u16, String) {
        let response = self
            .http
            .post(format!("{}/api/v1/user/badge-observations", self.base))
            .header(reqwest::header::AUTHORIZATION, authorization)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .expect("request");
        (
            response.status().as_u16(),
            response.text().await.expect("body"),
        )
    }

    async fn post_as(&self, user: &str, body: &Value) -> u16 {
        let bearer = format!("Bearer {}", token(user, &self.org));
        self.post(&bearer, serde_json::to_vec(body).expect("json")).await.0
    }

    /// `user`'s row of request `number` opened at `head`, as recording
    /// ingest writes it.
    async fn opened(&self, user: &str, number: u64, head: &str) {
        let exclusions = BadgeOrgExclusions::default();
        BadgeLedgerStore::new(self.state.badge_store_pool())
            .record_pull_request(
                &BadgeObserver {
                    user_id: user,
                    org_id: &self.org,
                    exclusions: &exclusions,
                },
                &BadgePullRequestObservation {
                    session_id: format!("session-{user}-{number}"),
                    repo_fingerprint: fingerprint(),
                    forge_kind: "github".to_string(),
                    pr_number: number,
                    head_sha: Some(head.to_string()),
                    action: BadgePullRequestAction::Opened,
                    observed_at: 1_000,
                },
            )
            .await
            .expect("opened");
    }

    /// `user`'s rows as `(number, status, merged_at, forge_verified, head)`.
    async fn rows(
        &self,
        user: &str,
    ) -> Vec<(
        u64,
        BadgePullRequestStatus,
        Option<u64>,
        bool,
        Option<String>,
    )> {
        BadgeLedgerStore::new(self.state.badge_store_pool())
            .pull_requests(user)
            .await
            .expect("rows")
            .into_iter()
            .map(|row| {
                (
                    row.pr_number,
                    row.status,
                    row.merged_at,
                    row.forge_verified,
                    row.latest_head_sha,
                )
            })
            .collect()
    }

    async fn materialize(&self, user: &str) {
        BadgeUserRollupStore::new(self.state.badge_store_pool())
            .put(
                user,
                &MaterializedBadgeRollup {
                    bucket_start: 300,
                    config_revision: 0,
                    rollup: "{}".into(),
                },
            )
            .await
            .expect("materialize");
    }

    async fn has_rollup(&self, user: &str) -> bool {
        BadgeUserRollupStore::new(self.state.badge_store_pool())
            .get(user)
            .await
            .expect("rollup")
            .is_some()
    }

    /// A task of `user` in the harness organization, for an SDK token.
    async fn task_of(&self, user: &str) -> String {
        let tenant = TenantContext::new(TenantId::new(self.org.clone()).expect("tenant id"));
        let task_id = format!("task-{}", uuid::Uuid::new_v4());
        TaskStore::new(self.state.db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "badge observations".to_string(),
                workspace_path: None,
                created_by_user_id: Some(user.to_string()),
            })
            .await
            .expect("task");
        task_id
    }
}

fn fingerprint() -> String {
    "a".repeat(64)
}

fn observation(number: u64, head: &str, timestamp: u64) -> Value {
    json!({
        "repo_fingerprint": fingerprint(),
        "forge_kind": "github",
        "pr_number": number,
        "head_sha": head,
        "evidence": "patch_ids",
        "timestamp": timestamp,
    })
}

fn body(observations: Vec<Value>) -> Value {
    json!({ "observations": observations })
}

/// The route's caller rule, limits and update-only effect (module
/// documentation; Verification `badge_observations_route_changes_only_the_callers_rows`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn badge_observations_route_changes_only_the_callers_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "badge_observations_route");
    let h = Harness::start().await;
    let (head, other_head) = ("1".repeat(40), "2".repeat(40));
    // Request 7: both Alice and Bob have a row. Request 8: Bob only.
    h.opened(ALICE, 7, &head).await;
    h.opened(BOB, 7, &head).await;
    h.opened(BOB, 8, &other_head).await;
    h.materialize(ALICE).await;
    h.materialize(BOB).await;
    let bob_before = h.rows(BOB).await;

    // ── refused credentials write nothing ──
    let tokens = RecordingUploadTokens::from_session_secret(JWT_SECRET);
    let import = tokens
        .mint_session_import(
            SessionImportGrant {
                executor_id: "executor-1",
                org_id: &h.org,
                owner_user_id: Some(ALICE),
            },
            Duration::from_secs(600),
        )
        .expect("session-import token");
    let valid = serde_json::to_vec(&body(vec![observation(7, &head, 2_000)])).expect("json");
    let (status, text) = h.post(&format!("AhRecordingToken {import}"), valid.clone()).await;
    log.line(format!("recording token: {status} {text}"));
    assert_eq!(status, 403, "a recording token is refused; {}", log.hint());
    let task = h.task_of(ALICE).await;
    let sdk = h
        .state
        .sdk_tokens
        .mint_manager_token_for_tenant(&task, Some(&h.org))
        .expect("SDK token");
    let (status, text) = h.post(&format!("AhSdkToken {sdk}"), valid.clone()).await;
    log.line(format!("SDK token: {status} {text}"));
    assert_eq!(status, 403, "an SDK token is refused; {}", log.hint());
    let (status, _) = h.post("Bearer not-a-token", valid.clone()).await;
    assert_eq!(status, 401, "no credential, no write");
    // The handler refuses both by itself too (module documentation).
    let alice = AuthenticatedTenantPrincipal {
        user_id: Some(ALICE.to_string()),
        role: None,
    };
    let sdk_context = SdkAuthContext {
        task_id: task.clone(),
        org_id: Some(h.org.clone()),
        active_team_id: None,
        subject: ALICE.to_string(),
        role: "manager".to_string(),
        origin: None,
        session_id: None,
    };
    let claims = tokens.validate(&import).expect("the session-import token's claims");
    for (what, sdk, recording) in [
        ("an SDK token", Some(Extension(sdk_context)), None),
        (
            "a recording token",
            None,
            Some(Extension(RecordingUploadAuthorization(claims))),
        ),
    ] {
        let answer = post_badge_observations(
            State(h.state.clone()),
            Extension(alice.clone()),
            sdk,
            recording,
            axum::body::Body::from(valid.clone()),
        )
        .await;
        log.line(format!("{what}, handler called directly: {answer:?}"));
        assert!(
            matches!(answer, Err(ServerError::Forbidden(_))),
            "the handler refuses {what}; {}",
            log.hint()
        );
    }
    assert!(
        h.rows(ALICE).await.iter().all(|row| row.1 == BadgePullRequestStatus::Opened),
        "nothing written by a refused caller; {}",
        log.hint()
    );

    // ── malformed bodies are 400 and write nothing ──
    let mut unknown = observation(7, &head, 2_000);
    unknown["branch"] = "feature/hidden-branch".into();
    let too_many: Vec<Value> = (0..257).map(|_| observation(7, &head, 2_000)).collect();
    let mut oversized = observation(7, &head, 2_000);
    oversized["forge_kind"] = "x".repeat(70 * 1024).into();
    for (what, bad) in [
        ("257 observations", body(too_many)),
        ("a malformed fingerprint", {
            let mut bad = observation(7, &head, 2_000);
            bad["repo_fingerprint"] = "github.com/acme-private/secret-widgets".into();
            body(vec![bad])
        }),
        (
            "a malformed head",
            body(vec![observation(7, "main", 2_000)]),
        ),
        ("an unknown field", body(vec![unknown])),
        ("an unknown outer field", {
            let mut bad = body(vec![observation(7, &head, 2_000)]);
            bad["remote"] = "origin".into();
            bad
        }),
        ("an oversized body", body(vec![oversized])),
    ] {
        let status = h.post_as(ALICE, &bad).await;
        log.line(format!("{what}: {status}"));
        assert_eq!(status, 400, "{what}; {}", log.hint());
    }
    // A body past 64 KiB is refused for its size alone: a valid one,
    // padded with whitespace, which the route would otherwise apply.
    let mut padded = valid.clone();
    padded.splice(1..1, std::iter::repeat_n(b' ', 64 * 1024));
    assert!(
        serde_json::from_slice::<Value>(&padded).is_ok(),
        "still valid JSON"
    );
    let (status, _) = h.post(&format!("Bearer {}", token(ALICE, &h.org)), padded).await;
    log.line(format!("a valid body past the limit: {status}"));
    assert_eq!(status, 400, "a valid body past the limit; {}", log.hint());
    let (status, _) = h
        .post(
            &format!("Bearer {}", token(ALICE, &h.org)),
            b"{\"observations\": [".to_vec(),
        )
        .await;
    assert_eq!(status, 400, "a malformed body");
    assert!(
        h.rows(ALICE).await.iter().all(|row| row.1 == BadgePullRequestStatus::Opened),
        "nothing written by a refused body; {}",
        log.hint()
    );
    assert!(h.has_rollup(ALICE).await, "no change, the rollup stays");

    // ── Alice's observation of request 7 marks only her row ──
    let before = unix_now();
    let future = before + 7 * 24 * 60 * 60;
    assert_eq!(
        h.post_as(ALICE, &body(vec![observation(7, &head, future)])).await,
        204
    );
    let after = unix_now();
    let alice = h.rows(ALICE).await;
    log.line(format!("alice after: {alice:?}"));
    assert_eq!(alice.len(), 1, "{}", log.hint());
    let (number, status, merged_at, verified, row_head) = alice[0].clone();
    assert_eq!((number, status), (7, BadgePullRequestStatus::Merged));
    let merged_at = merged_at.expect("a merge time");
    assert!(
        (before..=after).contains(&merged_at),
        "a future timestamp counts as the receipt time ({before}..={after}): {merged_at}; {}",
        log.hint()
    );
    assert!(!verified, "a merge seen in Git is not forge-verified");
    assert_eq!(row_head.as_deref(), Some(head.as_str()), "the head is kept");
    assert_eq!(h.rows(BOB).await, bob_before, "Bob's rows are untouched");
    assert!(
        !h.has_rollup(ALICE).await,
        "a change drops the caller's rollup"
    );
    assert!(h.has_rollup(BOB).await, "and no one else's");

    // ── a request Alice has no row of inserts nothing; a repeat changes
    // nothing; both are still 204 ──
    h.materialize(ALICE).await;
    assert_eq!(
        h.post_as(ALICE, &body(vec![observation(8, &other_head, 3_000)])).await,
        204
    );
    assert_eq!(h.rows(ALICE).await.len(), 1, "nothing inserted");
    assert_eq!(
        h.rows(BOB).await,
        bob_before,
        "Bob's request 8 is untouched"
    );
    assert_eq!(
        h.post_as(ALICE, &body(vec![observation(7, &head, future)])).await,
        204
    );
    assert_eq!(h.rows(ALICE).await, alice, "a repeat changes nothing");
    assert!(h.has_rollup(ALICE).await, "no change, the rollup stays");
    // An earlier time moves the merge time earlier, never later.
    assert_eq!(
        h.post_as(ALICE, &body(vec![observation(7, &head, 5_000)])).await,
        204
    );
    assert_eq!(h.rows(ALICE).await[0].2, Some(5_000));
    assert_eq!(
        h.post_as(ALICE, &body(vec![observation(7, &head, 6_000)])).await,
        204
    );
    assert_eq!(
        h.rows(ALICE).await[0].2,
        Some(5_000),
        "the earliest is kept"
    );
    // A head no session of Alice's saw on the request changes nothing.
    assert_eq!(
        h.post_as(ALICE, &body(vec![observation(7, &"3".repeat(40), 4_000)])).await,
        204
    );
    assert_eq!(h.rows(ALICE).await[0].2, Some(5_000));
    // An empty list is a valid request.
    assert_eq!(h.post_as(ALICE, &body(Vec::new())).await, 204);
}
