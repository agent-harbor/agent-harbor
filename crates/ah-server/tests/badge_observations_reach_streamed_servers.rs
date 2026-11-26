// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Badge milestone M6, D6 (`specs/Public-Telemetry-Badges.md` §2 item 2,
//! "Session-less merge observations", as amended): the daemon's periodic
//! merge detector delivers a request's observation to each catalog server
//! that holds one of the request's own sessions, and to no other, and one
//! failing server does not stop delivery to another.
//!
//! The production path end to end:
//!
//! * three real in-process REST servers (single-user, each over its own
//!   in-memory database), each with the local owner's ledger row of the
//!   request, so a delivered observation is visible as that row merged;
//! * the daemon's real upstream connection pool (`ServerConnectionPool`)
//!   and real direct upstream (`DirectUpstream`), which registers and
//!   streams the session's real `events.ahr` to the catalog servers of the
//!   moment, writing the outboxes the delivery routes by;
//! * the daemon's real REST state, session store and badge request events
//!   (the executor-side builders' `pull_request_event`), the real repository
//!   state fetcher over a local bare forge reached through `insteadOf`, and
//!   the real `PeriodicMergeDetector` with the daemon's real
//!   `PoolObservationDelivery` installed as the daemon runtime installs it.
//!
//! `alpha-down` and `beta` are in the catalog while the session runs, so
//! both hold it; `gamma` joins after it ended, so it is never owed it (the
//! M20 rule). `alpha-down` then goes down for good: its runtime is shut
//! down, closing its listener and every connection. Its name sorts first,
//! so a delivery that gave up at the first failing server would never reach
//! `beta`.
//!
//! # Stand-ins
//!
//! None beyond the forge being a local bare repository (no network) and the
//! fetcher's mirrors keeping every object (`MirrorFilter::None`, as in
//! `ah-rest-server`'s `tests/badge_periodic_merge_detection.rs`, for the
//! same reason). The test's log and the daemon's and servers' tracing are
//! files in a directory of their own under the system temporary directory,
//! named only when an assertion fails.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_badge_attribution::{PullRequestAttribution, RepoFingerprints, pull_request_event};
use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_domain_types::telemetry_badge::{
    BadgeOrgExclusions, BadgePullRequestAction, BadgePullRequestObservation, BadgePullRequestStatus,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, CreateTaskParams, DEFAULT_TENANT_ID, SINGLE_OWNER_PRINCIPAL,
    TaskId, TaskStore, TenantContext,
};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherConfig, FetcherService, MirrorFilter, RepositoryFetcher,
};
use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, CreateTaskRequest, SessionEvent, SessionStatus,
};
use ah_rest_server::DeploymentMode;
use ah_rest_server::Server;
use ah_rest_server::badge_periodic_merge::{
    BadgeObservationDeliverySlot, DetectorSettings, PeriodicMergeDetector,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::repository_fetcher::ServerRepositorySet;
use ah_rest_server::state::AppState;
use ah_server::badge_delivery::{POOL_DELIVERY, PoolObservationDelivery};
use ah_server::direct_upstream::{
    AppStateLocalSessions, DirectUpstream, DirectUpstreamConfig, servers_holding,
};
use ah_server::server_pool::{
    CatalogOnlyResolver, ConnectionState, ServerConnectionPool, ServerPoolConfig,
};

const FORGE_URL: &str = "https://github.com/acme-private/secret-widgets";
const ORG: &str = DEFAULT_TENANT_ID;
const NUMBER: u64 = 91;

struct TestLog {
    path: PathBuf,
    file: Mutex<std::fs::File>,
}

impl TestLog {
    fn new(dir: &Path) -> Self {
        let path = dir.join("test.log");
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

/// The test's own Git, isolated from every configuration.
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
        "git {args:?} failed; {}",
        log.hint()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A clone of `bare` whose `origin` has the forge URL, rewritten to `bare`.
fn clone_of(log: &TestLog, root: &Path, bare: &Path, name: &str) -> PathBuf {
    let clone = root.join(name);
    git(
        log,
        root,
        &[
            "clone",
            "-q",
            &bare.to_string_lossy(),
            &clone.to_string_lossy(),
        ],
    );
    git(log, &clone, &["remote", "set-url", "origin", FORGE_URL]);
    let key = format!("url.{}.insteadOf", bare.display());
    git(log, &clone, &["config", "--add", &key, FORGE_URL]);
    clone
}

fn commit(log: &TestLog, repo: &Path, file: &str, message: &str) -> String {
    std::fs::write(repo.join(file), format!("// {message}\n")).expect("write");
    git(log, repo, &["add", "-A"]);
    git(log, repo, &["commit", "-q", "-m", message]);
    git(log, repo, &["rev-parse", "HEAD"])
}

/// The fetcher's isolated environment: a private home and global
/// configuration, no system configuration.
fn environment(home: &Path) -> Arc<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    std::fs::create_dir_all(home).expect("home");
    std::fs::write(home.join("gitconfig"), "").expect("global");
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_") && name != "HOME")
        .collect();
    vars.push(("HOME".into(), home.into()));
    vars.push(("GIT_CONFIG_GLOBAL".into(), home.join("gitconfig").into()));
    vars.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    Arc::new(vars)
}

/// A server over an in-memory database, keeping the recordings it is sent
/// under `recordings` (a server without one refuses recording appends).
fn in_memory_config(recordings: Option<PathBuf>) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: ":memory:".to_string(),
        recordings_dir: recordings,
        ..ServerConfig::default()
    }
}

/// Give the local owner's ledger on `state` an opened row of the request
/// (the server's own view of the session it received).
async fn seed_row(state: &AppState, fingerprint: &str, head: &str) {
    let exclusions = BadgeOrgExclusions::default();
    BadgeLedgerStore::new(state.badge_store_pool())
        .record_pull_request(
            &BadgeObserver {
                user_id: SINGLE_OWNER_PRINCIPAL,
                org_id: ORG,
                exclusions: &exclusions,
            },
            &BadgePullRequestObservation {
                session_id: "streamed-session".to_string(),
                repo_fingerprint: fingerprint.to_string(),
                forge_kind: "github".to_string(),
                pr_number: NUMBER,
                head_sha: Some(head.to_string()),
                action: BadgePullRequestAction::Opened,
                observed_at: ah_badge_attribution::unix_now() - 3_600,
            },
        )
        .await
        .expect("the server's row");
}

/// The local owner's row status of the request on `state`.
async fn row_status(state: &AppState) -> BadgePullRequestStatus {
    BadgeLedgerStore::new(state.badge_store_pool())
        .pull_requests(SINGLE_OWNER_PRINCIPAL)
        .await
        .expect("rows")
        .into_iter()
        .find(|row| row.pr_number == NUMBER)
        .expect("the seeded row")
        .status
}

/// A real server on the current runtime; answers its state and URL.
async fn start_server(recordings: PathBuf, fingerprint: &str, head: &str) -> (AppState, String) {
    let config = in_memory_config(Some(recordings));
    let state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("dependencies")
        .into_state();
    seed_row(&state, fingerprint, head).await;
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (state, url)
}

/// A real server on a runtime of its own, so that shutting the runtime down
/// takes the server down with every connection it holds; answers its URL
/// and the switch that does it.
fn start_server_that_goes_down(
    recordings: PathBuf,
    fingerprint: String,
    head: String,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    let (url_tx, url_rx) = std::sync::mpsc::channel();
    let (down_tx, down_rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("the server's runtime");
        runtime.block_on(async move {
            let (_state, url) = start_server(recordings, &fingerprint, &head).await;
            url_tx.send(url).expect("send the url");
            let _ = down_rx.await;
        });
        runtime.shutdown_background();
    });
    let url = url_rx.recv_timeout(Duration::from_secs(60)).expect("the server started");
    (url, down_tx, thread)
}

fn catalog(servers: &[(&str, &str)]) -> BTreeMap<String, ServerEntry> {
    servers
        .iter()
        .map(|(name, url)| {
            (
                name.to_string(),
                ServerEntry {
                    fallback_urls: Vec::new(),
                    url: url.to_string(),
                    // An unauthenticated single-user hub: the access the
                    // sessions are streamed with is none, and the
                    // observation goes with the same.
                    auth_mode: ServerAuthMode::Header,
                    api_key: None,
                    api_key_file: None,
                    user_id: None,
                    enabled: true,
                    ca_cert_file: None,
                },
            )
        })
        .collect()
}

async fn wait_until<F, Fut>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    condition().await
}

fn online(pool: &ServerConnectionPool, name: &str) -> bool {
    pool.status_of(name)
        .is_some_and(|status| status.state == ConnectionState::Online)
}

fn task_request() -> CreateTaskRequest {
    serde_json::from_value(serde_json::json!({
        "prompt": "badge observation routing",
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_detection_delivers_to_the_servers_holding_the_requests_sessions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    // The logs live outside the temporary directory, so they survive a
    // failure that removes it.
    let logs = std::env::temp_dir().join(format!(
        "ah-server-badge-d6-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir_all(&logs).expect("log directory");
    let log = TestLog::new(&logs);
    // The daemon's and the servers' own logs go to a file beside the test's
    // (the one test of this binary, so a global subscriber is ours alone).
    let trace = std::fs::File::create(logs.join("trace.log")).expect("trace log");
    let _ = tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_writer(Mutex::new(trace))
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish(),
    );

    // The forge and the request's branch, pushed.
    let bare = root.join("forge.git");
    git(
        &log,
        &root,
        &["init", "-q", "--bare", &bare.to_string_lossy()],
    );
    let seed = clone_of(&log, &root, &bare, "seed");
    commit(&log, &seed, "lib.rs", "base");
    git(&log, &seed, &["push", "-q", "origin", "HEAD:main"]);
    git(&log, &bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let checkout = clone_of(&log, &root, &bare, "checkout");
    git(
        &log,
        &checkout,
        &["checkout", "-q", "-b", "feature/91", "main"],
    );
    let head = commit(&log, &checkout, "feature.rs", "agent wrote feature.rs");
    git(&log, &checkout, &["push", "-q", "origin", "feature/91"]);
    let fingerprint = RepoFingerprints::of(&checkout, None).expect("fingerprints").repo;

    // The servers, each holding the local owner's row of the request.
    let (down_url, down, down_thread) =
        start_server_that_goes_down(root.join("alpha-down"), fingerprint.clone(), head.clone());
    let (beta, beta_url) = start_server(root.join("beta"), &fingerprint, &head).await;
    let (gamma, gamma_url) = start_server(root.join("gamma"), &fingerprint, &head).await;

    // The daemon: its REST state, a session of alice's task that opened the
    // request, recorded in its store and in its `events.ahr`.
    let daemon = DefaultServerDependencies::new(in_memory_config(None))
        .await
        .expect("dependencies")
        .into_state();
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&daemon.db)));
    let task_id = format!("task-{}", uuid_like());
    TaskStore::new(daemon.db.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "badge observation routing".to_string(),
            workspace_path: None,
            created_by_user_id: Some("user-alice".to_string()),
        })
        .await
        .expect("task");
    let template = store.create_session(&task_request()).await.expect("create").pop().expect("id");
    let mut session = store.get_session(&template).await.expect("get").expect("session");
    let session_id = format!("s-{}", uuid_like());
    session.session.id = session_id.clone();
    session.session.status = SessionStatus::Completed;
    store
        .insert_session(session, Some(task_id), None)
        .await
        .expect("insert session");
    let opened = pull_request_event(
        &session_id,
        &PullRequestAttribution {
            repo_fingerprint: fingerprint.clone(),
            forge_kind: BadgeForgeKind::Github,
            number: NUMBER,
            head_sha: head.clone(),
            state: BadgePullRequestState::Opened,
        },
        ah_badge_attribution::unix_now() - 3_600,
    );
    store.add_session_event(&session_id, opened.clone()).await.expect("event");
    let recordings = root.join("recordings");
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.clone(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    registry.write_event(&session_id, &opened, 0).expect("record the request");
    let note = SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        "opened the request".to_string(),
        None,
        1_700_000_000_000,
    );
    registry.write_event(&session_id, &note, 1).expect("record a line");
    registry.flush_session(&session_id);

    // The pool and the direct upstream: the session runs while alpha-down
    // and beta are in the catalog, and is streamed to both.
    let pool = ServerConnectionPool::new(
        ServerPoolConfig {
            probe_interval: Duration::from_millis(200),
            stability_window: Duration::from_millis(100),
            ..ServerPoolConfig::default()
        },
        Arc::new(CatalogOnlyResolver),
    );
    pool.reconcile(&catalog(&[("alpha-down", &down_url), ("beta", &beta_url)]));
    assert!(
        wait_until(Duration::from_secs(30), || async {
            online(&pool, "alpha-down") && online(&pool, "beta")
        })
        .await,
        "both servers come online: {:?}",
        pool.status()
    );
    let upstream = DirectUpstream::start(
        pool.clone(),
        recordings.clone(),
        "device-badges-d6".to_string(),
        Arc::new(AppStateLocalSessions::new(daemon.clone())),
        DirectUpstreamConfig {
            poll_interval: Duration::from_millis(50),
            max_backoff: Duration::from_millis(200),
            reverse_stream: false,
            ..DirectUpstreamConfig::default()
        },
    );
    upstream.session_started(&session_id);
    assert!(
        wait_until(Duration::from_secs(30), || async {
            servers_holding(&recordings, &session_id) == ["alpha-down", "beta"]
        })
        .await,
        "the session is streamed to both: {:?}, outboxes {:?}; {} (trace: {})",
        servers_holding(&recordings, &session_id),
        ["alpha-down", "beta"].map(|server| ah_server::direct_upstream::read_outbox(
            &recordings,
            &session_id,
            server
        )),
        log.hint(),
        logs.join("trace.log").display()
    );
    upstream.session_disconnected(&session_id);

    // gamma joins after the session ended: never owed it.
    pool.reconcile(&catalog(&[
        ("alpha-down", &down_url),
        ("beta", &beta_url),
        ("gamma", &gamma_url),
    ]));
    assert!(
        wait_until(Duration::from_secs(30), || async { online(&pool, "gamma") }).await,
        "gamma comes online: {:?}",
        pool.status()
    );

    // The detector, with the daemon's delivery to its catalog servers.
    let delivery = BadgeObservationDeliverySlot::default();
    delivery.install(
        POOL_DELIVERY,
        Arc::new(PoolObservationDelivery::new(&pool, recordings.clone())),
    );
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
        Arc::clone(&daemon.db),
        Arc::new(DaemonMirrors::new(root.join("mirrors"), MirrorFilter::None)),
        settings,
    ));
    let source = Arc::new(ServerRepositorySet::new(Arc::clone(&daemon.db), None));
    let service =
        FetcherService::new(Arc::clone(&fetcher), source, fetcher_config).expect("service");
    let sessions: Arc<dyn SessionStore> = store.clone();
    let detector = PeriodicMergeDetector::new(
        Arc::clone(&daemon.db),
        daemon.badge_store_pool().clone(),
        sessions,
        Arc::clone(&service),
        DeploymentMode::SingleUser,
        delivery,
        DetectorSettings::default(),
    );
    let remote = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register checkout")
        .remote_id;
    fetcher.run_round(ORG, &remote).await.expect("round");
    let first = detector.pass().await.expect("pass");
    log.line(format!("before the merge: {first:?}"));
    assert_eq!(
        (first.watched, first.merges.len()),
        (1, 0),
        "{}",
        log.hint()
    );

    // alpha-down goes down for good.
    let _ = down.send(());
    down_thread.join().expect("the server's thread");

    // The forge merges the request.
    let maintainer = clone_of(&log, &root, &bare, "maintainer");
    git(&log, &maintainer, &["fetch", "-q", "origin"]);
    git(
        &log,
        &maintainer,
        &["merge", "-q", "--no-ff", "-m", "Merge", "origin/feature/91"],
    );
    git(&log, &maintainer, &["push", "-q", "origin", "HEAD:main"]);
    fetcher.run_round(ORG, &remote).await.expect("round");

    let report = detector.pass().await.expect("pass");
    log.line(format!("after the merge: {report:?}"));
    assert_eq!(report.merges.len(), 1, "{}", log.hint());
    assert_eq!(
        report.delivered_to,
        BTreeMap::from([("servers.beta".to_string(), 1)]),
        "beta, which holds the session, receives it although alpha-down fails first; {}",
        log.hint()
    );
    assert_eq!(
        report.pending_by_target,
        BTreeMap::from([("servers.alpha-down".to_string(), 1)]),
        "alpha-down's observation waits for it; {}",
        log.hint()
    );
    assert_eq!(row_status(&beta).await, BadgePullRequestStatus::Merged);
    assert_eq!(
        row_status(&gamma).await,
        BadgePullRequestStatus::Opened,
        "gamma never held the session and receives nothing"
    );

    // A later pass retries only alpha-down; gamma still receives nothing.
    let again = detector.pass().await.expect("pass");
    log.line(format!("retry: {again:?}"));
    assert!(again.delivered_to.is_empty(), "{again:?}");
    assert_eq!(
        again.pending_by_target,
        BTreeMap::from([("servers.alpha-down".to_string(), 1)])
    );
    assert_eq!(row_status(&gamma).await, BadgePullRequestStatus::Opened);

    upstream.shutdown();
    pool.shutdown();
}

/// A unique id without a UUID dependency.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}
