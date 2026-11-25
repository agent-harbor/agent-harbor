// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M6** verification: periodic git merge detection
//! from the repository state fetcher (`specs/Public-Telemetry-Badges.md` §1
//! item 5, "Periodic detection", and §2 item 2, "Session-less merge
//! observations"; `specs/Repository-State-Fetcher.md` § "Badge merge
//! detection").
//!
//! The production path end to end: the real server state over its real
//! in-memory SQLite database; alice's tasks and sessions written through the
//! real `TaskStore` and `DatabaseSessionStore`, whose request events are the
//! ones the executor-side builders of `ah-badge-attribution` produce, with
//! fingerprints read from real checkouts (`RepoFingerprints::of`); the ledger
//! rows written by the real badge materialization (`user_badge_rollup`), as
//! M2 writes them; the real repository state fetcher (`RepositoryFetcher`,
//! `FetcherService`) with daemon-owned mirrors, whose rounds the tests run
//! one at a time (`run_round`) so each test controls when the model changes;
//! and the real `PeriodicMergeDetector`, whose passes the tests run in place
//! of its timer.
//!
//! The forges are local bare repositories reached through `insteadOf`: each
//! checkout's remote has a forge URL (which gives the request's
//! fingerprint, and the remote's canonical form in the fetcher), and its own
//! `url.<bare>.insteadOf` setting points that URL at the bare repository, for
//! the test's pushes and for the fetcher's rounds (the fetcher reads the URL
//! Git fetches, `insteadOf` applied). No network is used. A maintainer's
//! clone merges each request as a forge would (merge commit, rebase, squash).
//!
//! # Stand-ins
//!
//! * The mirrors keep every object (`MirrorFilter::None`) rather than the
//!   daemon's blob-less default: a blob-less mirror's lazy blob fetch from a
//!   local bare repository depends on that repository allowing filters,
//!   which is the fetcher's own concern (its tests, and the open pool issue
//!   `issues/2026-11-22-a-pool-rounds-fetch-fails-on-a-delta-against-a-blob-a-blob-less-pool-lacks.org`),
//!   not the detector's. The detector's patch id reads ask for lazy fetches
//!   either way.
//! * `periodic_detection_sends_only_blinded_fields` puts a recording relay
//!   between the daemon and the upload server: it records each request body
//!   and refuses the first with `503`, then forwards every request unchanged
//!   to the real upload server (another in-process server over its own
//!   database) and relays its answer. It is the only way to see the bytes
//!   the daemon sends and to make one delivery fail without breaking the
//!   real server. The ledger write and the answers are the real route's.
//!   Its delivery's routing (which servers hold the request's sessions) is
//!   a closure that says the upload server holds every session: the
//!   routing is the daemon's (`ah-server`'s `badge_delivery`, over the
//!   upload records the daemon keeps), and
//!   `ah-server/tests/badge_observations_reach_streamed_servers.rs` drives it
//!   against real servers the daemon streamed to; this test is about the
//!   bytes sent.
//!
//! The fetcher's Git runs with a private home and global configuration, so
//! it reads none of the developer's. Each test's log is a file under its
//! temporary directory, named only when an assertion fails.

use ah_badge_attribution::{
    PullRequestAttribution, RemoteModelTips, RepoFingerprints, deciding_commit,
    pull_request_base_branch_event, pull_request_event,
};
use ah_domain_types::telemetry_badge::{
    BadgeForgeMerge, BadgeLedgerPullRequest, BadgeOrgExclusions, BadgePullRequestAction,
    BadgePullRequestObservation, BadgePullRequestStatus, BadgeWindow,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, CreateTaskParams, DEFAULT_TENANT_ID, TaskId, TaskStore,
    TenantContext,
};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherConfig, FetcherService, MirrorFilter, RepositoryFetcher,
};
use ah_rest_api_contract::{
    BadgeForgeKind, BadgeMergeEvidence, BadgePullRequestState, CreateTaskRequest, SessionEvent,
    SessionStatus,
};
use ah_rest_server::DeploymentMode;
use ah_rest_server::Server;
use ah_rest_server::badge_periodic_merge::{
    BadgeObservationDeliverySlot, CONSUMER, DetectorSettings, PassReport, PeriodicMergeDetector,
    RestObservationDelivery,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::repository_fetcher::ServerRepositorySet;
use ah_rest_server::state::AppState;
use ah_rest_server::telemetry_badges::{BadgeOwner, user_badge_rollup};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ALICE: &str = "user-alice";
const BOB: &str = "user-bob";
const FORGE_URL: &str = "https://github.com/acme-private/secret-widgets";
const FORK_URL: &str = "https://github.com/someone/secret-widgets-fork";
const ORG: &str = DEFAULT_TENANT_ID;

/// Names that must never leave the daemon.
const PRIVATE_NAMES: &[&str] = &[
    "acme-private",
    "secret-widgets",
    "someone",
    "github.com",
    "feature/",
    "secret-release-train",
    "origin",
    "upstream",
    "refs/",
    ".git",
];

// ── the test log ──

struct TestLog {
    path: PathBuf,
    file: Mutex<std::fs::File>,
}

impl TestLog {
    fn new(dir: &Path, name: &str) -> Self {
        let path = dir.join(format!("{name}.log"));
        let file = std::fs::File::create(&path).expect("test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    fn line(&self, text: impl AsRef<str>) {
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{}", text.as_ref());
        }
    }

    fn hint(&self) -> String {
        format!(
            "log: {} ({} bytes)",
            self.path.display(),
            std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
        )
    }
}

// ── real Git ──

/// The test's own Git, isolated from every configuration; its transcript
/// goes to `log`.
fn git(log: &TestLog, repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Merge Tester",
            "-c",
            "user.email=merge@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "advice.detachedHead=false",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .reliable_output()
        .expect("run git");
    log.line(format!(
        "$ git -C {} {}\n{}{}",
        repo.display(),
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed; {}",
        repo.display(),
        log.hint()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_file(log: &TestLog, repo: &Path, file: &str, contents: &str, message: &str) -> String {
    std::fs::write(repo.join(file), contents).expect("write");
    git(log, repo, &["add", "-A"]);
    git(log, repo, &["commit", "-q", "-m", message]);
    git(log, repo, &["rev-parse", "HEAD"])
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

fn unix_now() -> u64 {
    ah_badge_attribution::unix_now()
}

fn request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "badge periodic merge detection",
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

fn assert_no_private_names(log: &TestLog, what: &str, text: &str) {
    for name in PRIVATE_NAMES {
        assert!(
            !text.contains(name),
            "{what} carries {name:?}: {text}; {}",
            log.hint()
        );
    }
}

// ── the daemon: its database, sessions, fetcher and detector ──

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    log: TestLog,
    state: AppState,
    store: Arc<DatabaseSessionStore>,
    task_id: String,
    fetcher: Arc<RepositoryFetcher>,
    service: Arc<FetcherService>,
    delivery: BadgeObservationDeliverySlot,
    detector: PeriodicMergeDetector,
}

impl World {
    async fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dunce::canonicalize(dir.path()).expect("canonical root");
        let log = TestLog::new(&root, name);
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: ":memory:".to_string(),
            ..ServerConfig::default()
        };
        let state =
            DefaultServerDependencies::new(config).await.expect("dependencies").into_state();
        let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
        let task_id = task_of(&state, ALICE).await;

        // The fetcher's scheduler never runs: the tests run each round.
        let fetcher_config = FetcherConfig {
            pass_interval: Duration::from_secs(3600),
            set_refresh: Duration::from_secs(3600),
            probe_timeout: Duration::from_secs(30),
            fetch_timeout: Duration::from_secs(60),
            filter: MirrorFilter::None,
            low_priority: false,
            ..FetcherConfig::daemon()
        };
        let mut settings = fetcher_config.round_settings(root.join("scratch"));
        settings.base_environment = Some(environment(&root.join("home")));
        let fetcher = Arc::new(RepositoryFetcher::new(
            Arc::clone(&state.db),
            Arc::new(DaemonMirrors::new(root.join("mirrors"), MirrorFilter::None)),
            settings,
        ));
        let source = Arc::new(ServerRepositorySet::new(Arc::clone(&state.db), None));
        let service =
            FetcherService::new(Arc::clone(&fetcher), source, fetcher_config).expect("service");
        let delivery = BadgeObservationDeliverySlot::default();
        let detector = Self::detector_over(&state, &store, &service, &delivery);
        Self {
            _dir: dir,
            root,
            log,
            state,
            store,
            task_id,
            fetcher,
            service,
            delivery,
            detector,
        }
    }

    /// A detector over this daemon's database, sessions and fetcher (a
    /// second one stands for the daemon after a restart).
    fn detector_over(
        state: &AppState,
        store: &Arc<DatabaseSessionStore>,
        service: &Arc<FetcherService>,
        delivery: &BadgeObservationDeliverySlot,
    ) -> PeriodicMergeDetector {
        Self::detector_with(state, store, service, delivery, DetectorSettings::default())
    }

    /// [`Self::detector_over`] with `settings` (the `[badges]` keys).
    fn detector_with(
        state: &AppState,
        store: &Arc<DatabaseSessionStore>,
        service: &Arc<FetcherService>,
        delivery: &BadgeObservationDeliverySlot,
        settings: DetectorSettings,
    ) -> PeriodicMergeDetector {
        let sessions: Arc<dyn SessionStore> = store.clone();
        PeriodicMergeDetector::new(
            Arc::clone(&state.db),
            state.badge_store_pool().clone(),
            sessions,
            Arc::clone(service),
            DeploymentMode::SingleUser,
            delivery.clone(),
            settings,
        )
    }

    fn git(&self, repo: &Path, args: &[&str]) -> String {
        git(&self.log, repo, args)
    }

    fn commit(&self, repo: &Path, file: &str, contents: &str, message: &str) -> String {
        commit_file(&self.log, repo, file, contents, message)
    }

    /// A bare repository standing for the forge's copy of `url`, with one
    /// commit on `default_branch`, which its `HEAD` names.
    fn forge(&self, name: &str, url: &str, default_branch: &str) -> PathBuf {
        let bare = self.root.join(format!("{name}.git"));
        self.git(
            &self.root,
            &["init", "-q", "--bare", bare.to_str().expect("utf8")],
        );
        let seed = self.clone_of(&bare, url, &format!("{name}-seed"));
        self.commit(&seed, "lib.rs", "fn base() {}\n", "base");
        self.git(
            &seed,
            &["push", "-q", "origin", &format!("HEAD:{default_branch}")],
        );
        self.git(
            &bare,
            &[
                "symbolic-ref",
                "HEAD",
                &format!("refs/heads/{default_branch}"),
            ],
        );
        bare
    }

    /// A clone of `bare` whose `origin` has the forge `url`, rewritten to the
    /// bare repository by the clone's own `insteadOf`.
    fn clone_of(&self, bare: &Path, url: &str, name: &str) -> PathBuf {
        let clone = self.root.join(name);
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                bare.to_str().expect("utf8"),
                clone.to_str().expect("utf8"),
            ],
        );
        self.point(&clone, "origin", bare, url);
        clone
    }

    /// Give `remote` of `repo` the forge `url`, fetched from `bare`.
    fn point(&self, repo: &Path, remote: &str, bare: &Path, url: &str) {
        self.git(repo, &["remote", "set-url", remote, url]);
        let key = format!("url.{}.insteadOf", bare.display());
        self.git(repo, &["config", "--add", &key, url]);
    }

    /// A branch `branch` of `repo` started at `start`, with one commit per
    /// `(file, contents)`; answers its head.
    fn branch(&self, repo: &Path, branch: &str, start: &str, files: &[(&str, &str)]) -> String {
        self.git(repo, &["checkout", "-q", "-b", branch, start]);
        let mut head = String::new();
        for (file, contents) in files {
            head = self.commit(repo, file, contents, &format!("agent wrote {file}"));
        }
        head
    }

    /// One of alice's sessions, with the request events a session that
    /// opened `number` at `head` (naming `base`, when given) an hour ago
    /// records.
    async fn opened(&self, repo_fingerprint: &str, number: u64, head: &str, base: Option<&str>) {
        self.opened_at(repo_fingerprint, number, head, base, unix_now() - 3_600).await;
    }

    /// [`Self::opened`], opened at `at` (Unix seconds).
    async fn opened_at(
        &self,
        repo_fingerprint: &str,
        number: u64,
        head: &str,
        base: Option<&str>,
        at: u64,
    ) {
        let session_id = self.session().await;
        let request = PullRequestAttribution {
            repo_fingerprint: repo_fingerprint.to_string(),
            forge_kind: BadgeForgeKind::Github,
            number,
            head_sha: head.to_string(),
            state: BadgePullRequestState::Opened,
        };
        let mut events: Vec<SessionEvent> = vec![pull_request_event(&session_id, &request, at)];
        if let Some(base) = base {
            events.extend(pull_request_base_branch_event(
                &session_id,
                &request,
                base,
                at,
            ));
        }
        for event in events {
            self.store.add_session_event(&session_id, event).await.expect("event");
        }
    }

    /// One of alice's later sessions, which updated request `number` to
    /// `head` (a push to the request) half an hour ago, after
    /// [`Self::opened`] recorded it.
    async fn updated(&self, repo_fingerprint: &str, number: u64, head: &str) {
        let session_id = self.session().await;
        let request = PullRequestAttribution {
            repo_fingerprint: repo_fingerprint.to_string(),
            forge_kind: BadgeForgeKind::Github,
            number,
            head_sha: head.to_string(),
            state: BadgePullRequestState::Updated,
        };
        let event = pull_request_event(&session_id, &request, unix_now() - 1_800);
        self.store.add_session_event(&session_id, event).await.expect("event");
    }

    /// A new completed session of alice's task; answers its id.
    async fn session(&self) -> String {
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
        session_id
    }

    /// One of alice's sessions whose finalization observed request
    /// `number` at `head` merged (M3's check), so the request leaves the
    /// open requests fold.
    async fn closed_by_a_session(&self, repo_fingerprint: &str, number: u64, head: &str) {
        let session_id = self.session().await;
        let candidate = ah_badge_attribution::MergeCandidate {
            repo_fingerprint: repo_fingerprint.to_string(),
            forge_kind: BadgeForgeKind::Github,
            number,
            head_sha: head.to_string(),
            base_branch: None,
        };
        let event = ah_badge_attribution::merge::merge_observed_event(
            &session_id,
            &candidate,
            BadgeMergeEvidence::Ancestor,
            unix_now(),
        );
        self.store.add_session_event(&session_id, event).await.expect("event");
    }

    /// The heads the detector keeps in `remote`'s mirror, and how many live
    /// interests it holds in `remote`.
    async fn retained(&self, remote: &str) -> (BTreeSet<String>, usize) {
        let store = ah_local_db::RepositoryFetcherStore::new(self.state.db.pool());
        let kept = store
            .keeps(ORG, remote)
            .await
            .expect("keeps")
            .into_iter()
            .filter(|keep| keep.consumer == CONSUMER)
            .map(|keep| keep.commit_id)
            .collect();
        let interests = store
            .live_interests()
            .await
            .expect("interests")
            .into_iter()
            .filter(|interest| interest.consumer == CONSUMER && interest.remote_id == remote)
            .count();
        (kept, interests)
    }

    /// Alice's rollup at `now`: materializes it and fills the ledger, as M2
    /// writes it.
    async fn rollup(&self, now: u64) -> ah_analytics::UserBadgeRollup {
        user_badge_rollup(
            &self.state.db,
            self.store.as_ref(),
            &BadgeOwner::for_user(DeploymentMode::SingleUser, ALICE),
            now,
        )
        .await
        .expect("rollup")
    }

    /// `user`'s request rows, by number.
    async fn rows(&self, user: &str) -> BTreeMap<u64, BadgeLedgerPullRequest> {
        BadgeLedgerStore::new(self.state.badge_store_pool())
            .pull_requests(user)
            .await
            .expect("rows")
            .into_iter()
            .map(|row| (row.pr_number, row))
            .collect()
    }

    /// Register `checkout`'s `origin` with the fetcher; answers its remote.
    async fn register(&self, checkout: &Path) -> String {
        self.fetcher
            .register_checkout(ORG, checkout, "origin", None, None)
            .await
            .expect("register checkout")
            .remote_id
    }

    /// One fetcher round of `remote`; answers when it confirmed the model
    /// (Unix seconds).
    async fn round(&self, remote: &str) -> u64 {
        let report = self.fetcher.run_round(ORG, remote).await.expect("round");
        self.log.line(format!("round: {report:?}"));
        let record = self.fetcher.remote(ORG, remote).await.expect("read").expect("registered");
        assert_eq!(
            record.state,
            ah_local_db::RemoteState::Ok,
            "the round succeeded: {record:?}; {}",
            self.log.hint()
        );
        let confirmed = record.confirmed_at.as_deref().expect("confirmed");
        chrono::DateTime::parse_from_rfc3339(confirmed)
            .map(|at| at.timestamp())
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(confirmed, "%Y-%m-%d %H:%M:%S%.f")
                    .map(|naive| naive.and_utc().timestamp())
            })
            .ok()
            .and_then(|at| u64::try_from(at).ok())
            .expect("a confirmation time")
    }

    /// The fetcher's model of `remote`, as the detector reads it.
    async fn model(&self, remote: &str, fingerprint: &str) -> RemoteModelTips {
        let record = self.fetcher.remote(ORG, remote).await.expect("read").expect("registered");
        RemoteModelTips {
            repo_fingerprint: fingerprint.to_string(),
            branches: self.fetcher.branches(ORG, remote).await.expect("branches"),
            default_tip: record.default_tip,
        }
    }

    async fn pass(&self) -> PassReport {
        let report = self.detector.pass().await.expect("pass");
        self.log.line(format!("pass: {report:?}"));
        report
    }
}

/// A task `user` created, through the real `TaskStore`.
async fn task_of(state: &AppState, user: &str) -> String {
    let task_id = format!("task-{}", uuid::Uuid::new_v4());
    TaskStore::new(state.db.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "badge periodic merge detection".to_string(),
            workspace_path: None,
            created_by_user_id: Some(user.to_string()),
        })
        .await
        .expect("task");
    task_id
}

/// The evidence of each merge a pass observed, by request number.
fn evidences(report: &PassReport) -> BTreeMap<u64, BadgeMergeEvidence> {
    report
        .merges
        .iter()
        .map(|merge| (merge.observation.pr_number, merge.observation.evidence))
        .collect()
}

fn merged_count(rollup: &ah_analytics::UserBadgeRollup) -> (u64, u64) {
    let git = &rollup.window(BadgeWindow::Days7).git;
    (git.pull_requests_opened, git.pull_requests_merged)
}

/// Requests 1, 2 and 3 are merged on the forge with a merge commit, a rebase
/// and a squash; one fetcher round later each ledger row is merged, with
/// evidence `ancestor`, `patch_ids` and `combined_patch_id` and the round's
/// time, and the rollup counts three merged requests. Nothing else changed.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_observes_merge_rebase_and_squash() {
    let w = World::new("periodic_detection_observes_merge_rebase_and_squash").await;
    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let h1 = w.branch(
        &checkout,
        "feature/one",
        "main",
        &[("one.rs", "fn one() {}\n")],
    );
    let h2 = w.branch(
        &checkout,
        "feature/two",
        "main",
        &[
            ("two_a.rs", "fn two_a() {}\n"),
            ("two_b.rs", "fn two_b() {}\n"),
        ],
    );
    let h3 = w.branch(
        &checkout,
        "feature/three",
        "main",
        &[
            ("three_a.rs", "fn three_a() {}\n"),
            ("three_b.rs", "fn three_b() {}\n"),
        ],
    );
    for branch in ["feature/one", "feature/two", "feature/three"] {
        w.git(&checkout, &["push", "-q", "origin", branch]);
    }
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    for (number, head) in [(1, &h1), (2, &h2), (3, &h3)] {
        w.opened(&fingerprint, number, head, None).await;
    }
    let now = unix_now();
    assert_eq!(
        merged_count(&w.rollup(now).await),
        (3, 0),
        "{}",
        w.log.hint()
    );
    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    let before = w.pass().await;
    assert!(
        before.merges.is_empty(),
        "nothing merged yet; {}",
        w.log.hint()
    );
    assert_eq!(before.watched, 3, "{}", w.log.hint());
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::from([h1.clone(), h2.clone(), h3.clone()]), 3),
        "each candidate's head is kept and its remote watched; {}",
        w.log.hint()
    );
    let rows_before = w.rows(ALICE).await;
    let commits_before = BadgeLedgerStore::new(w.state.badge_store_pool())
        .commits(ALICE)
        .await
        .expect("commits");

    // The forge merges 1 with a merge commit, rebases 2 onto the moved main
    // and squashes 3.
    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.commit(&maintainer, "README.md", "# widgets\n", "unrelated");
    w.git(
        &maintainer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge request 1",
            "origin/feature/one",
        ],
    );
    w.git(
        &maintainer,
        &["checkout", "-q", "-b", "rebased", "origin/feature/two"],
    );
    w.git(&maintainer, &["rebase", "-q", "main"]);
    w.git(&maintainer, &["checkout", "-q", "main"]);
    w.git(&maintainer, &["merge", "-q", "--ff-only", "rebased"]);
    w.git(
        &maintainer,
        &["merge", "-q", "--squash", "origin/feature/three"],
    );
    w.git(&maintainer, &["commit", "-q", "-m", "Squashed request 3"]);
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);

    let confirmed = w.round(&remote).await;
    let report = w.pass().await;
    assert_eq!(
        evidences(&report),
        BTreeMap::from([
            (1, BadgeMergeEvidence::Ancestor),
            (2, BadgeMergeEvidence::PatchIds),
            (3, BadgeMergeEvidence::CombinedPatchId),
        ]),
        "{}",
        w.log.hint()
    );
    assert!(report.merges.iter().all(|merge| merge.ledger_changed && merge.owner == ALICE));
    assert!(
        report.merges.iter().all(|merge| merge.observation.timestamp == confirmed),
        "the round's time; {}",
        w.log.hint()
    );
    let rows = w.rows(ALICE).await;
    assert_eq!(rows.len(), 3, "nothing inserted; {}", w.log.hint());
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::new(), 0),
        "a merged request's keep and interest are released; {}",
        w.log.hint()
    );
    for (number, row) in &rows {
        let was = &rows_before[number];
        assert_eq!(row.status, BadgePullRequestStatus::Merged, "{row:?}");
        assert_eq!(row.merged_at, Some(confirmed), "{row:?}");
        assert!(
            !row.forge_verified,
            "a merge seen in Git is not forge-verified"
        );
        assert_eq!(row.latest_head_sha, was.latest_head_sha, "the head is kept");
        assert_eq!(row.opened_at, was.opened_at);
        assert_eq!(row.org_id, was.org_id);
        assert_eq!(row.first_session_id, was.first_session_id);
    }
    assert_eq!(
        BadgeLedgerStore::new(w.state.badge_store_pool())
            .commits(ALICE)
            .await
            .expect("commits"),
        commits_before,
        "the commit ledger is untouched"
    );
    assert_eq!(
        merged_count(&w.rollup(confirmed + 600).await),
        (3, 3),
        "the rollup counts three merged requests; {}",
        w.log.hint()
    );
    assert_eq!(w.pass().await.merges, Vec::new(), "observed once");
}

/// The finalization check's source (the checkout's remote-tracking refs,
/// after a fetch) and the detector's (the fetcher's model) give the same
/// deciding commit for each request of `bases`: one `deciding_commit`.
async fn same_decision(
    w: &World,
    checkout: &Path,
    remote: &str,
    fingerprint: &str,
    bases: &[(u64, &String, Option<&str>)],
    label: &str,
) {
    w.git(checkout, &["fetch", "-q", "--prune", "origin"]);
    let model = w.model(remote, fingerprint).await;
    for (number, _, base) in bases {
        let from_checkout = deciding_commit(checkout, fingerprint, *base).expect("checkout");
        let from_model = deciding_commit(&model, fingerprint, *base).expect("model");
        w.log.line(format!(
            "{label} #{number}: {from_checkout:?} / {from_model:?}"
        ));
        assert!(from_model.is_some(), "{label} #{number}; {}", w.log.hint());
        assert_eq!(
            from_checkout,
            from_model,
            "{label} #{number}: one rule for both detectors; {}",
            w.log.hint()
        );
    }
}

/// The remote's default branch is `stable` and request 11 was created with
/// `gh pr create --base dev`: its merge into `dev` is observed at the round
/// after the push to `dev`, before any promotion to `stable`. Request 12
/// (no recorded base), merged into `dev`, is observed only once `stable`
/// contains it; request 13's recorded base, which the remote does not have,
/// falls back to the default branch. The finalization check (a checkout's
/// remote-tracking refs) and the detector (the fetcher's model) return the
/// same deciding commit for the same tips: one `deciding_commit`.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_decides_by_the_recorded_target_branch() {
    let w = World::new("periodic_detection_decides_by_the_recorded_target_branch").await;
    let bare = w.forge("forge", FORGE_URL, "stable");
    let seed = w.root.join("forge-seed");
    w.git(&seed, &["push", "-q", "origin", "HEAD:dev"]);
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    w.git(&checkout, &["fetch", "-q", "origin"]);
    let ha = w.branch(
        &checkout,
        "feature/a",
        "origin/dev",
        &[("a.rs", "fn a() {}\n")],
    );
    let hb = w.branch(
        &checkout,
        "feature/b",
        "origin/dev",
        &[("b.rs", "fn b() {}\n")],
    );
    let hc = w.branch(
        &checkout,
        "feature/c",
        "origin/stable",
        &[("c.rs", "fn c() {}\n")],
    );
    for branch in ["feature/a", "feature/b", "feature/c"] {
        w.git(&checkout, &["push", "-q", "origin", branch]);
    }
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    let bases: [(u64, &String, Option<&str>); 3] = [
        (11, &ha, Some("dev")),
        (12, &hb, None),
        (13, &hc, Some("secret-release-train")),
    ];
    for (number, head, base) in bases {
        w.opened(&fingerprint, number, head, base).await;
    }
    w.rollup(unix_now()).await;
    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    assert!(w.pass().await.merges.is_empty(), "{}", w.log.hint());

    // One deciding_commit for both sources, for each recorded base.
    same_decision(
        &w,
        &checkout,
        &remote,
        &fingerprint,
        &bases,
        "before the merges",
    )
    .await;

    // 11 and 12 are merged into dev.
    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.git(&maintainer, &["checkout", "-q", "-b", "dev", "origin/dev"]);
    for branch in ["origin/feature/a", "origin/feature/b"] {
        w.git(
            &maintainer,
            &["merge", "-q", "--no-ff", "-m", "Merge into dev", branch],
        );
    }
    w.git(&maintainer, &["push", "-q", "origin", "dev"]);
    let into_dev = w.round(&remote).await;
    let report = w.pass().await;
    assert_eq!(
        evidences(&report),
        BTreeMap::from([(11, BadgeMergeEvidence::Ancestor)]),
        "the target branch decides 11; 12 waits for the default branch; {}",
        w.log.hint()
    );
    assert_eq!(report.merges[0].observation.timestamp, into_dev);
    same_decision(
        &w,
        &checkout,
        &remote,
        &fingerprint,
        &bases,
        "after the merge into dev",
    )
    .await;

    // 13 is merged into stable, the default branch its unknown base falls
    // back to.
    w.git(&maintainer, &["checkout", "-q", "stable"]);
    w.git(
        &maintainer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge into stable",
            "origin/feature/c",
        ],
    );
    w.git(&maintainer, &["push", "-q", "origin", "stable"]);
    w.round(&remote).await;
    assert_eq!(
        evidences(&w.pass().await),
        BTreeMap::from([(13, BadgeMergeEvidence::Ancestor)]),
        "a base the remote lacks falls back to the default branch; {}",
        w.log.hint()
    );

    // dev is promoted to stable: now 12 is observed.
    w.git(
        &maintainer,
        &["merge", "-q", "--no-ff", "-m", "Promote dev", "dev"],
    );
    w.git(&maintainer, &["push", "-q", "origin", "stable"]);
    let promoted = w.round(&remote).await;
    let report = w.pass().await;
    assert_eq!(
        evidences(&report),
        BTreeMap::from([(12, BadgeMergeEvidence::Ancestor)]),
        "{}",
        w.log.hint()
    );
    same_decision(
        &w,
        &checkout,
        &remote,
        &fingerprint,
        &bases,
        "after the promotion",
    )
    .await;
    let rows = w.rows(ALICE).await;
    assert_eq!(rows[&11].merged_at, Some(into_dev));
    assert_eq!(rows[&12].merged_at, Some(promoted), "{}", w.log.hint());
    assert!(rows.values().all(|row| row.status == BadgePullRequestStatus::Merged));
}

/// A request whose head branch is deleted on merge before the fetcher ever
/// saw it, and one pushed only to a fork remote, are still judged merged: the
/// detector keeps each head, copied from the session's checkout.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_survives_head_branch_deletion_and_forks() {
    let w = World::new("periodic_detection_survives_head_branch_deletion_and_forks").await;
    let upstream = w.forge("upstream", FORGE_URL, "main");
    let fork = w.root.join("fork.git");
    w.git(
        &w.root,
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().expect("utf8"),
            fork.to_str().expect("utf8"),
        ],
    );
    let checkout = w.clone_of(&upstream, FORGE_URL, "checkout");
    w.git(&checkout, &["remote", "add", "fork", FORK_URL]);
    w.point(&checkout, "fork", &fork, FORK_URL);
    // 21: pushed to the upstream, merged by rebase, its branch deleted.
    let deleted = w.branch(
        &checkout,
        "feature/deleted",
        "main",
        &[("d1.rs", "fn d1() {}\n"), ("d2.rs", "fn d2() {}\n")],
    );
    w.git(&checkout, &["push", "-q", "origin", "feature/deleted"]);
    // 22: pushed only to the fork, squashed into the upstream.
    let forked = w.branch(
        &checkout,
        "feature/forked",
        "main",
        &[("f1.rs", "fn f1() {}\n"), ("f2.rs", "fn f2() {}\n")],
    );
    w.git(&checkout, &["push", "-q", "fork", "feature/forked"]);
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    w.opened(&fingerprint, 21, &deleted, None).await;
    w.opened(&fingerprint, 22, &forked, None).await;
    w.rollup(unix_now()).await;

    // Both are merged before the fetcher's first round.
    let maintainer = w.clone_of(&upstream, FORGE_URL, "maintainer");
    w.git(&maintainer, &["remote", "add", "fork", FORK_URL]);
    w.point(&maintainer, "fork", &fork, FORK_URL);
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.git(&maintainer, &["fetch", "-q", "fork"]);
    w.commit(&maintainer, "README.md", "# widgets\n", "unrelated");
    w.git(
        &maintainer,
        &["checkout", "-q", "-b", "rebased", "origin/feature/deleted"],
    );
    w.git(&maintainer, &["rebase", "-q", "main"]);
    w.git(&maintainer, &["checkout", "-q", "main"]);
    w.git(&maintainer, &["merge", "-q", "--ff-only", "rebased"]);
    w.git(
        &maintainer,
        &["merge", "-q", "--squash", "fork/feature/forked"],
    );
    w.git(
        &maintainer,
        &["commit", "-q", "-m", "Squashed the fork's request"],
    );
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    w.git(
        &maintainer,
        &["push", "-q", "origin", "--delete", "feature/deleted"],
    );

    let remote = w.register(&checkout).await;
    let confirmed = w.round(&remote).await;
    let branches = w.fetcher.branches(ORG, &remote).await.expect("branches");
    assert!(
        !branches.values().any(|tip| *tip == deleted || *tip == forked),
        "the remote has neither head: {branches:?}; {}",
        w.log.hint()
    );
    let report = w.pass().await;
    assert_eq!(
        evidences(&report),
        BTreeMap::from([
            (21, BadgeMergeEvidence::PatchIds),
            (22, BadgeMergeEvidence::CombinedPatchId),
        ]),
        "{}",
        w.log.hint()
    );
    let rows = w.rows(ALICE).await;
    for number in [21, 22] {
        assert_eq!(rows[&number].status, BadgePullRequestStatus::Merged);
        assert_eq!(rows[&number].merged_at, Some(confirmed));
    }
}

/// A default-branch commit matching no request, a request not in the
/// ledger and another user's row of the same request change nothing;
/// repeating the round, a restarted detector, a later finalization
/// observation and a later webhook keep the earliest merge time and count
/// once.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_is_update_only_and_idempotent() {
    let w = World::new("periodic_detection_is_update_only_and_idempotent").await;
    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let h31 = w.branch(&checkout, "feature/31", "main", &[("x.rs", "fn x() {}\n")]);
    let h32 = w.branch(&checkout, "feature/32", "main", &[("y.rs", "fn y() {}\n")]);
    for branch in ["feature/31", "feature/32"] {
        w.git(&checkout, &["push", "-q", "origin", branch]);
    }
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    // 31 is in alice's ledger; 32 is opened by a session only after the
    // ledger was materialized, so it has no row.
    w.opened(&fingerprint, 31, &h31, None).await;
    w.rollup(unix_now()).await;
    w.opened(&fingerprint, 32, &h32, None).await;
    // Bob's row of 31, at the same head, written for a session of another
    // machine: no session here is his.
    let exclusions = BadgeOrgExclusions::default();
    let ledger = BadgeLedgerStore::new(w.state.badge_store_pool());
    ledger
        .record_pull_request(
            &BadgeObserver {
                user_id: BOB,
                org_id: ORG,
                exclusions: &exclusions,
            },
            &BadgePullRequestObservation {
                session_id: "bobs-session".to_string(),
                repo_fingerprint: fingerprint.clone(),
                forge_kind: "github".to_string(),
                pr_number: 31,
                head_sha: Some(h31.clone()),
                action: BadgePullRequestAction::Opened,
                observed_at: unix_now() - 7_200,
            },
        )
        .await
        .expect("bob's row");
    let bob_before = w.rows(BOB).await;
    let alice_before = w.rows(ALICE).await;
    assert_eq!(alice_before.keys().copied().collect::<Vec<_>>(), vec![31]);

    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    assert!(w.pass().await.merges.is_empty());

    // A commit on the default branch that matches no request.
    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.commit(&maintainer, "README.md", "# widgets\n", "unrelated");
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    w.round(&remote).await;
    let report = w.pass().await;
    assert!(report.merges.is_empty(), "{}", w.log.hint());
    assert!(report.judged > 0, "the moved branch was judged");
    assert_eq!(w.rows(ALICE).await, alice_before);

    // 31 and 32 are merged.
    for branch in ["origin/feature/31", "origin/feature/32"] {
        w.git(
            &maintainer,
            &["merge", "-q", "--no-ff", "-m", "Merge", branch],
        );
    }
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    let merged_at = w.round(&remote).await;
    let report = w.pass().await;
    let changed: BTreeMap<u64, bool> = report
        .merges
        .iter()
        .map(|merge| (merge.observation.pr_number, merge.ledger_changed))
        .collect();
    assert_eq!(
        changed,
        BTreeMap::from([(31, true), (32, false)]),
        "32 has no row to mark; {}",
        w.log.hint()
    );
    let alice = w.rows(ALICE).await;
    assert_eq!(
        alice.keys().copied().collect::<Vec<_>>(),
        vec![31],
        "nothing inserted"
    );
    assert_eq!(alice[&31].merged_at, Some(merged_at));
    assert_eq!(
        w.rows(BOB).await,
        bob_before,
        "another user's row is untouched"
    );

    // A repeated round, and a restarted detector, change nothing.
    w.round(&remote).await;
    assert!(
        w.pass().await.merges.is_empty(),
        "observed once per process"
    );
    let restarted = World::detector_over(&w.state, &w.store, &w.service, &w.delivery);
    let again = restarted.pass().await.expect("restarted pass");
    w.log.line(format!("restarted: {again:?}"));
    assert_eq!(
        again
            .merges
            .iter()
            .map(|merge| (merge.observation.pr_number, merge.ledger_changed))
            .collect::<BTreeMap<u64, bool>>(),
        BTreeMap::from([(31, false), (32, false)]),
        "a restarted detector observes the open requests once more, and the repeat \
         changes nothing; {}",
        w.log.hint()
    );
    assert_eq!(w.rows(ALICE).await, alice);

    // A later finalization observation and a later forge webhook keep the
    // earliest merge time.
    let alice_observer = BadgeObserver {
        user_id: ALICE,
        org_id: ORG,
        exclusions: &exclusions,
    };
    ledger
        .record_pull_request(
            &alice_observer,
            &BadgePullRequestObservation {
                session_id: "a-later-session".to_string(),
                repo_fingerprint: fingerprint.clone(),
                forge_kind: "github".to_string(),
                pr_number: 31,
                head_sha: Some(h31.clone()),
                action: BadgePullRequestAction::MergeObserved,
                observed_at: merged_at + 100,
            },
        )
        .await
        .expect("finalization observation");
    ledger
        .confirm_forge_merge(&BadgeForgeMerge {
            repo_fingerprint: fingerprint.clone(),
            forge_kind: "github".to_string(),
            pr_number: 31,
            head_sha: h31.clone(),
            merged_at: merged_at + 200,
        })
        .await
        .expect("webhook");
    let alice = w.rows(ALICE).await;
    assert_eq!(
        alice[&31].merged_at,
        Some(merged_at),
        "the earliest merge time"
    );
    assert!(alice[&31].forge_verified, "the webhook still confirms it");
    // The rollup counts it once (32 is now in the ledger, opened only: the
    // session-less observation never admits a request).
    assert_eq!(
        merged_count(&w.rollup(merged_at + 600).await),
        (2, 1),
        "{}",
        w.log.hint()
    );
    assert_eq!(
        w.rows(ALICE).await[&32].status,
        BadgePullRequestStatus::Opened
    );
}

/// Interests and keeps are released on every exit path: a request that
/// left the candidates while the detector was not running (a session's
/// finalization observed it merged) is released by the restarted detector,
/// and a request the detector observes merged is released at once.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_releases_what_it_retained() {
    let w = World::new("periodic_detection_releases_what_it_retained").await;
    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let h51 = w.branch(&checkout, "feature/51", "main", &[("p.rs", "fn p() {}\n")]);
    let h52 = w.branch(&checkout, "feature/52", "main", &[("q.rs", "fn q() {}\n")]);
    for branch in ["feature/51", "feature/52"] {
        w.git(&checkout, &["push", "-q", "origin", branch]);
    }
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    w.opened(&fingerprint, 51, &h51, None).await;
    w.opened(&fingerprint, 52, &h52, None).await;
    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    assert_eq!(w.pass().await.watched, 2, "{}", w.log.hint());
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::from([h51.clone(), h52.clone()]), 2),
        "{}",
        w.log.hint()
    );

    // The daemon stops; meanwhile a session's finalization observes 51
    // merged, so it leaves the fold. The restarted detector, which never
    // watched 51, releases what the previous run retained for it.
    w.closed_by_a_session(&fingerprint, 51, &h51).await;
    let restarted = World::detector_over(&w.state, &w.store, &w.service, &w.delivery);
    let report = restarted.pass().await.expect("restarted pass");
    w.log.line(format!("restarted: {report:?}"));
    assert_eq!(report.watched, 1, "{}", w.log.hint());
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::from([h52.clone()]), 1),
        "no leak across a restart; {}",
        w.log.hint()
    );

    // 52 is merged: observed, and released.
    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.git(
        &maintainer,
        &["merge", "-q", "--no-ff", "-m", "Merge", "origin/feature/52"],
    );
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    w.round(&remote).await;
    let report = restarted.pass().await.expect("pass");
    w.log.line(format!("after the merge: {report:?}"));
    assert_eq!(
        evidences(&report),
        BTreeMap::from([(52, BadgeMergeEvidence::Ancestor)]),
        "{}",
        w.log.hint()
    );
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::new(), 0),
        "{}",
        w.log.hint()
    );
}

/// A request whose latest head changes after it was judged is judged again
/// at the new head although its deciding branch did not move: the agent
/// force-pushed a rewritten head, the forge merged it, and the detector
/// judged the request at the head the fold still named (not merged) before a
/// later session recorded the new one.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_judges_a_changed_head_again() {
    let w = World::new("periodic_detection_judges_a_changed_head_again").await;
    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let old_head = w.branch(
        &checkout,
        "feature/61",
        "main",
        &[("old.rs", "fn old() {}\n")],
    );
    w.git(&checkout, &["push", "-q", "origin", "feature/61"]);
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    w.opened(&fingerprint, 61, &old_head, None).await;
    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    assert!(w.pass().await.merges.is_empty(), "{}", w.log.hint());

    // The agent rewrites the request (the new head does not contain the old
    // one, and changes another file) and force-pushes it; the forge merges
    // the new head.
    let new_head = w.branch(
        &checkout,
        "rewritten",
        "main",
        &[("new.rs", "fn new() {}\n")],
    );
    w.git(
        &checkout,
        &["push", "-q", "--force", "origin", "rewritten:feature/61"],
    );
    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.git(
        &maintainer,
        &["merge", "-q", "--no-ff", "-m", "Merge", "origin/feature/61"],
    );
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    w.round(&remote).await;
    let report = w.pass().await;
    assert!(
        report.merges.is_empty(),
        "the old head is not in the moved main; {}",
        w.log.hint()
    );
    assert_eq!(report.judged, 1, "{}", w.log.hint());

    // A later session records the new head; main does not move again, yet
    // the request is judged once more, at its new head.
    w.updated(&fingerprint, 61, &new_head).await;
    let report = w.pass().await;
    assert_eq!(
        evidences(&report),
        BTreeMap::from([(61, BadgeMergeEvidence::Ancestor)]),
        "a changed head is judged again; {}",
        w.log.hint()
    );
    assert_eq!(report.merges[0].observation.head_sha, new_head);
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::new(), 0),
        "{}",
        w.log.hint()
    );
}

/// Only requests opened within the badge's longest window (90 days) are
/// candidates: one opened 91 days ago is not watched, its head not kept and
/// its merge not observed; one opened 89 days ago is.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_watches_only_requests_of_the_last_90_days() {
    let w = World::new("periodic_detection_watches_only_requests_of_the_last_90_days").await;
    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let young = w.branch(
        &checkout,
        "feature/71",
        "main",
        &[("young.rs", "fn young() {}\n")],
    );
    let aged = w.branch(
        &checkout,
        "feature/72",
        "main",
        &[("aged.rs", "fn aged() {}\n")],
    );
    for branch in ["feature/71", "feature/72"] {
        w.git(&checkout, &["push", "-q", "origin", branch]);
    }
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    let day = 24 * 60 * 60;
    w.opened_at(&fingerprint, 71, &young, None, unix_now() - 89 * day).await;
    w.opened_at(&fingerprint, 72, &aged, None, unix_now() - 91 * day).await;
    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    let report = w.pass().await;
    assert_eq!(
        (report.candidates, report.watched),
        (1, 1),
        "only the request of the last 90 days; {}",
        w.log.hint()
    );
    assert_eq!(
        w.retained(&remote).await,
        (BTreeSet::from([young.clone()]), 1),
        "{}",
        w.log.hint()
    );

    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    for branch in ["origin/feature/71", "origin/feature/72"] {
        w.git(
            &maintainer,
            &["merge", "-q", "--no-ff", "-m", "Merge", branch],
        );
    }
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    w.round(&remote).await;
    assert_eq!(
        evidences(&w.pass().await),
        BTreeMap::from([(71, BadgeMergeEvidence::Ancestor)]),
        "{}",
        w.log.hint()
    );
}

// ── the upload server and the recording relay ──

/// One request the relay saw: its path, `Authorization` scheme and body.
type RelayedRequest = (String, Option<String>, Vec<u8>);

/// What the relay saw: each request, in order.
#[derive(Clone, Default)]
struct Relayed(Arc<Mutex<Vec<RelayedRequest>>>);

/// The relay (module documentation, "Stand-ins"): records each request,
/// refuses the first with `503`, forwards the rest to `upstream`.
async fn start_relay(upstream: String, seen: Relayed) -> (String, tokio::task::JoinHandle<()>) {
    let refused = Arc::new(AtomicUsize::new(0));
    let client = reqwest::Client::new();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (seen, refused, client, upstream) = (
            seen.clone(),
            Arc::clone(&refused),
            client.clone(),
            upstream.clone(),
        );
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap_or_default();
            let scheme = parts
                .headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split_whitespace().next())
                .map(str::to_string);
            let path = parts.uri.path().to_string();
            seen.0.lock().expect("relayed").push((path.clone(), scheme, bytes.to_vec()));
            if refused.fetch_add(1, Ordering::SeqCst) == 0 {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE;
            }
            let mut forward = client
                .request(parts.method.clone(), format!("{upstream}{path}"))
                .body(bytes.to_vec());
            for (name, value) in &parts.headers {
                if name != axum::http::header::HOST && name != axum::http::header::CONTENT_LENGTH {
                    forward = forward.header(name, value);
                }
            }
            match forward.send().await {
                Ok(response) => axum::http::StatusCode::from_u16(response.status().as_u16())
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                Err(_) => axum::http::StatusCode::BAD_GATEWAY,
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("relay bind");
    let addr = listener.local_addr().expect("relay addr");
    let serve = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), serve)
}

/// With the user's ledger on another in-process server (the one the
/// daemon's sessions upload their recordings to), the daemon's request to
/// `POST /api/v1/user/badge-observations` carries only `repo_fingerprint`,
/// `forge_kind`, `pr_number`, `head_sha`, `evidence` and `timestamp`: no URL,
/// branch name, remote name or patch text. A refused delivery is retried, and
/// the upload server's row is then merged.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_sends_only_blinded_fields() {
    let w = World::new("periodic_detection_sends_only_blinded_fields").await;

    // The upload server: a single-user server whose ledger holds the local
    // owner's row of the request (its tasks record no creator).
    let upload_config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let upload = DefaultServerDependencies::new(upload_config.clone())
        .await
        .expect("upload dependencies")
        .into_state();
    let server = Server::with_state(upload_config, upload.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let upload_base = format!("http://{}", bound.local_addr());
    let upload_serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let seen = Relayed::default();
    let (relay_base, relay_serve) = start_relay(upload_base, seen.clone()).await;
    let client =
        ah_rest_client::RestClient::from_url(&relay_base, ah_rest_client::AuthConfig::default())
            .expect("client");
    // The routing stand-in (module documentation): the upload server holds
    // every session.
    w.delivery.install(
        "remote-server",
        Arc::new(RestObservationDelivery::new(
            "remote-server",
            client,
            Arc::new(|_: &str| true),
        )),
    );

    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let head = w.branch(
        &checkout,
        "feature/hidden-branch",
        "main",
        &[("z.rs", "fn z() {}\n")],
    );
    w.git(
        &checkout,
        &["push", "-q", "origin", "feature/hidden-branch"],
    );
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    w.opened(&fingerprint, 41, &head, Some("secret-release-train")).await;
    w.rollup(unix_now()).await;
    let exclusions = BadgeOrgExclusions::default();
    let owner = ah_local_db::SINGLE_OWNER_PRINCIPAL;
    let upload_ledger = BadgeLedgerStore::new(upload.badge_store_pool());
    upload_ledger
        .record_pull_request(
            &BadgeObserver {
                user_id: owner,
                org_id: ORG,
                exclusions: &exclusions,
            },
            &BadgePullRequestObservation {
                session_id: "uploaded-session".to_string(),
                repo_fingerprint: fingerprint.clone(),
                forge_kind: "github".to_string(),
                pr_number: 41,
                head_sha: Some(head.clone()),
                action: BadgePullRequestAction::Opened,
                observed_at: unix_now() - 3_600,
            },
        )
        .await
        .expect("the upload server's row");

    let remote = w.register(&checkout).await;
    w.round(&remote).await;
    assert!(w.pass().await.merges.is_empty());
    let maintainer = w.clone_of(&bare, FORGE_URL, "maintainer");
    w.git(&maintainer, &["fetch", "-q", "origin"]);
    w.git(
        &maintainer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge",
            "origin/feature/hidden-branch",
        ],
    );
    w.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    let confirmed = w.round(&remote).await;

    // The first delivery is refused: the observation waits.
    let first = w.pass().await;
    assert_eq!(first.merges.len(), 1, "{}", w.log.hint());
    assert_eq!(
        (first.delivered, first.pending_delivery),
        (0, 1),
        "{}",
        w.log.hint()
    );
    let rows = |pool: &sqlx::AnyPool| {
        let pool = pool.clone();
        async move { BadgeLedgerStore::new(&pool).pull_requests(owner).await.expect("rows") }
    };
    assert_eq!(
        rows(upload.badge_store_pool()).await[0].status,
        BadgePullRequestStatus::Opened,
        "not delivered yet"
    );

    // The next pass retries it.
    let second = w.pass().await;
    assert_eq!(
        (second.delivered, second.pending_delivery),
        (1, 0),
        "{}",
        w.log.hint()
    );
    let upload_rows = rows(upload.badge_store_pool()).await;
    assert_eq!(
        upload_rows[0].status,
        BadgePullRequestStatus::Merged,
        "{}",
        w.log.hint()
    );
    assert_eq!(upload_rows[0].merged_at, Some(confirmed));

    // What travelled: two identical requests of exactly the blinded fields.
    let relayed = seen.0.lock().expect("relayed").clone();
    w.log.line(format!("relayed: {relayed:?}"));
    assert_eq!(
        relayed.len(),
        2,
        "one refused, one retried; {}",
        w.log.hint()
    );
    assert_eq!(
        relayed[0].2, relayed[1].2,
        "the retry resends the same observation"
    );
    for (path, _scheme, body) in &relayed {
        assert_eq!(path, "/api/v1/user/badge-observations");
        let text = String::from_utf8_lossy(body).into_owned();
        assert_no_private_names(&w.log, "the delivered body", &text);
        assert!(
            !text.contains("diff") && !text.contains("@@"),
            "no patch text: {text}"
        );
        let value: Value = serde_json::from_slice(body).expect("json body");
        let outer: Vec<&str> =
            value.as_object().expect("object").keys().map(String::as_str).collect();
        assert_eq!(outer, vec!["observations"]);
        let observations = value["observations"].as_array().expect("array");
        assert_eq!(observations.len(), 1);
        let mut fields: Vec<&str> = observations[0]
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            vec![
                "evidence",
                "forge_kind",
                "head_sha",
                "pr_number",
                "repo_fingerprint",
                "timestamp"
            ]
        );
        assert_eq!(observations[0]["repo_fingerprint"], fingerprint.as_str());
        assert_eq!(observations[0]["head_sha"], head.as_str());
        assert_eq!(observations[0]["pr_number"], 41);
        assert_eq!(observations[0]["evidence"], "ancestor");
        assert_eq!(observations[0]["timestamp"], confirmed);
    }
    relay_serve.abort();
    upload_serve.abort();
}

/// The `[badges]` keys (D7) set the detector's lookback and cadence: with a
/// 10-day lookback a request opened 20 days ago is not watched while one of
/// an hour ago is (the default 90 days watches both); and a running
/// detector folds a request a session opened after it started within its
/// configured cadence, not the default minute.
#[tokio::test(flavor = "multi_thread")]
async fn periodic_detection_follows_the_configured_cadence_and_lookback() {
    let w = World::new("periodic_detection_follows_the_configured_cadence_and_lookback").await;
    let bare = w.forge("forge", FORGE_URL, "main");
    let checkout = w.clone_of(&bare, FORGE_URL, "checkout");
    let recent = w.branch(&checkout, "feature/81", "main", &[("r.rs", "fn r() {}\n")]);
    let older = w.branch(&checkout, "feature/82", "main", &[("o.rs", "fn o() {}\n")]);
    let later = w.branch(&checkout, "feature/83", "main", &[("l.rs", "fn l() {}\n")]);
    for branch in ["feature/81", "feature/82", "feature/83"] {
        w.git(&checkout, &["push", "-q", "origin", branch]);
    }
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;
    let day = 24 * 60 * 60;
    w.opened_at(&fingerprint, 81, &recent, None, unix_now() - 3_600).await;
    w.opened_at(&fingerprint, 82, &older, None, unix_now() - 20 * day).await;
    let remote = w.register(&checkout).await;
    w.round(&remote).await;

    // The lookback, through the same mapping the daemon's reader uses.
    let lookback = DetectorSettings::default().with_badges_settings(
        &ah_config_types::badges::BadgesSettings {
            merge_detector_lookback: Some(Duration::from_secs(10 * day)),
            ..Default::default()
        },
    );
    assert_eq!(lookback.max_age, Duration::from_secs(10 * day));
    let short = World::detector_with(&w.state, &w.store, &w.service, &w.delivery, lookback);
    let report = short.pass().await.expect("pass");
    w.log.line(format!("short lookback pass: {report:?}"));
    assert_eq!(
        (report.candidates, report.watched),
        (1, 1),
        "only the request of the last 10 days; {}",
        w.log.hint()
    );
    let report = w.pass().await;
    assert_eq!(
        (report.candidates, report.watched),
        (2, 2),
        "the default lookback watches both; {}",
        w.log.hint()
    );

    // The cadence: a running detector with a short interval folds a request
    // opened after its first pass without any fetcher event.
    let cadence = DetectorSettings {
        candidate_refresh: Duration::from_millis(300),
        ..DetectorSettings::default()
    };
    let running = Arc::new(World::detector_with(
        &w.state,
        &w.store,
        &w.service,
        &w.delivery,
        cadence,
    ));
    let task = Arc::clone(&running).spawn();
    // The detector's first pass runs at once; the request below is opened
    // after it (a pass over this database takes milliseconds), so only a
    // later tick can fold it: within 10 s at the configured 300 ms, never at
    // the default minute.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = w.retained(&remote).await;
    w.opened_at(&fingerprint, 83, &later, None, unix_now() - 60).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut kept = before.0.clone();
    while std::time::Instant::now() < deadline && !kept.contains(&later) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        kept = w.retained(&remote).await.0;
    }
    task.abort();
    assert!(
        kept.contains(&later),
        "the request opened after the detector started is watched within its cadence \
         (kept {kept:?}); {}",
        w.log.hint()
    );
}
