// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 2: the repository state fetcher in the server
//! (`specs/Repository-State-Fetcher.md` § "Which repositories", "Nudges").
//!
//! * The server's set source expands the checkouts the daemon knows — the
//!   catalog's repositories and the workspaces of tasks — to their
//!   workspace's member repositories by the workspace detection rules, with
//!   each one's latest use, and reports a recorded path that no longer
//!   exists so its mappings are forgotten.
//! * A session's end, recorded through the real session store, nudges the
//!   remotes of its workspace's repositories: their rounds run although the
//!   scheduler's next pass is an hour away, and a repeated terminal write
//!   adds no round.
//!
//! # Stand-ins
//!
//! None. Real Git repositories (local bare remotes and checkouts), a real
//! SQLite database file, the real `DatabaseSessionStore`, the real fetcher
//! with its scheduler task and daemon-owned mirrors, and the server's own
//! set source. The fetcher's Git runs with a private global configuration
//! and home, so it reads none of the developer's. The test log is a file
//! under the test's temporary directory, named only when an assertion fails.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{
    CreateTaskParams, Database, PoolConfig, RemoteState, RepositoryCatalogRecord,
    RepositoryCatalogStore, TaskStore, TenantContext, TenantId,
};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherConfig, FetcherService, RemoteKey, RepositoryFetcher, RepositorySetSource,
};
use ah_rest_api_contract::{CreateTaskRequest, SessionStatus};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::repository_fetcher::{FetcherNudge, ServerRepositorySet};
use serde_json::json;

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

/// The test's own Git, isolated from every configuration.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Fetcher Test",
            "-c",
            "user.email=fetcher@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A bare remote `<root>/<name>.git` with one commit on `main`, cloned to
/// `checkout`.
fn remote_and_checkout(root: &Path, name: &str, checkout: &Path) -> PathBuf {
    let bare = root.join(format!("{name}.git"));
    let work = root.join(format!("{name}-work"));
    git(root, &["init", "-q", "--bare", &bare.display().to_string()]);
    git(root, &["init", "-q", &work.display().to_string()]);
    std::fs::write(work.join("README"), name).expect("write");
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "first"]);
    git(
        &work,
        &["push", "-q", &bare.display().to_string(), "main:main"],
    );
    std::fs::create_dir_all(checkout.parent().expect("parent")).expect("mkdir");
    git(
        root,
        &[
            "clone",
            "-q",
            &bare.display().to_string(),
            &checkout.display().to_string(),
        ],
    );
    bare
}

fn path_id(path: &Path) -> String {
    RemoteKey::LocalPath(std::fs::canonicalize(path).expect("canonical")).remote_id()
}

/// The fetcher's isolated environment: the process's, with a private home
/// and global configuration and no system configuration.
fn environment(home: &Path) -> Arc<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    std::fs::create_dir_all(home).expect("home");
    std::fs::write(home.join("gitconfig"), "").expect("global");
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_"))
        .filter(|(name, _)| name != "HOME")
        .collect();
    vars.push(("HOME".into(), home.into()));
    vars.push(("GIT_CONFIG_GLOBAL".into(), home.join("gitconfig").into()));
    vars.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    Arc::new(vars)
}

fn request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "repository fetcher nudge",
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

/// The server's set source: a catalog repository and a task's workspace
/// expand to their workspace's member repositories, with the latest use;
/// a recorded path that no longer exists is reported as vanished.
#[tokio::test(flavor = "multi_thread")]
async fn server_set_expands_known_checkouts_to_workspace_members() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "server_set_expands_known_checkouts_to_workspace_members",
    );
    // Two repositories side by side group into one workspace (Workspaces.md
    // § "Auto-Detection Algorithm", rule 2).
    let ws = dir.path().join("ws");
    let remotes = dir.path().join("remotes");
    std::fs::create_dir_all(&remotes).expect("remotes");
    remote_and_checkout(&remotes, "widget", &ws.join("widget"));
    remote_and_checkout(&remotes, "gadget", &ws.join("gadget"));
    let ws = std::fs::canonicalize(&ws).expect("canonical ws");

    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("database"),
    );
    let tenant =
        TenantContext::new(TenantId::new(ah_local_db::DEFAULT_TENANT_ID).expect("tenant id"));
    // A task whose workspace is the root, and one whose path is gone.
    let tasks = TaskStore::new(db.pool(), &tenant);
    for path in [ws.clone(), dir.path().join("gone")] {
        tasks
            .create(&CreateTaskParams {
                id: None,
                prompt: "work".into(),
                workspace_path: Some(path.display().to_string()),
                created_by_user_id: None,
            })
            .await
            .expect("task");
    }
    // The catalog last saw the widget checkout a month ago.
    let month_ago = chrono::Utc::now().timestamp() - 31 * 24 * 60 * 60;
    RepositoryCatalogStore::new(db.pool(), &tenant)
        .insert(&RepositoryCatalogRecord {
            id: "repo-widget".into(),
            name: "widget".into(),
            path: ws.join("widget").display().to_string(),
            remote_url: None,
            current_branch: Some("main".into()),
            vcs_type: "git".into(),
            last_accessed: month_ago,
            state: "healthy".into(),
            created_at: month_ago,
            updated_at: month_ago,
        })
        .await
        .expect("catalog");

    let source = ServerRepositorySet::new(Arc::clone(&db), None);
    let inputs = source.inputs().await.expect("inputs");
    log.line(format!("{inputs:#?}"));
    let members: Vec<PathBuf> = inputs.checkouts.iter().map(|c| c.path.clone()).collect();
    assert_eq!(
        members,
        vec![ws.join("gadget"), ws.join("widget")],
        "both members, once each; {}",
        log.hint()
    );
    let now = chrono::Utc::now().timestamp();
    for candidate in &inputs.checkouts {
        assert_eq!(candidate.workspace_root.as_deref(), Some(ws.as_path()));
        assert_eq!(candidate.org_id, ah_local_db::DEFAULT_TENANT_ID);
        // The task touched the whole workspace now; the catalog's old access
        // does not lower it.
        let used = candidate.last_used_unix.expect("a use");
        assert!(now - used < 600, "{candidate:?}; {}", log.hint());
    }
    assert_eq!(inputs.vanished.len(), 1, "{}", log.hint());
    assert!(inputs.vanished[0].1.ends_with("gone"));
    assert!(
        inputs.enrolled.is_empty(),
        "no materializer directory, no closures"
    );

    // A nudge's expansion of one member reaches its sibling too.
    let expanded = source
        .expand(ah_local_db::DEFAULT_TENANT_ID, &ws.join("widget"))
        .await
        .expect("expand");
    assert_eq!(expanded.len(), 2, "{expanded:?}");
}

/// A session's end nudges the remotes of its workspace's repositories.
#[tokio::test(flavor = "multi_thread")]
async fn session_finalization_nudges_its_repositories_remotes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "session_finalization_nudges_its_repositories_remotes",
    );
    let ws = dir.path().join("ws");
    let remotes = dir.path().join("remotes");
    std::fs::create_dir_all(&remotes).expect("remotes");
    let widget = remote_and_checkout(&remotes, "widget", &ws.join("widget"));
    let gadget = remote_and_checkout(&remotes, "gadget", &ws.join("gadget"));
    let ws = std::fs::canonicalize(&ws).expect("canonical ws");

    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("database"),
    );
    // The scheduler's own passes are an hour apart: only a nudge can start a
    // round within the test.
    let config = FetcherConfig {
        pass_interval: Duration::from_secs(3600),
        set_refresh: Duration::from_secs(3600),
        probe_timeout: Duration::from_secs(30),
        fetch_timeout: Duration::from_secs(60),
        ..FetcherConfig::daemon()
    };
    let mut settings = config.round_settings(dir.path().join("scratch"));
    settings.base_environment = Some(environment(&dir.path().join("home")));
    let fetcher = Arc::new(RepositoryFetcher::new(
        Arc::clone(&db),
        Arc::new(DaemonMirrors::new(
            dir.path().join("mirrors"),
            config.filter,
        )),
        settings,
    ));
    let source = Arc::new(ServerRepositorySet::new(Arc::clone(&db), None));
    let service = FetcherService::new(Arc::clone(&fetcher), source, config).expect("service");
    let task = service.spawn();
    assert!(service.settle(Duration::from_secs(20)).await);
    assert!(
        service.members().is_empty(),
        "nothing is known before the session"
    );

    let store = DatabaseSessionStore::new(Arc::clone(&db));
    assert!(store.bind_repository_nudge(Arc::new(FetcherNudge(Arc::clone(&service)))));
    let session_id = store.create_session(&request()).await.expect("create").pop().expect("id");
    let mut session = store.get_session(&session_id).await.expect("get").expect("session");
    session.session.status = SessionStatus::Running;
    session.session.workspace.snapshot_provider = "git".to_string();
    session.session.workspace.mount_path = ws.join("widget").display().to_string();
    session.session.workspace.host = None;
    session.session.base_snapshot = None;
    store.update_session(&session_id, &session).await.expect("running");
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let ids = [path_id(&widget), path_id(&gadget)];
    for id in &ids {
        assert!(
            fetcher.remote(org, id).await.expect("read").is_none(),
            "no round yet"
        );
    }

    session.session.status = SessionStatus::Completed;
    let ended = Instant::now();
    store.update_session(&session_id, &session).await.expect("completed");
    let mut confirmed = Vec::new();
    for id in &ids {
        let deadline = Instant::now() + Duration::from_secs(30);
        let record = loop {
            if let Some(record) = fetcher.remote(org, id).await.expect("read") {
                if record.state == RemoteState::Ok {
                    break record;
                }
            }
            assert!(
                Instant::now() < deadline,
                "no round for {id}; {}",
                log.hint()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        log.line(format!("{:?} after the end: {record:?}", ended.elapsed()));
        assert_eq!(record.default_branch.as_deref(), Some("main"));
        assert_eq!(record.tier, ah_local_db::RemoteTier::Active);
        confirmed.push(record.last_attempt_at.clone());
    }

    // A repeated terminal write is coalesced: no second round.
    store.update_session(&session_id, &session).await.expect("completed again");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(service.settle(Duration::from_secs(20)).await);
    for (id, attempted) in ids.iter().zip(&confirmed) {
        let record = fetcher.remote(org, id).await.expect("read").expect("registered");
        assert_eq!(
            &record.last_attempt_at,
            attempted,
            "no second round; {}",
            log.hint()
        );
    }
    task.abort();
}
