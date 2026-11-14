// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M3** verification: forge webhooks confirm the
//! merge of requests Agent Harbor sessions recorded, and only those
//! (`specs/Public-Telemetry-Badges.md` § "Optional Forge Webhook
//! Verification", core invariant 3).
//!
//! The production path end to end: the real server, bound in process on a
//! loopback port, over its real in-memory SQLite database; the GitHub and
//! GitLab installs seeded as the install flows write them; a task created by
//! user `alice` through the real `TaskStore`, whose sessions record their
//! attribution events through `add_session_event`, built by the executor-side
//! builders of `ah-badge-attribution` with fingerprints read from real Git
//! repositories (`RepoFingerprints::of`); the ledger rows written by the
//! badge materialization (`user_badge_rollup`), as M2 writes them.
//!
//! No mock: the webhooks are real GitHub `pull_request` and GitLab
//! `merge_request` payload shapes, signed in the test with the install's
//! secret exactly as the forge signs them (the no-outside-world rule forbids
//! registering a real App or hook). Each test's log goes to a file under the
//! temporary directory, named only when an assertion fails.

use ah_badge_attribution::{
    CommitStats, PullRequestAttribution, RepoFingerprints, commit_events, pull_request_event,
};
use ah_bot_manager::adapters::github::signature::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER,
    compute_signature as github_signature,
};
use ah_bot_manager::adapters::gitlab::signature::{
    GITLAB_DELIVERY_HEADER, GITLAB_LEGACY_TOKEN_HEADER, GITLAB_SIGNATURE_HEADER,
    compute_signature as gitlab_signature,
};
use ah_bot_manager::{CreateChannelParams, CreateOrgInstallParams};
use ah_domain_types::telemetry_badge::{BadgeWindow, TelemetryBadgeConfig};
use ah_local_db::{CreateTaskParams, DEFAULT_TENANT_ID, TaskId, TaskStore, TenantContext};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, CreateTaskRequest, SessionEvent, SessionStatus,
};
use ah_rest_server::DeploymentMode;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::state::AppState;
use ah_rest_server::telemetry_badges::{
    BadgeOwner, save_telemetry_badge_config, user_badge_rollup,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

const ALICE: &str = "user-alice";
const GITHUB_URL_SECRET: &str = "wh-route-badge-github";
const GITHUB_SIGNING_SECRET: &str = "badge-github-app-webhook-secret";
const GITLAB_URL_SECRET: &str = "wh-route-badge-gitlab";
const GITLAB_SIGNING_SECRET: &str = "badge-gitlab-hook-token";

/// The repository names, request title and branch that must never reach a
/// log line or a stored row.
const PRIVATE_NAMES: &[&str] = &[
    "acme-private",
    "Acme-Private",
    "secret-widgets",
    "Secret-Widgets",
    "hush-group",
    "classified-tool",
    "Top secret launch plan",
    "feature/hidden-branch",
];

// ── test log and captured tracing output ──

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

/// Every tracing line the process writes, shared by the tests of this binary.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn captured_logs() -> &'static CapturedLogs {
    static LOGS: OnceLock<CapturedLogs> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = CapturedLogs::default();
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(logs.clone())
            .try_init();
        logs
    })
}

fn captured_text() -> String {
    String::from_utf8_lossy(&captured_logs().0.lock().expect("captured logs")).into_owned()
}

// ── real repositories for the fingerprints ──

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Session Agent",
            "-c",
            "user.email=agent@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository whose `origin` is `remote`, with one commit, and the
/// fingerprints a session working in it records.
fn repository(root: &Path, name: &str, remote: &str) -> (RepoFingerprints, String) {
    let repo = root.join(name);
    std::fs::create_dir_all(&repo).expect("repository dir");
    git(&repo, &["init", "-q"]);
    git(&repo, &["remote", "add", "origin", remote]);
    std::fs::write(repo.join("lib.rs"), "fn lib() {}\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "agent work"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let fingerprints = RepoFingerprints::of(&repo, None).expect("fingerprints of a repository");
    (fingerprints, head)
}

fn commit(sha: &str) -> CommitStats {
    CommitStats {
        sha: sha.to_string(),
        parents: vec!["0".repeat(40)],
        authored_at: "2026-11-01T08:00:00Z".to_string(),
        committed_at: 0,
        lines_added: 4,
        lines_removed: 1,
        doc_lines_delta: 0,
        patch_id_sha256: Some("d".repeat(64)),
        message_digest_sha256: None,
    }
}

fn opened(
    fingerprints: &RepoFingerprints,
    forge: BadgeForgeKind,
    number: u64,
    head: &str,
) -> PullRequestAttribution {
    PullRequestAttribution {
        repo_fingerprint: fingerprints.repo.clone(),
        forge_kind: forge,
        number,
        head_sha: head.to_string(),
        state: BadgePullRequestState::Opened,
    }
}

// ── the server, its installs and alice's sessions ──

fn request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "badge forge webhook",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [{
            "agent": { "software": "claude", "version": "latest" },
            "model": "sonnet",
            "count": 1,
        }],
    }))
    .expect("request")
}

struct Harness {
    state: AppState,
    addr: std::net::SocketAddr,
    serve: tokio::task::JoinHandle<()>,
    store: DatabaseSessionStore,
    task_id: String,
    http: reqwest::Client,
}

impl Harness {
    async fn start() -> Self {
        captured_logs();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: ":memory:".to_string(),
            ..ServerConfig::default()
        };
        let state = DefaultServerDependencies::new(config.clone())
            .await
            .expect("dependencies")
            .into_state();
        for (network, url_secret, signing_secret) in [
            ("github", GITHUB_URL_SECRET, GITHUB_SIGNING_SECRET),
            ("gitlab", GITLAB_URL_SECRET, GITLAB_SIGNING_SECRET),
        ] {
            let channel = state
                .channel_store
                .create(
                    &TenantContext::default(),
                    &CreateChannelParams {
                        channel_type: network.to_string(),
                        chat_id: None,
                        token: Some("placeholder".to_string()),
                        agent: None,
                        workspace_path: None,
                        model: None,
                        config: HashMap::new(),
                        purpose: None,
                        transport: None,
                        production: false,
                        id: None,
                    },
                )
                .await
                .expect("channel");
            state
                .chat_org_installs
                .create(CreateOrgInstallParams {
                    channel_id: channel.record.id.clone(),
                    channel_type: network.to_string(),
                    platform_org_id: "installing-org".to_string(),
                    platform_base_url: None,
                    access_token_enc: b"placeholder".to_vec(),
                    org_id: DEFAULT_TENANT_ID.to_string(),
                    installed_by_ah_user_id: "installer".to_string(),
                    install_metadata: Some(json!({
                        "webhook_secret": url_secret,
                        "signing_secret": signing_secret,
                        "installation_id": 99,
                        "signature_scheme": "legacy",
                    })),
                    enterprise_id: None,
                })
                .await
                .expect("install");
        }
        let task_id = format!("task-{}", uuid::Uuid::new_v4());
        TaskStore::new(state.db.pool(), &TenantContext::default())
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "badge forge webhook".to_string(),
                workspace_path: None,
                created_by_user_id: Some(ALICE.to_string()),
            })
            .await
            .expect("alice's task");
        let store = DatabaseSessionStore::new(Arc::clone(&state.db));
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let addr = bound.local_addr();
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            state,
            addr,
            serve,
            store,
            task_id,
            http: reqwest::Client::new(),
        }
    }

    /// One of alice's sessions, with `events` in its durable log.
    async fn session(&self, events: impl FnOnce(&str) -> Vec<SessionEvent>) -> String {
        let template =
            self.store.create_session(&request()).await.expect("create").pop().expect("id");
        let mut session = self.store.get_session(&template).await.expect("get").expect("session");
        let session_id = uuid::Uuid::new_v4().to_string();
        session.session.id = session_id.clone();
        session.session.status = SessionStatus::Completed;
        self.store
            .insert_session(session, Some(self.task_id.clone()), None)
            .await
            .expect("insert session");
        for event in events(&session_id) {
            self.store.add_session_event(&session_id, event).await.expect("event");
        }
        session_id
    }

    /// Alice's rollup at `now`: materializes it and fills the ledger.
    async fn rollup(&self, now: u64) -> ah_analytics::UserBadgeRollup {
        user_badge_rollup(
            &self.state.db,
            &self.store,
            &BadgeOwner::for_user(DeploymentMode::SingleUser, ALICE),
            now,
        )
        .await
        .expect("rollup")
    }

    async fn github(
        &self,
        delivery: &str,
        event: &str,
        body: &[u8],
        signature: Option<&str>,
    ) -> u16 {
        let mut post = self
            .http
            .post(format!(
                "http://{}/api/v1/chat/github/webhook/{GITHUB_URL_SECRET}",
                self.addr
            ))
            .header(GITHUB_DELIVERY_HEADER, delivery)
            .header(GITHUB_EVENT_HEADER, event)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec());
        if let Some(signature) = signature {
            post = post.header(GITHUB_SIGNATURE_HEADER, signature);
        }
        post.send().await.expect("post").status().as_u16()
    }

    async fn github_signed(&self, delivery: &str, event: &str, envelope: &Value) -> u16 {
        let body = serde_json::to_vec(envelope).expect("json");
        let signature = github_signature(GITHUB_SIGNING_SECRET.as_bytes(), &body);
        self.github(delivery, event, &body, Some(&signature)).await
    }

    async fn gitlab(&self, delivery: &str, envelope: &Value, headers: &[(&str, String)]) -> u16 {
        let mut post = self
            .http
            .post(format!(
                "http://{}/api/v1/chat/gitlab/webhook/{GITLAB_URL_SECRET}",
                self.addr
            ))
            .header(GITLAB_DELIVERY_HEADER, delivery)
            .header("X-Gitlab-Event", "Merge Request Hook")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(envelope).expect("json"));
        for (name, value) in headers {
            post = post.header(*name, value);
        }
        post.send().await.expect("post").status().as_u16()
    }

    /// Every row of every badge relation, rendered for comparison, plus the
    /// recorded webhook deliveries.
    async fn snapshot(&self) -> Snapshot {
        let pool = self.state.db.pool();
        let mut tables = Vec::new();
        for (table, columns) in [
            (
                "badge_attributed_prs",
                "user_id, repo_fingerprint, forge_kind, pr_number, latest_head_sha, status, forge_verified, opened_at, merged_at",
            ),
            (
                "badge_attributed_commits",
                "user_id, repo_fingerprint, commit_sha, first_observed_at, lines_added",
            ),
            (
                "badge_user_rollups",
                "user_id, bucket_start, config_revision, rollup",
            ),
            ("user_telemetry_badge_configs", "user_id, revision"),
            ("org_telemetry_badge_settings", "org_id, badges_opt_out"),
        ] {
            let sql = format!(
                "SELECT {} AS row FROM {table} ORDER BY 1",
                columns
                    .split(", ")
                    .map(|column| format!("COALESCE(CAST({column} AS TEXT), 'NULL')"))
                    .collect::<Vec<_>>()
                    .join(" || '|' || ")
            );
            let rows: Vec<String> =
                sqlx::query_scalar(&sql).fetch_all(pool).await.expect("snapshot");
            tables.push((table, rows));
        }
        let deliveries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_webhook_deliveries")
            .fetch_one(pool)
            .await
            .expect("deliveries");
        Snapshot { tables, deliveries }
    }

    /// `(status, forge_verified, merged_at)` of alice's request `number`.
    async fn request_row(&self, forge: &str, number: i64) -> (String, i64, Option<i64>) {
        sqlx::query_as(
            "SELECT status, forge_verified, merged_at FROM badge_attributed_prs \
             WHERE user_id = ? AND forge_kind = ? AND pr_number = ?",
        )
        .bind(ALICE)
        .bind(forge)
        .bind(number)
        .fetch_one(self.state.db.pool())
        .await
        .expect("request row")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    tables: Vec<(&'static str, Vec<String>)>,
    deliveries: i64,
}

impl Snapshot {
    fn rows(&self, table: &str) -> usize {
        self.tables
            .iter()
            .find(|(name, _)| *name == table)
            .map_or(0, |(_, rows)| rows.len())
    }

    fn badge_tables(&self) -> &[(&'static str, Vec<String>)] {
        &self.tables
    }
}

fn unix_now() -> u64 {
    ah_badge_attribution::unix_now()
}

fn rfc3339(at: u64) -> String {
    chrono::DateTime::from_timestamp(i64::try_from(at).expect("time"), 0)
        .expect("time")
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A real-shaped GitHub `pull_request` delivery
/// (<https://docs.github.com/en/webhooks/webhook-events-and-payloads#pull_request>).
fn github_pull_request(
    action: &str,
    merged: bool,
    number: u64,
    head: &str,
    owner: &str,
    name: &str,
    merged_at: u64,
) -> Value {
    json!({
        "action": action,
        "number": number,
        "pull_request": {
            "number": number,
            "state": "closed",
            "title": "Top secret launch plan",
            "merged": merged,
            "merged_at": if merged { Value::String(rfc3339(merged_at)) } else { Value::Null },
            "merge_commit_sha": "f".repeat(40),
            "head": { "ref": "feature/hidden-branch", "sha": head },
            "base": { "ref": "main" },
        },
        "repository": {
            "id": 4242,
            "name": name,
            "full_name": format!("{owner}/{name}"),
            "owner": { "login": owner },
            "html_url": format!("https://github.com/{owner}/{name}"),
            "clone_url": format!("https://github.com/{owner}/{name}.git"),
            "ssh_url": format!("git@github.com:{owner}/{name}.git"),
            "git_url": format!("git://github.com/{owner}/{name}.git"),
        },
        "installation": { "id": 99 },
        "sender": { "login": "a-human" },
    })
}

/// A real-shaped GitLab `merge_request` delivery
/// (<https://docs.gitlab.com/user/project/integrations/webhook_events/#merge-request-events>).
fn gitlab_merge_request(action: &str, iid: u64, head: &str, path: &str) -> Value {
    json!({
        "object_kind": "merge_request",
        "event_type": "merge_request",
        "user": { "username": "a-human" },
        "project": {
            "id": 77,
            "name": "classified-tool",
            "path_with_namespace": path,
            "web_url": format!("https://gitlab.com/{path}"),
            "git_ssh_url": format!("git@gitlab.com:{path}.git"),
            "git_http_url": format!("https://gitlab.com/{path}.git"),
        },
        "object_attributes": {
            "iid": iid,
            "title": "Top secret launch plan",
            "source_branch": "feature/hidden-branch",
            "target_branch": "main",
            "state": if action == "merge" { "merged" } else { "opened" },
            "action": action,
            "last_commit": { "id": head },
        },
    })
}

fn assert_no_private_names(log: &TestLog, what: &str, text: &str) {
    for name in PRIVATE_NAMES {
        assert!(
            !text.contains(name),
            "{what} carries {name:?}; {}",
            log.hint()
        );
    }
}

// ── the milestone's verification test ──

#[tokio::test(flavor = "multi_thread")]
async fn test_forge_webhook_confirms_ah_attributed_pr_and_drops_external_prs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "test_forge_webhook_confirms_ah_attributed_pr");
    let h = Harness::start().await;
    let now = unix_now();
    let at = now - 3_600;

    // The session works in a checkout whose origin is the SSH spelling; the
    // forge's payload names the HTTPS one as well.
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:Acme-Private/Secret-Widgets.git",
    );
    let other_head = "e".repeat(40);
    h.session(|id| {
        let mut events = commit_events(id, &widgets, &commit(&head), at);
        // Request 42: opened by the session on the commit it made.
        events.push(pull_request_event(
            id,
            &opened(&widgets, BadgeForgeKind::Github, 42, &head),
            at,
        ));
        // Request 43: opened by the session, head not yet known.
        events.push(pull_request_event(
            id,
            &opened(&widgets, BadgeForgeKind::Github, 43, ""),
            at,
        ));
        events
    })
    .await;
    let before = h.rollup(now).await;
    let git = &before.window(BadgeWindow::Days7).git;
    assert_eq!(
        (git.pull_requests_opened, git.pull_requests_merged),
        (2, 0),
        "{}",
        log.hint()
    );
    let baseline = h.snapshot().await;
    log.line(format!("baseline: {baseline:#?}"));
    assert_eq!(baseline.rows("badge_attributed_prs"), 2);
    assert_eq!(
        baseline.rows("badge_user_rollups"),
        1,
        "the rollup is materialized"
    );

    // ── merge webhooks Agent Harbor never recorded: nothing changes ──
    let external = [
        // Another request of the same repository.
        github_pull_request(
            "closed",
            true,
            99,
            &other_head,
            "Acme-Private",
            "Secret-Widgets",
            now - 60,
        ),
        // A repository no session worked in.
        github_pull_request(
            "closed",
            true,
            42,
            &head,
            "someone-else",
            "elsewhere",
            now - 60,
        ),
        // Request 43, merged at a head no session of alice produced or saw.
        github_pull_request(
            "closed",
            true,
            43,
            &other_head,
            "Acme-Private",
            "Secret-Widgets",
            now - 60,
        ),
        // Request 42 closed without merging.
        github_pull_request(
            "closed",
            false,
            42,
            &head,
            "Acme-Private",
            "Secret-Widgets",
            now - 60,
        ),
    ];
    for (index, envelope) in external.iter().enumerate() {
        let status = h.github_signed(&format!("external-{index}"), "pull_request", envelope).await;
        assert_eq!(
            status,
            200,
            "a verified delivery is acknowledged; {}",
            log.hint()
        );
    }
    // A push (the spec's other event) does not reach the badge either.
    let push = json!({
        "ref": "refs/heads/main",
        "after": head,
        "repository": external[0]["repository"].clone(),
        "commits": [{ "id": head, "message": "Top secret launch plan" }],
    });
    assert_eq!(h.github_signed("external-push", "push", &push).await, 200);
    let after_external = h.snapshot().await;
    log.line(format!("after external: {after_external:#?}"));
    assert_eq!(
        after_external.badge_tables(),
        baseline.badge_tables(),
        "external merges insert, update and invalidate nothing; {}",
        log.hint()
    );
    for table in [
        "badge_attributed_prs",
        "badge_attributed_commits",
        "badge_user_rollups",
    ] {
        assert_eq!(
            after_external.rows(table),
            baseline.rows(table),
            "{table} row count"
        );
    }
    let unchanged = h.rollup(now).await;
    assert_eq!(
        unchanged.window(BadgeWindow::Days7).git,
        before.window(BadgeWindow::Days7).git
    );

    // ── the merge of request 42: confirmed ──
    let merged_at = now - 1_800;
    let merge = github_pull_request(
        "closed",
        true,
        42,
        &head,
        "Acme-Private",
        "Secret-Widgets",
        merged_at,
    );
    assert_eq!(
        h.github_signed("merge-42", "pull_request", &merge).await,
        200
    );
    let row = h.request_row("github", 42).await;
    assert_eq!(
        row,
        (
            "merged".to_string(),
            1,
            Some(i64::try_from(merged_at).expect("time"))
        ),
        "{}",
        log.hint()
    );
    assert_eq!(
        h.request_row("github", 43).await,
        ("opened".to_string(), 0, None)
    );
    let confirmed = h.snapshot().await;
    assert_eq!(
        confirmed.rows("badge_attributed_prs"),
        2,
        "nothing inserted"
    );
    assert_eq!(
        confirmed.rows("badge_user_rollups"),
        0,
        "alice's rollup is invalidated"
    );
    let after = h.rollup(now).await;
    let git = &after.window(BadgeWindow::Days7).git;
    assert_eq!(
        (git.pull_requests_opened, git.pull_requests_merged),
        (2, 1),
        "{}",
        log.hint()
    );

    // ── replay: the same delivery, and the same event redelivered ──
    let settled = h.snapshot().await;
    assert_eq!(
        h.github_signed("merge-42", "pull_request", &merge).await,
        200
    );
    assert_eq!(
        h.github_signed("merge-42-redelivered", "pull_request", &merge).await,
        200
    );
    let replayed = h.snapshot().await;
    assert_eq!(
        replayed.badge_tables(),
        settled.badge_tables(),
        "a repeat changes nothing; {}",
        log.hint()
    );

    // ── privacy: no repository name, URL or title stored or logged ──
    for (table, rows) in replayed.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

// ── more coverage ──

#[tokio::test(flavor = "multi_thread")]
async fn bad_or_missing_signatures_are_refused_before_any_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = TestLog::new(dir.path(), "bad_or_missing_signatures");
    let h = Harness::start().await;
    let now = unix_now();
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "https://github.com/acme-private/secret-widgets",
    );
    h.session(|id| {
        vec![pull_request_event(
            id,
            &opened(&widgets, BadgeForgeKind::Github, 5, &head),
            now - 600,
        )]
    })
    .await;
    h.rollup(now).await;
    let baseline = h.snapshot().await;
    let merge = github_pull_request(
        "closed",
        true,
        5,
        &head,
        "acme-private",
        "secret-widgets",
        now - 60,
    );
    let body = serde_json::to_vec(&merge).expect("json");
    let forged = github_signature(b"not-the-app-secret", &body);
    // A signature over another body: one changed byte.
    let mut tampered = body.clone();
    tampered.push(b' ');
    let stale = github_signature(GITHUB_SIGNING_SECRET.as_bytes(), &tampered);
    for (delivery, signature) in [
        ("forged", Some(forged.as_str())),
        ("stale", Some(stale.as_str())),
        ("garbage", Some("sha256=zz")),
        ("unversioned", Some("0123")),
        ("missing", None),
    ] {
        assert_eq!(
            h.github(delivery, "pull_request", &body, signature).await,
            401,
            "{delivery}"
        );
    }
    assert_eq!(
        h.snapshot().await,
        baseline,
        "a refused delivery writes no badge row and is not recorded as seen; {}",
        log.hint()
    );
    assert_eq!(
        h.request_row("github", 5).await,
        ("opened".to_string(), 0, None)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_merge_confirms_only_with_the_install_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "gitlab_merge_confirms_only_with_the_install_token",
    );
    let h = Harness::start().await;
    let now = unix_now();
    // The session's checkout uses the HTTPS remote; the payload's SSH and
    // HTTPS spellings both name the same project.
    let (tool, head) = repository(
        dir.path(),
        "tool",
        "https://gitlab.com/hush-group/sub/classified-tool.git",
    );
    h.session(|id| {
        let mut events = commit_events(id, &tool, &commit(&head), now - 600);
        events.push(pull_request_event(
            id,
            &opened(&tool, BadgeForgeKind::Gitlab, 9, ""),
            now - 600,
        ));
        events
    })
    .await;
    h.rollup(now).await;
    let baseline = h.snapshot().await;
    let merge = gitlab_merge_request("merge", 9, &head, "hush-group/sub/classified-tool");

    // A wrong token, a modern signature under another secret, and none.
    let body = serde_json::to_vec(&merge).expect("json");
    let wrong_modern = gitlab_signature(b"another-secret", &body, i64::try_from(now).expect("now"));
    for (delivery, headers) in [
        (
            "wrong-token",
            vec![(
                GITLAB_LEGACY_TOKEN_HEADER,
                "badge-gitlab-hook-tokeN".to_string(),
            )],
        ),
        (
            "short-token",
            vec![(GITLAB_LEGACY_TOKEN_HEADER, "badge".to_string())],
        ),
        (
            "wrong-modern",
            vec![(GITLAB_SIGNATURE_HEADER, wrong_modern)],
        ),
        ("no-token", vec![]),
    ] {
        assert_eq!(
            h.gitlab(delivery, &merge, &headers).await,
            401,
            "{delivery}; {}",
            log.hint()
        );
    }
    assert_eq!(
        h.snapshot().await,
        baseline,
        "refused deliveries write nothing"
    );

    // An opened (not merged) request event is not a merge.
    let token = vec![(
        GITLAB_LEGACY_TOKEN_HEADER,
        GITLAB_SIGNING_SECRET.to_string(),
    )];
    let open = gitlab_merge_request("open", 9, &head, "hush-group/sub/classified-tool");
    assert_eq!(h.gitlab("open-9", &open, &token).await, 200);
    assert_eq!(h.snapshot().await.badge_tables(), baseline.badge_tables());

    // The install's token confirms it (the head is a commit of alice's ledger).
    assert_eq!(h.gitlab("merge-9", &merge, &token).await, 200);
    let (status, verified, merged_at) = h.request_row("gitlab", 9).await;
    log.line(format!("gitlab row: {status} {verified} {merged_at:?}"));
    assert_eq!((status.as_str(), verified), ("merged", 1), "{}", log.hint());
    let merged_at = u64::try_from(merged_at.expect("merge time")).expect("time");
    assert!(
        merged_at >= now && merged_at <= unix_now(),
        "GitLab merges at receipt"
    );

    // A modern signature of the same event, redelivered: idempotent.
    let settled = h.snapshot().await;
    let modern = gitlab_signature(
        GITLAB_SIGNING_SECRET.as_bytes(),
        &body,
        i64::try_from(unix_now()).expect("now"),
    );
    assert_eq!(
        h.gitlab(
            "merge-9-modern",
            &merge,
            &[(GITLAB_SIGNATURE_HEADER, modern)]
        )
        .await,
        200
    );
    assert_eq!(h.snapshot().await.badge_tables(), settled.badge_tables());

    for (table, rows) in settled.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

#[tokio::test(flavor = "multi_thread")]
async fn require_forge_verified_commits_narrows_the_request_counters() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = TestLog::new(dir.path(), "require_forge_verified_commits");
    let h = Harness::start().await;
    let now = unix_now();
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:acme-private/secret-widgets.git",
    );
    let other = "c".repeat(40);
    h.session(|id| {
        vec![
            pull_request_event(
                id,
                &opened(&widgets, BadgeForgeKind::Github, 1, &head),
                now - 900,
            ),
            pull_request_event(
                id,
                &opened(&widgets, BadgeForgeKind::Github, 2, &other),
                now - 900,
            ),
            // Request 2 merged by the session itself (no forge confirmation).
            pull_request_event(
                id,
                &PullRequestAttribution {
                    state: BadgePullRequestState::Merged,
                    ..opened(&widgets, BadgeForgeKind::Github, 2, &other)
                },
                now - 800,
            ),
        ]
    })
    .await;
    let counters = |rollup: &ah_analytics::UserBadgeRollup| {
        let git = &rollup.window(BadgeWindow::Days7).git;
        (git.pull_requests_opened, git.pull_requests_merged)
    };
    assert_eq!(counters(&h.rollup(now).await), (2, 1));

    let strict = TelemetryBadgeConfig {
        require_forge_verified_commits: true,
        ..TelemetryBadgeConfig::default()
    };
    save_telemetry_badge_config(&h.state.db, ALICE, &strict)
        .await
        .expect("save strict");
    assert_eq!(
        counters(&h.rollup(now).await),
        (0, 0),
        "nothing is forge-confirmed yet"
    );

    // Merged before the rollup's 5-minute bucket starts, so the window
    // evaluated at the bucket start holds it.
    let merge = github_pull_request(
        "closed",
        true,
        1,
        &head,
        "acme-private",
        "secret-widgets",
        now - 700,
    );
    assert_eq!(
        h.github_signed("merge-1", "pull_request", &merge).await,
        200
    );
    assert_eq!(
        counters(&h.rollup(now).await),
        (1, 1),
        "only the confirmed request counts, opened and merged; {}",
        log.hint()
    );

    save_telemetry_badge_config(&h.state.db, ALICE, &TelemetryBadgeConfig::default())
        .await
        .expect("save default");
    assert_eq!(
        counters(&h.rollup(now).await),
        (2, 2),
        "both count again, request 1 now merged"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_deliveries_are_refused_before_the_handler() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = TestLog::new(dir.path(), "oversized_deliveries");
    let h = Harness::start().await;
    let now = unix_now();
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:acme-private/secret-widgets.git",
    );
    h.session(|id| {
        vec![pull_request_event(
            id,
            &opened(&widgets, BadgeForgeKind::Github, 3, &head),
            now - 600,
        )]
    })
    .await;
    h.rollup(now).await;
    let baseline = h.snapshot().await;
    let mut merge = github_pull_request(
        "closed",
        true,
        3,
        &head,
        "acme-private",
        "secret-widgets",
        now - 60,
    );
    merge["pull_request"]["body"] =
        json!("x".repeat(ah_rest_server::handlers::chat_webhook::CHAT_WEBHOOK_BODY_LIMIT_BYTES));
    let status = h.github_signed("oversized", "pull_request", &merge).await;
    assert_eq!(status, 413, "{}", log.hint());
    assert_eq!(
        h.snapshot().await,
        baseline,
        "nothing written, nothing recorded"
    );
}
