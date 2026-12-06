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
//! The ingest-time ledger (§2 "Ledger timing", the follow-up of
//! `issues/2026-11-14-badge-forge-merge-confirmations-miss-requests-the-ledger-has-not-replayed-yet.org`)
//! is driven through the real recording routes: the same events encoded as
//! the AHR agent-event frames a daemon uploads, posted to
//! `POST /api/v1/sessions/{id}/recording/append` and `/finalize` of a server
//! with a recordings directory, with no rollup computed before the merge.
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
use ah_domain_types::telemetry_badge::{
    BadgePullRequestAction, BadgePullRequestObservation, BadgeWindow, TelemetryBadgeConfig,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, CreateTaskParams, DEFAULT_TENANT_ID, TaskId, TaskStore,
    TenantContext,
};
use ah_process_output::ReliableOutput;
use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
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
    BadgeOwner, save_org_badge_opt_out, save_telemetry_badge_config, user_badge_rollup,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

const ALICE: &str = "user-alice";
const BOB: &str = "user-bob";
/// The last segment of the GitHub App's webhook URL, fixed at App
/// registration; the server does not read it.
const GITHUB_URL_SECRET: &str = "wh-route-badge-github";
/// The GitHub App's webhook secret (`ServerConfig::github_webhook_secret`).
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
    /// The GitLab install's id: the first segment of its hook URL.
    gitlab_install_id: i64,
    addr: std::net::SocketAddr,
    serve: tokio::task::JoinHandle<()>,
    store: DatabaseSessionStore,
    task_id: String,
    http: reqwest::Client,
    /// Where the recording routes write `events.ahr`.
    _recordings: tempfile::TempDir,
}

impl Harness {
    async fn start() -> Self {
        captured_logs();
        let recordings = tempfile::tempdir().expect("recordings dir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: ":memory:".to_string(),
            recordings_dir: Some(recordings.path().to_path_buf()),
            // The GitHub App's webhook secret: every GitHub delivery is
            // verified with it before anything else is read.
            github_webhook_secret: Some(GITHUB_SIGNING_SECRET.to_string()),
            ..ServerConfig::default()
        };
        let state = DefaultServerDependencies::new(config.clone())
            .await
            .expect("dependencies")
            .into_state();
        // The installs as the install flows write them: GitHub's names its
        // forge installation (no per-install secret); GitLab's carries the
        // hook URL's routing secret and the hook's token.
        let mut gitlab_install_id = 0;
        for (network, metadata) in [
            ("github", json!({ "installation_id": 99 })),
            (
                "gitlab",
                json!({
                    "webhook_secret": GITLAB_URL_SECRET,
                    "signing_secret": GITLAB_SIGNING_SECRET,
                    "signature_scheme": "legacy",
                }),
            ),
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
            let install = state
                .chat_org_installs
                .create(CreateOrgInstallParams {
                    channel_id: channel.record.id.clone(),
                    channel_type: network.to_string(),
                    platform_org_id: "installing-org".to_string(),
                    platform_base_url: None,
                    access_token_enc: b"placeholder".to_vec(),
                    org_id: DEFAULT_TENANT_ID.to_string(),
                    installed_by_ah_user_id: "installer".to_string(),
                    install_metadata: Some(metadata),
                    enterprise_id: None,
                })
                .await
                .expect("install");
            if network == "gitlab" {
                gitlab_install_id = install.id;
            }
        }
        let task_id = task_of(&state, ALICE).await;
        let store = DatabaseSessionStore::new(Arc::clone(&state.db));
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let addr = bound.local_addr();
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            state,
            gitlab_install_id,
            addr,
            serve,
            store,
            task_id,
            http: reqwest::Client::new(),
            _recordings: recordings,
        }
    }

    /// One of alice's sessions, with `events` in its durable log.
    async fn session(&self, events: impl FnOnce(&str) -> Vec<SessionEvent>) -> String {
        let session_id = self.session_of(&self.task_id).await;
        for event in events(&session_id) {
            self.store.add_session_event(&session_id, event).await.expect("event");
        }
        session_id
    }

    /// A completed session of `task_id`, with nothing in its durable log: its
    /// events reach the server only as uploaded recording frames.
    async fn session_of(&self, task_id: &str) -> String {
        let template =
            self.store.create_session(&request()).await.expect("create").pop().expect("id");
        let mut session = self.store.get_session(&template).await.expect("get").expect("session");
        let session_id = uuid::Uuid::new_v4().to_string();
        session.session.id = session_id.clone();
        session.session.status = SessionStatus::Completed;
        self.store
            .insert_session(session, Some(task_id.to_string()), None)
            .await
            .expect("insert session");
        session_id
    }

    /// Upload `events` as the AHR agent-event frames `first_seq..` of
    /// `session_id`'s recording, as a daemon's uploader does
    /// (`POST /api/v1/sessions/{id}/recording/append`). Returns the status.
    async fn append(&self, session_id: &str, first_seq: u32, events: &[SessionEvent]) -> u16 {
        let mut body = Vec::new();
        for (offset, event) in events.iter().enumerate() {
            let seq = first_seq + u32::try_from(offset).expect("seq");
            let record = Record::AgentEvent(RecAgentEvent::new(
                1_000_000 + u64::from(seq),
                seq,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event json"),
            ));
            let mut frame = Vec::new();
            record.write_to(&mut frame).expect("frame");
            body.extend_from_slice(&u32::try_from(frame.len()).expect("len").to_le_bytes());
            body.extend_from_slice(&frame);
        }
        let last = first_seq + u32::try_from(events.len()).expect("count") - 1;
        self.http
            .post(format!(
                "http://{}/api/v1/sessions/{session_id}/recording/append",
                self.addr
            ))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/vnd.ah.ahr-frames",
            )
            .header("X-AH-Last-Event-Seq", last.to_string())
            .header("X-AH-Frame-Count", events.len().to_string())
            .body(body)
            .send()
            .await
            .expect("append")
            .status()
            .as_u16()
    }

    /// Finalize `session_id`'s recording at `final_seq`. Returns the status.
    async fn finalize(&self, session_id: &str, final_seq: u64) -> u16 {
        self.http
            .post(format!(
                "http://{}/api/v1/sessions/{session_id}/recording/finalize",
                self.addr
            ))
            .json(&json!({ "final_event_seq": final_seq }))
            .send()
            .await
            .expect("finalize")
            .status()
            .as_u16()
    }

    /// Alice's rollup at `now`: materializes it and fills the ledger.
    async fn rollup(&self, now: u64) -> ah_analytics::UserBadgeRollup {
        self.rollup_of(ALICE, now).await
    }

    /// `user`'s rollup at `now`.
    async fn rollup_of(&self, user: &str, now: u64) -> ah_analytics::UserBadgeRollup {
        user_badge_rollup(
            &self.state.db,
            &self.store,
            &BadgeOwner::for_user(DeploymentMode::SingleUser, user),
            now,
        )
        .await
        .expect("rollup")
    }

    /// `(patch_id_sha256, message_digest_sha256)` of `user`'s commit rows,
    /// fewest added lines first.
    async fn commit_digests(&self, user: &str) -> Vec<(Option<String>, Option<String>)> {
        sqlx::query_as(
            "SELECT patch_id_sha256, message_digest_sha256 FROM badge_attributed_commits \
             WHERE user_id = ? ORDER BY lines_added",
        )
        .bind(user)
        .fetch_all(self.state.db.pool())
        .await
        .expect("commit digests")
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

    /// A GitLab delivery to the install's hook URL as the server registers it
    /// (`/api/v1/chat/gitlab/webhook/{install_id}/{secret}`).
    async fn gitlab(&self, delivery: &str, envelope: &Value, headers: &[(&str, String)]) -> u16 {
        let path = format!("{}/{GITLAB_URL_SECRET}", self.gitlab_install_id);
        self.gitlab_at(&path, delivery, envelope, headers).await
    }

    /// A GitLab delivery to `/api/v1/chat/gitlab/webhook/{path}`.
    async fn gitlab_at(
        &self,
        path: &str,
        delivery: &str,
        envelope: &Value,
        headers: &[(&str, String)],
    ) -> u16 {
        let mut post = self
            .http
            .post(format!(
                "http://{}/api/v1/chat/gitlab/webhook/{path}",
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
                "badge_commit_org_observations",
                "user_id, repo_fingerprint, commit_sha, org_id, first_observed_at, lines_added",
            ),
            (
                "badge_pr_org_observations",
                "user_id, repo_fingerprint, forge_kind, pr_number, org_id, first_observed_at",
            ),
            ("badge_owner_orgs", "user_id, org_id, first_recorded_at"),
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

/// A task created by `user`, in the default organization.
async fn task_of(state: &AppState, user: &str) -> String {
    let task_id = format!("task-{}", uuid::Uuid::new_v4());
    TaskStore::new(state.db.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "badge forge webhook".to_string(),
            workspace_path: None,
            created_by_user_id: Some(user.to_string()),
        })
        .await
        .expect("task");
    task_id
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
        // Every GitHub App delivery names its installation.
        "installation": { "id": 99 },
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
    // The App signature is checked before anything else is read: a forged
    // delivery naming an installation no install carries, or with no delivery
    // id at all, is still a 401 (not the 404 of an unresolved install, nor the
    // 400 of a missing delivery id).
    let mut stranger = merge.clone();
    stranger["installation"]["id"] = json!(31_337);
    let stranger = serde_json::to_vec(&stranger).expect("json");
    let forged_stranger = github_signature(b"not-the-app-secret", &stranger);
    assert_eq!(
        h.github(
            "forged-stranger",
            "pull_request",
            &stranger,
            Some(&forged_stranger)
        )
        .await,
        401,
        "a bad signature is refused before the installation is looked up"
    );
    let no_delivery_id = h
        .http
        .post(format!(
            "http://{}/api/v1/chat/github/webhook/{GITHUB_URL_SECRET}",
            h.addr
        ))
        .header(GITHUB_EVENT_HEADER, "pull_request")
        .header(GITHUB_SIGNATURE_HEADER, forged.as_str())
        .body(body.clone())
        .send()
        .await
        .expect("post")
        .status()
        .as_u16();
    assert_eq!(
        no_delivery_id, 401,
        "the signature is checked before the delivery id"
    );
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

/// How a delivery finds its install before any organization is known
/// (operator decision 2026-11-18; `specs/External-Conversation-Routing.md`,
/// "Webhook receivers"), on a single-database deployment:
///
/// * GitHub: every installation's deliveries arrive on the App's one URL, so
///   an App-signed merge resolves by its `installation.id`. One naming an
///   installation no install carries, or none, resolves no install (404) and
///   changes nothing. When a second organization's install links the same
///   forge installation, the delivery is processed once per install and the
///   rows decide (operator decision 2026-11-18, "apply in each, rows
///   decide"): the merge of request 5 confirms alice's row and leaves bob's
///   request 5 (in the other organization, at a head his sessions never saw)
///   untouched; the merge of request 6, which both saw, confirms both. Each
///   install records its own delivery key, and a redelivery under the same id
///   changes nothing.
/// * GitLab: the server registers each hook at `{install_id}/{secret}`, and
///   both must match: a wrong secret, another install's id (the GitHub one),
///   an unknown id or a non-numeric one is a 404 that writes nothing. The
///   former one-segment URL `/api/v1/chat/gitlab/webhook/{secret}` is refused
///   (404, nothing written) even with the install's valid routing secret and
///   token: it is served on no deployment, a single-database one included
///   (operator decision 2026-11-18).
#[tokio::test(flavor = "multi_thread")]
async fn forge_deliveries_resolve_their_install_by_signed_installation_or_hook_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = TestLog::new(dir.path(), "forge_deliveries_resolve_their_install");
    let h = Harness::start().await;
    let now = unix_now();
    let (widgets, github_head) = repository(
        dir.path(),
        "widgets",
        "https://github.com/acme-private/secret-widgets",
    );
    let (tool, gitlab_head) = repository(
        dir.path(),
        "tool",
        "https://gitlab.com/hush-group/sub/classified-tool.git",
    );
    h.session(|id| {
        let mut events = vec![pull_request_event(
            id,
            &opened(&widgets, BadgeForgeKind::Github, 5, &github_head),
            now - 600,
        )];
        events.extend(commit_events(id, &tool, &commit(&gitlab_head), now - 600));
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

    // ── GitHub: unresolved installations ──
    let merge = github_pull_request(
        "closed",
        true,
        5,
        &github_head,
        "acme-private",
        "secret-widgets",
        now - 60,
    );
    let mut stranger = merge.clone();
    stranger["installation"]["id"] = json!(31_337);
    let mut anonymous = merge.clone();
    anonymous.as_object_mut().expect("object").remove("installation");
    assert_eq!(
        h.github_signed("stranger", "pull_request", &stranger).await,
        404
    );
    assert_eq!(
        h.github_signed("anonymous", "pull_request", &anonymous).await,
        404
    );

    // A second organization links the same forge installation.
    let channel = h
        .state
        .channel_store
        .create(
            &TenantContext::default(),
            &CreateChannelParams {
                channel_type: "github".to_string(),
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
    h.state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "github".to_string(),
            platform_org_id: "installing-org".to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: "another-organization".to_string(),
            installed_by_ah_user_id: "someone-else".to_string(),
            install_metadata: Some(json!({ "installation_id": 99 })),
            enterprise_id: None,
        })
        .await
        .expect("second organization's install");

    // ── GitLab: the hook URL's id and secret must both match ──
    let github_install_id: i64 = sqlx::query_scalar(
        "SELECT id FROM chat_org_installs WHERE channel_type = 'github' AND org_id = ?",
    )
    .bind(DEFAULT_TENANT_ID)
    .fetch_one(h.state.db.pool())
    .await
    .expect("GitHub install id");
    let gitlab_merge =
        gitlab_merge_request("merge", 9, &gitlab_head, "hush-group/sub/classified-tool");
    let token = vec![(
        GITLAB_LEGACY_TOKEN_HEADER,
        GITLAB_SIGNING_SECRET.to_string(),
    )];
    let id = h.gitlab_install_id;
    for (label, path) in [
        ("wrong secret", format!("{id}/wh-route-badge-gitlaB")),
        ("unknown id", format!("{}/{GITLAB_URL_SECRET}", id + 1_000)),
        (
            "another network's install",
            format!("{github_install_id}/{GITLAB_URL_SECRET}"),
        ),
        ("non-numeric id", format!("x{id}/{GITLAB_URL_SECRET}")),
        ("former one-segment URL", GITLAB_URL_SECRET.to_string()),
    ] {
        assert_eq!(
            h.gitlab_at(&path, label, &gitlab_merge, &token).await,
            404,
            "{label}; {}",
            log.hint()
        );
    }
    assert_eq!(
        h.snapshot().await,
        baseline,
        "an unresolved delivery writes no badge row and is not recorded as seen; {}",
        log.hint()
    );

    // ── resolved deliveries confirm, once per linked install ──
    // Bob, in the second organization, holds request 5 at a head his sessions
    // never saw, and request 6 at the head both his and alice's sessions saw.
    let fingerprint: String = sqlx::query_scalar(
        "SELECT repo_fingerprint FROM badge_attributed_prs \
         WHERE user_id = ? AND forge_kind = 'github' AND pr_number = 5",
    )
    .bind(ALICE)
    .fetch_one(h.state.db.pool())
    .await
    .expect("alice's request fingerprint");
    for (user, org, number, head) in [
        (BOB, "another-organization", 5, "9".repeat(40)),
        (BOB, "another-organization", 6, github_head.clone()),
        (ALICE, DEFAULT_TENANT_ID, 6, github_head.clone()),
    ] {
        BadgeLedgerStore::new(h.state.db.pool())
            .record_pull_request(
                &BadgeObserver {
                    user_id: user,
                    org_id: org,
                },
                &BadgePullRequestObservation {
                    session_id: format!("s-{user}-{number}"),
                    repo_fingerprint: fingerprint.clone(),
                    forge_kind: "github".into(),
                    pr_number: number,
                    head_sha: Some(head),
                    action: BadgePullRequestAction::Opened,
                    observed_at: now - 300,
                },
            )
            .await
            .expect("record a request");
    }
    let pool = h.state.db.pool().clone();
    let rows = |number: i64| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, String, i64)>(
                "SELECT user_id, status, forge_verified FROM badge_attributed_prs \
                 WHERE forge_kind = 'github' AND pr_number = ? ORDER BY user_id",
            )
            .bind(number)
            .fetch_all(&pool)
            .await
            .expect("request rows")
        }
    };
    assert_eq!(
        h.github_signed("resolved", "pull_request", &merge).await,
        200
    );
    assert_eq!(
        rows(5).await,
        vec![
            (ALICE.to_string(), "merged".to_string(), 1),
            (BOB.to_string(), "opened".to_string(), 0),
        ],
        "only the rows whose users' sessions saw the merged head; {}",
        log.hint()
    );
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT delivery_id FROM chat_webhook_deliveries WHERE channel_type = 'github' \
         ORDER BY install_id",
    )
    .fetch_all(h.state.db.pool())
    .await
    .expect("delivery keys");
    assert_eq!(
        keys.len(),
        2,
        "one delivery key per linked install: {keys:?}"
    );
    assert!(
        keys.iter().all(|key| key.starts_with("resolved/install/")),
        "{keys:?}"
    );
    let mut request_6 = merge.clone();
    request_6["number"] = json!(6);
    request_6["pull_request"]["number"] = json!(6);
    assert_eq!(
        h.github_signed("request-6", "pull_request", &request_6).await,
        200
    );
    assert_eq!(
        rows(6).await,
        vec![
            (ALICE.to_string(), "merged".to_string(), 1),
            (BOB.to_string(), "merged".to_string(), 1),
        ],
        "both organizations' rows saw the merged head; {}",
        log.hint()
    );
    let confirmed = h.snapshot().await;
    assert_eq!(
        h.github_signed("request-6", "pull_request", &request_6).await,
        200,
        "a redelivery"
    );
    assert_eq!(
        h.snapshot().await,
        confirmed,
        "a redelivery changes no row and records no new delivery; {}",
        log.hint()
    );
    assert_eq!(
        h.gitlab("install-url", &gitlab_merge, &token).await,
        200,
        "the install's {{install_id}}/{{secret}} URL resolves"
    );
    let (status, verified, _) = h.request_row("gitlab", 9).await;
    assert_eq!((status.as_str(), verified), ("merged", 1), "{}", log.hint());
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

// ── the ledger written at recording ingest (§2 "Ledger timing") ──

/// The scenario of the 2026-11-14 issue: the session's frames reach the
/// server through the recording route, the forge's merge arrives next, and
/// no badge rollup was ever computed in between. The ingest wrote the
/// request's row, so the merge confirms it; a merge delivered before any
/// frame named its request is not kept.
#[tokio::test(flavor = "multi_thread")]
async fn forge_merge_after_uploaded_frames_confirms_before_any_rollup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "forge_merge_after_uploaded_frames");
    let h = Harness::start().await;
    let now = unix_now();
    let at = now - 3_600;
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:Acme-Private/Secret-Widgets.git",
    );
    let session = h.session_of(&h.task_id).await;

    // Request 43 merges before any frame of the session names it.
    let early = github_pull_request(
        "closed",
        true,
        43,
        &head,
        "Acme-Private",
        "Secret-Widgets",
        now - 3_000,
    );
    assert_eq!(
        h.github_signed("early-43", "pull_request", &early).await,
        200
    );
    assert_eq!(
        h.snapshot().await.rows("badge_attributed_prs"),
        0,
        "a merge no frame named matches nothing and is not kept"
    );

    let mut events = commit_events(&session, &widgets, &commit(&head), at);
    events.push(pull_request_event(
        &session,
        &opened(&widgets, BadgeForgeKind::Github, 42, &head),
        at,
    ));
    events.push(pull_request_event(
        &session,
        &opened(&widgets, BadgeForgeKind::Github, 43, ""),
        at,
    ));
    let status = h.append(&session, 1, &events).await;
    assert_eq!(status, 200, "{}", log.hint());
    let ingested = h.snapshot().await;
    log.line(format!("after the append: {ingested:#?}"));
    assert_eq!(
        (
            ingested.rows("badge_attributed_commits"),
            ingested.rows("badge_attributed_prs"),
            ingested.rows("badge_user_rollups"),
        ),
        (1, 2, 0),
        "the append wrote alice's ledger, and nothing computed a rollup; {}",
        log.hint()
    );
    assert_eq!(
        h.request_row("github", 42).await,
        ("opened".to_string(), 0, None)
    );

    // The merge of request 42, before any rollup or badge read.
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
    assert_eq!(
        h.request_row("github", 42).await,
        (
            "merged".to_string(),
            1,
            Some(i64::try_from(merged_at).expect("time"))
        ),
        "the merge confirms the row the ingest wrote; {}",
        log.hint()
    );
    assert_eq!(
        h.request_row("github", 43).await,
        ("opened".to_string(), 0, None),
        "the early merge of 43 was not kept for later"
    );
    assert_eq!(h.snapshot().await.rows("badge_user_rollups"), 0);

    // With `require_forge_verified_commits`, the confirmed request counts.
    let strict = TelemetryBadgeConfig {
        require_forge_verified_commits: true,
        ..TelemetryBadgeConfig::default()
    };
    save_telemetry_badge_config(&h.state.db, ALICE, &strict)
        .await
        .expect("save strict");
    let rollup = h.rollup(now).await;
    let git = &rollup.window(BadgeWindow::Days7).git;
    assert_eq!(
        (
            git.commits,
            git.pull_requests_opened,
            git.pull_requests_merged
        ),
        (1, 1, 1),
        "{}",
        log.hint()
    );

    for (table, rows) in h.snapshot().await.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

/// Re-ingesting a session's frames changes no ledger row: a retransmitted
/// batch, the whole recording replayed at `/finalize` (which also joins a
/// commit to the patch id and message digest a batch boundary separated
/// from it) and a repeated finalize. The rollup the ingest-time ledger gives
/// equals the one the materialization-time replay of the same events gives.
#[tokio::test(flavor = "multi_thread")]
async fn reingested_frames_change_no_row_and_count_as_the_materialization_does() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "reingested_frames");
    let h = Harness::start().await;
    let now = unix_now();
    let at = now - 7_200;
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "https://github.com/acme-private/secret-widgets",
    );
    let digest = "a".repeat(64);
    let first = CommitStats {
        message_digest_sha256: Some(digest.clone()),
        ..commit(&head)
    };
    let second = CommitStats {
        sha: "b".repeat(40),
        lines_added: 10,
        patch_id_sha256: Some("e".repeat(64)),
        ..commit(&head)
    };
    let events_of = |session: &str| {
        let mut events = commit_events(session, &widgets, &first, at);
        events.extend(commit_events(session, &widgets, &second, at + 60));
        events.push(pull_request_event(
            session,
            &opened(&widgets, BadgeForgeKind::Github, 7, &head),
            at + 120,
        ));
        events.push(pull_request_event(
            session,
            &PullRequestAttribution {
                state: BadgePullRequestState::Merged,
                ..opened(&widgets, BadgeForgeKind::Github, 7, &head)
            },
            at + 180,
        ));
        events
    };

    // Alice's session, uploaded in two batches: the first commit's event in
    // the first, its patch id and digest events in the second.
    let session = h.session_of(&h.task_id).await;
    let events = events_of(&session);
    let (batch_one, batch_two) = events.split_at(1);
    let second_seq = 2;
    let last_seq = u64::try_from(events.len()).expect("count");
    assert_eq!(h.append(&session, 1, batch_one).await, 200);
    assert_eq!(h.append(&session, second_seq, batch_two).await, 200);
    let appended = h.snapshot().await;
    log.line(format!("appended: {appended:#?}"));
    assert_eq!(
        (
            appended.rows("badge_attributed_commits"),
            appended.rows("badge_attributed_prs")
        ),
        (2, 1),
        "{}",
        log.hint()
    );
    assert_eq!(
        h.commit_digests(ALICE).await,
        vec![(None, None), (Some("e".repeat(64)), None)],
        "the batch boundary separated the first commit from its patch id and digest"
    );

    // Retransmitted batches: dropped by the high-water-mark, ledger unchanged.
    assert_eq!(h.append(&session, 1, batch_one).await, 200);
    assert_eq!(h.append(&session, second_seq, batch_two).await, 200);
    assert_eq!(
        h.snapshot().await,
        appended,
        "a retransmission changes no row; {}",
        log.hint()
    );

    // The finalize replays the whole recording: the first commit gains its
    // patch id and digest, nothing else changes.
    assert_eq!(h.finalize(&session, last_seq).await, 200, "{}", log.hint());
    assert_eq!(
        h.commit_digests(ALICE).await,
        vec![
            (Some("d".repeat(64)), Some(digest.clone())),
            (Some("e".repeat(64)), None)
        ],
        "{}",
        log.hint()
    );
    let finalized = h.snapshot().await;
    assert_eq!(finalized.rows("badge_attributed_commits"), 2);
    assert_eq!(finalized.rows("badge_attributed_prs"), 1);
    assert_eq!(h.finalize(&session, last_seq).await, 200, "a repeat");
    assert_eq!(
        h.snapshot().await,
        finalized,
        "a repeated finalize changes nothing"
    );

    // Bob's session holds the same events in its durable log only: his
    // ledger is written by the materialization-time replay.
    let bob_task = task_of(&h.state, BOB).await;
    let bob_session = h.session_of(&bob_task).await;
    for event in events_of(&bob_session) {
        h.store.add_session_event(&bob_session, event).await.expect("event");
    }
    let bob_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM badge_attributed_commits WHERE user_id = ?")
            .bind(BOB)
            .fetch_one(h.state.db.pool())
            .await
            .expect("bob's rows");
    assert_eq!(bob_rows, 0, "nothing ingested bob's events yet");

    let alice = h.rollup_of(ALICE, now).await;
    let bob = h.rollup_of(BOB, now).await;
    for window in BadgeWindow::ALL {
        assert_eq!(
            alice.window(window).git,
            bob.window(window).git,
            "{window:?}: the ingest-time ledger counts as the materialization does; {}",
            log.hint()
        );
    }
    let git = &alice.window(BadgeWindow::Days7).git;
    assert_eq!(
        (
            git.commits,
            git.lines_added,
            git.pull_requests_opened,
            git.pull_requests_merged
        ),
        (2, 14, 1, 1),
        "{}",
        log.hint()
    );
    // The materialization of alice's badge replayed nothing new.
    let materialized = h.snapshot().await;
    for table in ["badge_attributed_commits", "badge_attributed_prs"] {
        let alices = |snapshot: &Snapshot| -> Vec<String> {
            snapshot
                .badge_tables()
                .iter()
                .find(|(name, _)| *name == table)
                .map(|(_, rows)| {
                    rows.iter().filter(|row| row.starts_with(ALICE)).cloned().collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(alices(&materialized), alices(&finalized), "{table}");
    }

    for (table, rows) in materialized.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

/// A session of an organization its owner hid is recorded at ingest under
/// that organization (§2 "Ledger timing", § "Badge Scope Across
/// Organizations"): its uploaded frames are not in the stored session events
/// the materialization replays, so the ingest is their only way into the
/// ledger. The rollup leaves its rows out while the organization is hidden
/// and counts them once the owner shows it again.
/// `opted_out_organization_sessions_are_recorded_and_count_once_opted_back_in`
/// covers an organization that opted out.
#[tokio::test(flavor = "multi_thread")]
async fn hidden_organization_sessions_are_recorded_and_count_once_shown_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "hidden_organization_sessions");
    let h = Harness::start().await;
    let now = unix_now();
    let at = now - 3_600;
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:Acme-Private/Secret-Widgets.git",
    );
    let counted = |rollup: &ah_analytics::UserBadgeRollup| {
        let git = &rollup.window(BadgeWindow::Days7).git;
        (git.commits, git.pull_requests_opened)
    };

    // Alice hides the organization her sessions run in, then a session's
    // frames arrive.
    let hidden = TelemetryBadgeConfig {
        hidden_org_ids: vec![DEFAULT_TENANT_ID.to_string()],
        ..TelemetryBadgeConfig::default()
    };
    save_telemetry_badge_config(&h.state.db, ALICE, &hidden).await.expect("hide");
    let session = h.session_of(&h.task_id).await;
    let mut events = commit_events(&session, &widgets, &commit(&head), at);
    events.push(pull_request_event(
        &session,
        &opened(&widgets, BadgeForgeKind::Github, 42, &head),
        at,
    ));
    assert_eq!(h.append(&session, 1, &events).await, 200, "{}", log.hint());
    let ingested = h.snapshot().await;
    log.line(format!("hidden ingest: {ingested:#?}"));
    assert_eq!(
        (
            ingested.rows("badge_attributed_commits"),
            ingested.rows("badge_attributed_prs"),
        ),
        (1, 1),
        "recorded under the hidden organization; {}",
        log.hint()
    );
    let orgs: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT org_id FROM badge_attributed_commits WHERE user_id = ? \
         UNION ALL SELECT org_id FROM badge_attributed_prs WHERE user_id = ?",
    )
    .bind(ALICE)
    .bind(ALICE)
    .fetch_all(h.state.db.pool())
    .await
    .expect("row organizations");
    assert_eq!(orgs, vec![Some(DEFAULT_TENANT_ID.to_string()); 2]);
    assert_eq!(
        counted(&h.rollup(now).await),
        (0, 0),
        "hidden: not counted; {}",
        log.hint()
    );

    // Shown again: the rows recorded while it was hidden count.
    save_telemetry_badge_config(&h.state.db, ALICE, &TelemetryBadgeConfig::default())
        .await
        .expect("show");
    assert_eq!(
        counted(&h.rollup(now).await),
        (1, 1),
        "shown again: counted; {}",
        log.hint()
    );

    for (table, rows) in h.snapshot().await.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

/// A session of an organization that opted out of badges is recorded at
/// ingest under that organization, as a hidden one's is (§2 "Ledger timing",
/// § "Badge Scope Across Organizations" item 1, operator decision of
/// 2026-11-17): its uploaded frames are not in the stored session events the
/// materialization replays, so the ingest is their only way into the ledger.
/// No badge counts its rows while the organization stays opted out, and they
/// count once it opts back in. Before that decision the ingest recorded
/// nothing of such a session, so opting back in gave back nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn opted_out_organization_sessions_are_recorded_and_count_once_opted_back_in() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "opted_out_organization_sessions");
    let h = Harness::start().await;
    let now = unix_now();
    let at = now - 3_600;
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:Acme-Private/Secret-Widgets.git",
    );
    let counted = |rollup: &ah_analytics::UserBadgeRollup| {
        let git = &rollup.window(BadgeWindow::Days7).git;
        (git.commits, git.pull_requests_opened)
    };

    // The organization alice's sessions run in opts out, then a session's
    // frames arrive and its recording is finalized.
    save_org_badge_opt_out(&h.state.db, DEFAULT_TENANT_ID, true)
        .await
        .expect("opt out");
    let session = h.session_of(&h.task_id).await;
    let mut events = commit_events(&session, &widgets, &commit(&head), at);
    events.push(pull_request_event(
        &session,
        &opened(&widgets, BadgeForgeKind::Github, 42, &head),
        at,
    ));
    assert_eq!(h.append(&session, 1, &events).await, 200, "{}", log.hint());
    let last_seq = u64::try_from(events.len()).expect("count");
    assert_eq!(h.finalize(&session, last_seq).await, 200, "{}", log.hint());
    let ingested = h.snapshot().await;
    log.line(format!("opted-out ingest: {ingested:#?}"));
    assert_eq!(
        (
            ingested.rows("badge_attributed_commits"),
            ingested.rows("badge_attributed_prs"),
        ),
        (1, 1),
        "recorded under the opted-out organization; {}",
        log.hint()
    );
    let orgs: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT org_id FROM badge_attributed_commits WHERE user_id = ? \
         UNION ALL SELECT org_id FROM badge_attributed_prs WHERE user_id = ?",
    )
    .bind(ALICE)
    .bind(ALICE)
    .fetch_all(h.state.db.pool())
    .await
    .expect("row organizations");
    assert_eq!(orgs, vec![Some(DEFAULT_TENANT_ID.to_string()); 2]);
    assert_eq!(
        counted(&h.rollup(now).await),
        (0, 0),
        "opted out: not counted; {}",
        log.hint()
    );

    // Opted back in: the opt-in drops the materialized rollup, and the rows
    // recorded while the organization was opted out count.
    save_org_badge_opt_out(&h.state.db, DEFAULT_TENANT_ID, false)
        .await
        .expect("opt in");
    assert_eq!(
        counted(&h.rollup(now).await),
        (1, 1),
        "opted back in: counted; {}",
        log.hint()
    );

    for (table, rows) in h.snapshot().await.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

// ── merges observed in Git (git primary, webhooks optional) ──

/// A clone of the bare repository `bare`, which stands for the forge's
/// `owner/name` on GitHub, whose `origin` has the forge URL
/// (`https://github.com/{owner}/{name}`), rewritten to `bare` by the clone's
/// own `url.<bare>.insteadOf` for its fetches and pushes. The badge code
/// reads `remote.origin.url` without that rewriting and never fetches, so the
/// fingerprint is the forge repository's and nothing leaves the machine.
fn clone_of_forge(root: &Path, bare: &Path, owner: &str, name: &str, clone_name: &str) -> PathBuf {
    let url = format!("https://github.com/{owner}/{name}");
    let clone = root.join(clone_name);
    git(
        root,
        &[
            "clone",
            "-q",
            bare.to_str().expect("utf8"),
            clone.to_str().expect("utf8"),
        ],
    );
    git(&clone, &["remote", "set-url", "origin", &url]);
    let key = format!("url.{}.insteadOf", bare.display());
    git(&clone, &["config", "--add", &key, &url]);
    clone
}

/// Commit `contents` to `file` in `repo`; returns the commit id.
fn commit_file(repo: &Path, file: &str, contents: &str, message: &str) -> String {
    std::fs::write(repo.join(file), contents).expect("write");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

/// Public-Telemetry-Badges M3 (git primary, operator direction 2026-11-19):
/// a request merged on the forge counts as merged once a later session of
/// its owner finalizes in a checkout that has fetched the merge, with no
/// GitHub App, webhook or forge call involved. Over the real
/// `DatabaseSessionStore` and its finalization (`update_session` to a
/// terminal status runs `session_git::record_session`), the real
/// materialization, and real repositories: a bare forge repository, the
/// session's checkout and a maintainer's clone that merges the request with
/// a merge commit.
///
/// The observation is a `SessionPullRequestMergeObserved` event of the
/// finalizing session (evidence `ancestor`), carrying no private name; the
/// rollup counts the request merged; `require_forge_verified_commits` then
/// counts nothing (a merge seen in Git is not forge-verified) until a signed
/// GitHub merge delivery confirms it. No private name reaches a badge row or
/// the server's log.
#[tokio::test(flavor = "multi_thread")]
async fn git_detected_merge_counts_without_any_forge_hook() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "git_detected_merge");
    let h = Harness::start().await;
    let now = unix_now();
    let root = dunce::canonicalize(dir.path()).expect("canonical root");

    // The forge repository (one commit on main), the session's checkout and
    // a maintainer's.
    let bare = root.join("forge.git");
    git(
        &root,
        &["init", "-q", "--bare", bare.to_str().expect("utf8")],
    );
    let clone = |name: &str| clone_of_forge(&root, &bare, "acme-private", "secret-widgets", name);
    let seed = clone("seed");
    commit_file(&seed, "lib.rs", "fn base() {}\n", "base");
    git(&seed, &["push", "-q", "origin", "HEAD:main"]);
    let checkout = clone("checkout");
    let maintainer = clone("maintainer");
    // The work of an earlier session of alice's: request 42 opened at its
    // head, recorded in that session's durable log.
    git(
        &checkout,
        &["checkout", "-q", "-b", "feature/hidden-branch"],
    );
    commit_file(
        &checkout,
        "parser.rs",
        "fn parse() {}\n",
        "agent wrote the parser",
    );
    let head = commit_file(
        &checkout,
        "lib.rs",
        "fn base() {}\nfn more() {}\n",
        "agent extended the base",
    );
    git(
        &checkout,
        &["push", "-q", "origin", "feature/hidden-branch"],
    );
    let widgets = RepoFingerprints::of(&checkout, None).expect("fingerprints");
    h.session(|id| {
        vec![pull_request_event(
            id,
            &opened(&widgets, BadgeForgeKind::Github, 42, &head),
            now - 900,
        )]
    })
    .await;

    // A later session of alice's runs in the checkout.
    let template = h.store.create_session(&request()).await.expect("create").pop().expect("id");
    let mut session = h.store.get_session(&template).await.expect("get").expect("session");
    let session_id = uuid::Uuid::new_v4().to_string();
    session.session.id = session_id.clone();
    session.session.status = SessionStatus::Running;
    session.session.workspace.snapshot_provider = "git".to_string();
    session.session.workspace.mount_path = checkout.display().to_string();
    session.session.workspace.host = None;
    session.session.base_snapshot = None;
    h.store
        .insert_session(session.clone(), Some(h.task_id.clone()), None)
        .await
        .expect("insert the running session");
    h.store.update_session(&session_id, &session).await.expect("running");

    // Meanwhile the forge merges request 42 (a merge commit on main), and
    // the session's checkout fetches it.
    git(&maintainer, &["fetch", "-q", "origin"]);
    git(
        &maintainer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge request 42",
            "origin/feature/hidden-branch",
        ],
    );
    git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    git(&checkout, &["fetch", "-q", "origin"]);

    // Finalization observes the merge.
    session.session.status = SessionStatus::Completed;
    h.store.update_session(&session_id, &session).await.expect("completed");
    // A repeated terminal write observes nothing again.
    h.store.update_session(&session_id, &session).await.expect("completed again");
    let events = h.store.get_session_events(&session_id).await.expect("events");
    log.line(format!("finalizing session events: {events:#?}"));
    let observed: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionPullRequestMergeObserved(e) => Some(e.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        observed,
        vec![ah_rest_api_contract::SessionPullRequestMergeObservedEvent {
            session_id: session_id.as_bytes().to_vec(),
            repo_fingerprint: widgets.repo.as_bytes().to_vec(),
            forge_kind: BadgeForgeKind::Github,
            pr_number: 42,
            head_sha: head.as_bytes().to_vec(),
            evidence: ah_rest_api_contract::BadgeMergeEvidence::Ancestor,
            timestamp: observed.first().map_or(0, |e| e.timestamp),
        }],
        "one observation, once; {}",
        log.hint()
    );
    let observed_at = observed[0].timestamp;
    assert!(observed_at >= now, "observed at finalization");
    for event in &events {
        if matches!(event, SessionEvent::SessionPullRequestMergeObserved(_)) {
            let json = serde_json::to_string(event).expect("json");
            assert_no_private_names(&log, "the merge observation", &json);
        }
    }

    // The rollup counts it merged (evaluated in a later 5-minute bucket, so
    // the window holds the observation time).
    let later = observed_at + 600;
    let counters = |rollup: &ah_analytics::UserBadgeRollup| {
        let git = &rollup.window(BadgeWindow::Days7).git;
        (git.pull_requests_opened, git.pull_requests_merged)
    };
    assert_eq!(
        counters(&h.rollup(later).await),
        (1, 1),
        "merged without any forge hook; {}",
        log.hint()
    );
    let i64_at = i64::try_from(observed_at).expect("time");
    assert_eq!(
        h.request_row("github", 42).await,
        ("merged".to_string(), 0, Some(i64_at)),
        "merged at the observation, not forge-verified"
    );

    // A merge seen in Git is not a forge verification.
    let strict = TelemetryBadgeConfig {
        require_forge_verified_commits: true,
        ..TelemetryBadgeConfig::default()
    };
    save_telemetry_badge_config(&h.state.db, ALICE, &strict)
        .await
        .expect("save strict");
    assert_eq!(
        counters(&h.rollup(later).await),
        (0, 0),
        "nothing is forge-verified yet"
    );

    // The optional webhook path still verifies it.
    let merge = github_pull_request(
        "closed",
        true,
        42,
        &head,
        "acme-private",
        "secret-widgets",
        now - 700,
    );
    assert_eq!(
        h.github_signed("merge-42", "pull_request", &merge).await,
        200
    );
    assert_eq!(
        counters(&h.rollup(later).await),
        (1, 1),
        "forge-verified now; {}",
        log.hint()
    );
    assert_eq!(
        h.request_row("github", 42).await,
        (
            "merged".to_string(),
            1,
            Some(i64::try_from(now - 700).expect("time"))
        ),
        "the earlier forge merge time"
    );

    for (table, rows) in h.snapshot().await.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}

/// Merge observations uploaded as recording frames reach the ledger at
/// ingest (§2 "Ledger timing"), update-only: a later session's observation of
/// the merge of a request an earlier session's frames opened marks that row
/// merged (not forge-verified); retransmitting the frames changes nothing;
/// an observation of a request no frame opened inserts nothing, and one of
/// another head changes nothing. Within one batch the observation is written
/// after the request it marks.
#[tokio::test(flavor = "multi_thread")]
async fn merge_observation_frames_fold_at_recording_ingest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(dir.path(), "merge_observation_frames");
    let h = Harness::start().await;
    let now = unix_now();
    let at = now - 3_600;
    let (widgets, head) = repository(
        dir.path(),
        "widgets",
        "git@github.com:Acme-Private/Secret-Widgets.git",
    );
    let observe = |session: &str, number: u64, head: &str, at: u64| {
        SessionEvent::SessionPullRequestMergeObserved(
            ah_rest_api_contract::SessionPullRequestMergeObservedEvent {
                session_id: session.as_bytes().to_vec(),
                repo_fingerprint: widgets.repo.as_bytes().to_vec(),
                forge_kind: BadgeForgeKind::Github,
                pr_number: number,
                head_sha: head.as_bytes().to_vec(),
                evidence: ah_rest_api_contract::BadgeMergeEvidence::CombinedPatchId,
                timestamp: at,
            },
        )
    };

    // The opening session's frames.
    let opener = h.session_of(&h.task_id).await;
    let opening = vec![pull_request_event(
        &opener,
        &opened(&widgets, BadgeForgeKind::Github, 42, &head),
        at,
    )];
    assert_eq!(h.append(&opener, 1, &opening).await, 200, "{}", log.hint());
    assert_eq!(
        h.request_row("github", 42).await,
        ("opened".to_string(), 0, None)
    );

    // A later session observed request 42 merged, another head of 42, and
    // request 44, which no frame opened.
    let observer = h.session_of(&h.task_id).await;
    let observations = vec![
        observe(&observer, 44, &head, at + 100),
        observe(&observer, 42, &"e".repeat(40), at + 100),
        observe(&observer, 42, &head, at + 200),
    ];
    assert_eq!(
        h.append(&observer, 1, &observations).await,
        200,
        "{}",
        log.hint()
    );
    let after = h.snapshot().await;
    log.line(format!("after the observations: {after:#?}"));
    assert_eq!(
        after.rows("badge_attributed_prs"),
        1,
        "nothing inserted; {}",
        log.hint()
    );
    assert_eq!(
        h.request_row("github", 42).await,
        (
            "merged".to_string(),
            0,
            Some(i64::try_from(at + 200).expect("time"))
        ),
        "merged at the observation, not forge-verified; {}",
        log.hint()
    );

    // Retransmitting both sessions' frames changes nothing.
    assert_eq!(h.append(&opener, 1, &opening).await, 200);
    assert_eq!(h.append(&observer, 1, &observations).await, 200);
    assert_eq!(
        h.snapshot().await.badge_tables(),
        after.badge_tables(),
        "retransmission is a no-op"
    );

    // One session opening request 7 and observing its merge in one batch.
    let both = h.session_of(&h.task_id).await;
    let batch = vec![
        observe(&both, 7, &head, at + 300),
        pull_request_event(
            &both,
            &opened(&widgets, BadgeForgeKind::Github, 7, &head),
            at,
        ),
    ];
    assert_eq!(h.append(&both, 1, &batch).await, 200, "{}", log.hint());
    assert_eq!(
        h.request_row("github", 7).await,
        (
            "merged".to_string(),
            0,
            Some(i64::try_from(at + 300).expect("time"))
        ),
        "the observation is written after the request it marks"
    );

    for (table, rows) in h.snapshot().await.badge_tables() {
        assert_no_private_names(&log, table, &rows.join("\n"));
    }
    assert_no_private_names(&log, "the server's log", &captured_text());
}
