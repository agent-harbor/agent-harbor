// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M1** verification: a session's finalization
//! records the commits it created as blinded `SessionGitCommitAttributed`
//! frames (`specs/Public-Telemetry-Badges.md` § "Session-Level Git & PR
//! Attribution in `.ahr` Recordings").
//!
//! The production path end to end, with nothing mocked: a real SQLite
//! database behind the real [`DatabaseSessionStore`] with a real AHR writer
//! registry; a real Git repository as the session's workspace. Marking the
//! session `Running` records its `session_git` baseline, exactly as the
//! executor's status update does; the "agent" then commits with the system
//! `git`; marking it `Completed` finalizes the inspection, and the store
//! records the attribution events through `add_session_event` — into the
//! durable `session_events` log and the session's `events.ahr`, the file the
//! daemon's `AhrUploader` streams to the hub.
//!
//! The test log is written to a per-test file under the temporary directory
//! and its path is printed only when an assertion fails.

use ah_local_db::Database;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{CreateTaskRequest, SessionEvent, SessionStatus};
use ah_rest_server::ahr_events::{
    AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events,
};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Raw identities planted in the workspace that must never reach a frame.
const PRIVATE_NAMES: &[&str] = &[
    "acme-private",
    "secret-widgets",
    "PRE-EXISTING launch history",
    "agent wrote the parser",
    "agent documented it",
    "parser.rs",
    "GUIDE.md",
    "Session Agent",
    "agent@example.invalid",
    "feature/hidden-branch",
];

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

fn git(log: &mut TestLog, repo: &Path, args: &[&str], date: Option<&str>) -> String {
    let mut command = Command::new("git");
    command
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
        .env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(date) = date {
        command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
    }
    let output = command.reliable_output().expect("run git");
    log.line(format!(
        "$ git {}\n{}{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "git {args:?} failed; {}",
        log.hint()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit(
    log: &mut TestLog,
    repo: &Path,
    file: &str,
    body: &str,
    message: &str,
    date: Option<&str>,
) -> String {
    std::fs::write(repo.join(file), body).expect("write");
    git(log, repo, &["add", "-A"], date);
    git(log, repo, &["commit", "-q", "-m", message], date);
    git(log, repo, &["rev-parse", "HEAD"], None)
}

fn request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "badge attribution",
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

fn attributed_commits(
    events: &[SessionEvent],
) -> Vec<ah_rest_api_contract::SessionGitCommitAttributedEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionGitCommitAttributed(e) => Some(e.clone()),
            _ => None,
        })
        .collect()
}

fn assert_no_private_names(log: &TestLog, what: &str, text: &str) {
    for name in PRIVATE_NAMES {
        assert!(
            !text.contains(name),
            "{what} leaked {name:?}; {}",
            log.hint()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_session_finalize_emits_attributed_git_commits_with_blinded_repo_fingerprint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut log = TestLog::new(
        dir.path(),
        "test_session_finalize_emits_attributed_git_commits",
    );
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let workspace = dunce::canonicalize(&workspace).expect("canonical workspace");
    let recordings = dir.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("recordings");

    // The workspace before the session: a private remote and history.
    git(&mut log, &workspace, &["init", "-q"], None);
    git(
        &mut log,
        &workspace,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:acme-private/secret-widgets.git",
        ],
        None,
    );
    let past = Some("@1600000000 +0000");
    let pre_existing = commit(
        &mut log,
        &workspace,
        "parser.rs",
        "fn parse() {}\n",
        "PRE-EXISTING launch history",
        past,
    );
    git(
        &mut log,
        &workspace,
        &["branch", "feature/hidden-branch"],
        None,
    );

    let database = Arc::new(Database::open_in_memory().await.expect("database"));
    let writers = Arc::new(AhrEventWriterRegistry::new(
        recordings.clone(),
        // Hybrid: full event JSON in `session_events` and in `events.ahr`,
        // so both durable forms are checked.
        ah_core::EventStoragePolicy::Hybrid,
    ));
    let store = DatabaseSessionStore::with_ahr_writers(Arc::clone(&database), Arc::clone(&writers));
    let session_id =
        store.create_session(&request()).await.expect("create").pop().expect("session");
    let mut session = store.get_session(&session_id).await.expect("get").expect("session");
    session.session.status = SessionStatus::Running;
    session.session.workspace.snapshot_provider = "git".to_string();
    session.session.workspace.mount_path = workspace.display().to_string();
    session.session.workspace.host = None;
    session.session.base_snapshot = None;
    // Running: the executor's status update records the launch baseline.
    store.update_session(&session_id, &session).await.expect("running");

    // The session's work: two commits.
    let first = commit(
        &mut log,
        &workspace,
        "parser.rs",
        "fn parse() {}\nfn parse_more() {}\nfn parse_all() {}\n",
        "agent wrote the parser",
        None,
    );
    let second = commit(
        &mut log,
        &workspace,
        "GUIDE.md",
        "# Guide\n\nUse it.\n",
        "agent documented it",
        None,
    );

    // Completed: finalization attributes the session's commits.
    session.session.status = SessionStatus::Completed;
    store.update_session(&session_id, &session).await.expect("completed");
    // A second terminal write (a late status) must not attribute again.
    store.update_session(&session_id, &session).await.expect("completed again");

    // ── the durable session event log ──
    let events = store.get_session_events(&session_id).await.expect("events");
    let commits = attributed_commits(&events);
    log.line(format!("events: {events:#?}"));
    let shas: Vec<String> = commits
        .iter()
        .map(|c| String::from_utf8_lossy(&c.commit_sha).into_owned())
        .collect();
    assert_eq!(
        shas,
        vec![first.clone(), second.clone()],
        "exactly the session's commits, once; {}",
        log.hint()
    );
    assert!(
        !shas.contains(&pre_existing),
        "pre-existing history is never attributed"
    );

    // SHA-256 repo fingerprint over the canonical remote, domain-prefixed.
    let expected_repo = format!(
        "{:x}",
        Sha256::digest(b"ah-badge-repo-v1:github.com/acme-private/secret-widgets")
    );
    for commit in &commits {
        assert_eq!(commit.session_id, session_id.as_bytes());
        assert_eq!(
            String::from_utf8_lossy(&commit.repo_fingerprint),
            expected_repo
        );
        let project = String::from_utf8_lossy(&commit.project_fingerprint).into_owned();
        assert_eq!(project.len(), 64);
        assert!(project.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(
            project, expected_repo,
            "project and repo fingerprints are domain-separated"
        );
    }
    assert_eq!(
        commits[0].parent_shas,
        vec![pre_existing.as_bytes().to_vec()]
    );
    assert_eq!(
        (
            commits[0].lines_added,
            commits[0].lines_removed,
            commits[0].doc_lines_delta
        ),
        (2, 0, 0)
    );
    assert_eq!(
        (
            commits[1].lines_added,
            commits[1].lines_removed,
            commits[1].doc_lines_delta
        ),
        (3, 0, 3)
    );
    let inventory = events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionRepoInventorySample(e) => Some(e.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        inventory.len(),
        1,
        "one inventory sample per repository; {}",
        log.hint()
    );
    assert_eq!(inventory[0].repo_fingerprint, expected_repo.as_bytes());
    assert_eq!(
        (inventory[0].tracked_code_loc, inventory[0].tracked_doc_loc),
        (3, 2)
    );

    // Zero raw repository names or commit messages in any frame.
    for event in &events {
        if matches!(
            event,
            SessionEvent::SessionGitCommitAttributed(_)
                | SessionEvent::SessionGitCommitPatchId(_)
                | SessionEvent::SessionGitCommitMessageDigest(_)
                | SessionEvent::SessionRepoInventorySample(_)
        ) {
            let json = serde_json::to_string(event).expect("json");
            assert_no_private_names(&log, "attribution frame", &json);
        }
    }
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT kind, payload FROM session_events WHERE session_id = ?")
            .bind(&session_id)
            .fetch_all(database.pool())
            .await
            .expect("read session_events");
    let durable: Vec<&String> = rows
        .iter()
        .filter(|(kind, _)| {
            kind.starts_with("session_git_commit") || kind.starts_with("session_repo_inventory")
        })
        .filter_map(|(_, payload)| payload.as_ref())
        .collect();
    assert_eq!(
        durable.len(),
        7,
        "two commits, their patch ids, their message digests and one inventory sample; \
         rows: {rows:?}"
    );
    for payload in durable {
        assert_no_private_names(&log, "durable row", payload);
    }

    // ── the session's events.ahr ──
    writers.flush_session(&session_id);
    let ahr = events_ahr_path(&recordings, &session_id);
    let recorded = reconstruct_session_events(&ahr).expect("read events.ahr");
    let recorded_commits = attributed_commits(&recorded);
    assert_eq!(
        recorded_commits,
        commits,
        "events.ahr carries the same frames; {}",
        log.hint()
    );
    assert!(
        recorded
            .iter()
            .any(|e| matches!(e, SessionEvent::SessionRepoInventorySample(_))),
        "events.ahr carries the inventory sample"
    );
}
