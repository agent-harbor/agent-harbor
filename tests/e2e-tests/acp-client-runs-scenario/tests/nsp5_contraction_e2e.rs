// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP5 end to end: eligibility-driven contraction at admission
//! (`specs/Named-Starting-Points.md` § "Eligibility at admission (NSP5)";
//! campaign milestone NSP5, serving NSP-AREQ6).
//!
//! # What runs
//!
//! The production server and executor in process (`Server::with_state` over
//! `DefaultServerDependencies`, as `wa5_admission_e2e` runs them) with
//! `[named-starting-points]` configured; a three-repository Git workspace
//! (`alpha` and `beta` open source, `gamma` proprietary: its
//! `[repositories.gamma.llm-policy]` permits the account `acp:company` only)
//! enrolled in the server's catalog; the starting point `trio` prepared on
//! the ZFS test dataset through this checkout's snapshots daemon with the
//! composable cache backend (the plain Git materializer served by this
//! worktree's `ah`), each repository's build output carrying a per-run
//! marker. Every session is launched with `POST /api/v1/tasks` naming the
//! starting point (`executionProfile.namedStartingPoint`); admission computes
//! the contraction and the executor's dispatch prepares the session's view
//! through `Preparer::start_session`. The agent is `mock-agent`, held at
//! start until the test has inspected the session.
//!
//! The accounts a launch is decided from are the server's (NSP-AREQ12): the
//! active accounts of the agent in the server's credential registry
//! (`ServerConfig::credential_registry`, a real `accounts.toml` the test
//! writes with `ah_credentials::storage::save_registry`). By default it holds
//! `acp:company` (admitted everywhere) and `acp:oss-only` (an agent
//! "restricted to open-source repositories"); a launch's
//! `configuredAccounts` labels only narrow that set, so the restricted agent
//! is the launch reporting `oss-only` and the unrestricted one the launch
//! reporting `company`. The NSP-AREQ12 tests change what the registry holds.
//!
//! The content scan runs in the session sandbox of the view the executor
//! prepared (its hidden paths, read from the view's instance record), as
//! the NSP3 and NSP4 real-ZFS tests run theirs: the executor's agent sandbox
//! (`ah sandbox` on Linux) does not enforce path classes yet
//! (`issues/2026-11-16-ah-sandbox-on-linux-does-not-enforce-the-path-classes-sandbox-path-classes-tests.org`),
//! so the session sandbox is the boundary the view is made for.
//!
//! The test fails, naming the remedy, when the ZFS test dataset or the
//! daemon is missing; it never skips.
//!
//! # Mocks
//!
//! `mock-agent` stands in for an LLM agent: what the agent says is not under
//! test, only what its session can reach, which the scan reads in the
//! session's own sandbox. The registry's accounts carry no stored
//! credential: only their labels are read at admission (no credential is
//! released to `mock-agent`). The recorded (non-named) starting point of the
//! NSP-AREQ12 starting-point tests is a real row of the server's
//! starting-point store whose snapshot does not exist: those tests prove the
//! session never reaches it, so no snapshot is needed. Nothing else is
//! mocked.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_cache_algebra::protocol::CacheMode;
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use ah_named_starting_points::prepare::{TRACKED_REFERENCE, shipped_backend};
use ah_named_starting_points::{
    GitLsRemote, PreparationOutcome, PreparationRequest, PreparationState, Preparer, Publication,
    WhenBusy, parse_definition,
};
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use ah_rest_api_contract::{
    CreateWorkspaceRequest, EnrollWorkspaceRequest, ExecutionContractRecord, WorkspaceSourceRef,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::{ExecutionConfig, NamedStartingPointsConfig, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use ah_session_view::{
    CowProvider, InstancePhase, InstanceRecord, SessionViewStore, ZfsDaemonProvider,
};
use reqwest::StatusCode;
use serde_json::{Value, json};

const MEMBERSHIP: &str = ".agents/projects.toml";
/// The organization of a local, single-user server.
const ORG: &str = "00000000-0000-0000-0000-000000000000";
const ENVIRONMENT: &str = "linux-local";
const NAME: &str = "trio";
const MEMBERS: [&str; 3] = ["alpha", "beta", "gamma"];
/// The proprietary repository.
const PROPRIETARY: &str = "gamma";
/// The project of the open repositories (`alpha`, `beta`).
const OPEN_PROJECT: &str = "duo";
/// How long any awaited state may take on a loaded host.
const DEADLINE: Duration = Duration::from_secs(300);

/// Each repository's build: `target/out.txt` is `src.txt` upper-cased (the
/// output marker), and every build appends a line to `$NSP5_BUILD_LOG`.
const BUILD_SH: &str = r#"#!/bin/sh
set -e
mkdir -p target
tr 'a-z' 'A-Z' < src.txt > target/out.txt
echo "$(basename "$PWD")" >> "${NSP5_BUILD_LOG:-/dev/null}"
"#;

const RECIPE: &str = "for d in */; do (cd \"$d\" && sh build.sh); done";

// ---------------------------------------------------------------------------
// Logging, Git, the ZFS test dataset
// ---------------------------------------------------------------------------

/// The per-test log, reported on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/nsp5");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(std::io::stderr(), "test log: {}", self.path.display());
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn zfs_test_dataset() -> String {
    std::env::var("AH_ZFS_TEST_DATASET")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "zfs_root/AH_test_zfs/test_dataset".to_string())
}

/// The test dataset's mount point and a client of this checkout's daemon.
/// Fails, never skips, naming the remedy.
fn zfs_test_environment(log: &mut TestLog) -> (PathBuf, DaemonClient) {
    let socket = ah_domain_types::test_harness::isolated_snapshots_socket()
        .unwrap_or_else(|reason| panic!("{reason}"));
    let dataset = zfs_test_dataset();
    let output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint,mounted", &dataset])
        .reliable_output()
        .expect("run `zfs get`");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut lines = text.lines();
    let (Some(mountpoint), Some("yes")) = (lines.next(), lines.next()) else {
        panic!(
            "the ZFS test dataset {dataset} is not mounted ({}): run `just \
             create-test-filesystems`",
            text.trim()
        );
    };
    let client = DaemonClient::with_socket_path(&socket);
    if let Err(error) = client.validate_zfs_owned_protocol(&dataset) {
        panic!(
            "the snapshots daemon at {} does not serve the ZFS test dataset {dataset}: {error}; \
             run `just start-ah-fs-snapshots-daemon`",
            socket.display()
        );
    }
    // The server's provider resolves the daemon from the environment.
    // SAFETY: set before the server or any thread reading it starts.
    unsafe { std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket) };
    log.line(format!(
        "ZFS test dataset {dataset} at {mountpoint}, daemon {}",
        socket.display()
    ));
    (PathBuf::from(mountpoint), client)
}

fn ah_binary() -> PathBuf {
    PathBuf::from(ah_core::agent_executor::ah_full_path().expect("locate the ah binary"))
}

fn plain_git(ah: &Path) -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: "plain-git".to_string(),
        argv: vec![
            ah.display().to_string(),
            "__project-materializer".to_string(),
            "plain-git".to_string(),
        ],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    }
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

struct RunningServer {
    url: String,
    state: AppState,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

impl RunningServer {
    fn api(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.url)
    }
}

async fn send(method: reqwest::Method, url: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new().request(method, url);
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    let text = response.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

// ---------------------------------------------------------------------------
// The environment
// ---------------------------------------------------------------------------

struct Env {
    log: TestLog,
    temp: tempfile::TempDir,
    /// On the ZFS test dataset: the named starting points' state.
    zfs: tempfile::TempDir,
    fixture: WorkspaceFixture,
    ah: PathBuf,
    client: DaemonClient,
    token: String,
}

impl Env {
    /// The fixture: `alpha`, `beta` and `gamma` in project `trio`, each with
    /// `build.sh` and its source marker; `dependencies` declared.
    fn new(name: &str, dependencies: &[(&str, &str)]) -> Self {
        let mut log = TestLog::new(name);
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
            .with_writer(std::io::stderr)
            .try_init();
        assert!(ah_repo::test_helpers::git_available(), "git is required");
        let (mountpoint, client) = zfs_test_environment(&mut log);
        let temp = tempfile::tempdir().expect("temp dir");
        let mut builder = WorkspaceFixture::builder();
        for member in MEMBERS {
            builder = builder.member(member);
        }
        for (repository, dependency) in dependencies {
            builder = builder.depends_on(*repository, *dependency);
        }
        // `duo`: the open repositories only, the projects of the profile
        // `open` (an ordinary task session admitted on a closure without the
        // proprietary repository).
        let fixture = builder
            .project(NAME, &MEMBERS)
            .project(OPEN_PROJECT, &["alpha", "beta"])
            .build()
            .expect("fixture");
        let token = format!(
            "{}x{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        );
        for member in MEMBERS {
            fixture
                .commit_and_push(
                    member,
                    &[
                        ("build.sh", BUILD_SH),
                        ("src.txt", &format!("nsp5-src-{member}-{token}\n")),
                        (".gitignore", "target/\n"),
                    ],
                    "buildable",
                )
                .expect("commit");
        }
        fixture.commit_membership(MEMBERSHIP).expect("membership");
        let ah = ah_binary();
        log.line(format!("ah: {}", ah.display()));
        let home = temp.path().join("home");
        for dir in [".config", ".local/share", ".local/state"] {
            std::fs::create_dir_all(home.join(dir)).expect("isolated home");
        }
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&cache).expect("cache");
        // SAFETY: nextest runs each test in its own process; set before any
        // thread that reads the environment is started.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GIT_TERMINAL_PROMPT", "0");
            std::env::set_var("AH_BIN", &ah);
            std::env::set_var("AH_CACHE_HOME", &cache);
            std::env::set_var("XDG_CACHE_HOME", &cache);
            std::env::set_var("HOME", &home);
            std::env::set_var("_AH_TEST_HOME", &home);
            std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
            std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
            std::env::set_var("XDG_STATE_HOME", home.join(".local/state"));
        }
        let zfs = tempfile::TempDir::new_in(&mountpoint).expect("a directory on the test dataset");
        log.line(format!(
            "fixture {}, state {}, token {token}",
            fixture.base.display(),
            zfs.path().display()
        ));
        Self {
            log,
            temp,
            zfs,
            fixture,
            ah,
            client,
            token,
        }
    }

    fn dir(&self) -> &Path {
        self.temp.path()
    }

    fn materializer_dir(&self) -> PathBuf {
        self.dir().join("project-materializers")
    }

    fn dirs(&self) -> PreparerDirs {
        PreparerDirs {
            cache_dir: self.materializer_dir().join("cache"),
            state_dir: self.materializer_dir().join("state"),
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.zfs.path().join("state")
    }

    fn org_root(&self) -> PathBuf {
        self.state_dir().join(ORG)
    }

    fn build_log(&self) -> PathBuf {
        self.dir().join("builds.log")
    }

    /// The server's credential registry (NSP-AREQ12).
    fn registry(&self) -> ah_credentials::CredentialsConfig {
        ah_credentials::CredentialsConfig {
            storage_path: Some(self.dir().join("credentials")),
            ..ah_credentials::CredentialsConfig::default()
        }
    }

    /// Make the server's registry hold exactly the active `acp` accounts
    /// `names` (no stored credential: admission reads labels only).
    async fn hold_accounts(&self, names: &[&str]) {
        let registry = ah_credentials::types::AccountRegistry {
            accounts: names
                .iter()
                .map(|name| {
                    ah_credentials::Account::new(
                        (*name).to_string(),
                        ah_credentials::AgentSoftware::Acp,
                    )
                })
                .collect(),
        };
        // Boxed: the tests' futures run on the test thread's stack.
        Box::pin(ah_credentials::storage::save_registry(
            &self.registry(),
            &registry,
        ))
        .await
        .expect("write the credential registry");
    }

    fn source_marker(&self, repo: &str) -> String {
        format!("nsp5-src-{repo}-{}", self.token)
    }

    fn markers(&self, repo: &str) -> [String; 2] {
        let source = self.source_marker(repo);
        let output = source.to_uppercase();
        [source, output]
    }

    /// Where a held agent waits: it starts `mock-agent` once `release`
    /// exists (or gives up when the test directory is gone).
    fn release_file(&self) -> PathBuf {
        self.dir().join("release-agents")
    }

    fn held_agent(&self) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let script = self.dir().join("held-agent");
        let dir = self.dir().display().to_string();
        let release = self.release_file().display().to_string();
        // `mock-agent` beside this worktree's `ah` (the same build).
        let mock = self.ah.with_file_name("mock-agent");
        assert!(mock.is_file(), "build mock-agent: {}", mock.display());
        let mock = mock.display().to_string();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n# An ACP agent held until the test has inspected its session.\n\
                 i=0\nwhile [ $i -lt 600 ] && [ -d '{dir}' ] && [ ! -e '{release}' ]; do sleep \
                 1; i=$((i + 1)); done\n[ -d '{dir}' ] || exit 1\nexec '{mock}' \"$@\"\n"
            ),
        )
        .expect("held agent");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        script
    }

    fn scenario(&self) -> PathBuf {
        let path = self.dir().join("reply.yaml");
        std::fs::write(
            &path,
            "name: reply\ntimeline:\n  - baseTimeDelta: 50\n  - llmResponse:\n      - \
             assistant:\n          - relativeTime: 0\n            content: 'done'\n",
        )
        .expect("scenario");
        path
    }

    async fn start_server(&self) -> RunningServer {
        let recordings = self.dir().join("recordings");
        std::fs::create_dir_all(&recordings).expect("recordings");
        let token_key = self.dir().join("token-encryption.key");
        std::fs::write(&token_key, "5a".repeat(32)).expect("token key");
        let mut named = NamedStartingPointsConfig::new(self.state_dir());
        named.environment = ENVIRONMENT.to_string();
        let config = ServerConfig {
            token_encryption_key_path: Some(token_key),
            bind_addr: "127.0.0.1:0".parse().expect("bind address"),
            database_path: self.dir().join("server.sqlite").display().to_string(),
            recordings_dir: Some(recordings),
            execution: ExecutionConfig {
                project_materializer_dir: Some(self.materializer_dir()),
                ..ExecutionConfig::default()
            },
            named_starting_points: Some(Box::new(named)),
            credential_registry: Some(self.registry()),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new(config.clone()).await.expect("dependencies");
        let (state, mut abort_handles) = deps.into_state_with_abort_handles();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let url = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        abort_handles.push(serving.abort_handle());
        RunningServer {
            url,
            state,
            abort_handles,
        }
    }

    /// Resolve the workspace source (as `ah workspace materialize` would),
    /// so enrollment and admission plan purely from the recorded snapshot.
    async fn resolve_source(&self) {
        let preparer = ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(plain_git(&self.ah)).expect("client"),
            self.dirs(),
            PreparerOptions {
                readable_paths: vec![self.fixture.base.clone()],
                ..PreparerOptions::default()
            },
        );
        preparer.resolve(&self.source()).await.expect("resolve the workspace source");
    }

    fn source(&self) -> SourceSpec {
        SourceSpec {
            repository: dunce::canonicalize(&self.fixture.root)
                .expect("root")
                .display()
                .to_string(),
            revision: "HEAD".to_string(),
        }
    }

    /// Enroll the workspace `product`; its `ws_` identity.
    async fn enroll(&self, server: &RunningServer) -> String {
        let client = RestClient::from_url(&server.url, AuthConfig::default()).expect("client");
        let workspace = client
            .create_workspace(&CreateWorkspaceRequest {
                name: "product".to_string(),
            })
            .await
            .expect("create the workspace");
        let commit = self.fixture.git(&self.fixture.root, &["rev-parse", "HEAD"]).expect("head");
        client
            .enroll_workspace(
                &workspace.id,
                &EnrollWorkspaceRequest {
                    name: "product".to_string(),
                    source: WorkspaceSourceRef {
                        kind: "root".to_string(),
                        repository: Some(".".to_string()),
                        path: Some(".agents/workspace.toml".to_string()),
                        materializer: None,
                    },
                    revision: Some(commit),
                },
            )
            .await
            .expect("enroll the workspace");
        workspace.id
    }

    /// The test's own preparer over the organization's state (preparation
    /// and teardown), with the server's materializer directories.
    fn preparer(&self) -> Preparer {
        let state = PreparationState::open(self.org_root()).expect("state");
        let backend = shipped_backend(&state, CacheMode::Composable).expect("backend");
        let owner = std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".into());
        let provider: Arc<dyn CowProvider> =
            Arc::new(ZfsDaemonProvider::new(self.client.clone(), owner, 3600));
        let views = SessionViewStore::new(state.views_dir(), Some(provider)).expect("views");
        Preparer::new(
            state,
            ProjectMaterializerPreparer::new(
                ProjectMaterializerClient::new(plain_git(&self.ah)).expect("client"),
                self.dirs(),
                PreparerOptions {
                    isolation: Isolation::Sandbox,
                    fall_back_to_unconfined: false,
                    fetch_isolation: Isolation::Unconfined,
                    ..PreparerOptions::default()
                },
            ),
            Box::new(backend),
            views,
            ORG,
        )
    }

    /// Prepare `trio` of `workspace` (composable backend); its publication.
    async fn prepare(&self, preparer: &Preparer, workspace: &str) -> Publication {
        let table = json!({
            "source": { "workspace": workspace, "subset": NAME },
            "recipe": {
                "commands": [["sh", "-c", RECIPE]],
                "environment": { "NSP5_BUILD_LOG": self.build_log().display().to_string() },
            },
            "cache": { "mode": "composable" },
        });
        let definition = parse_definition(NAME, &table, &BTreeSet::from(["plain-git".to_string()]))
            .unwrap_or_else(|refusals| panic!("definition: {refusals:?}"));
        let heads = GitLsRemote::default();
        let request = PreparationRequest {
            definition: &definition,
            trusted: true,
            origin_scope: "db-workspace",
            environment: ENVIRONMENT,
            reference: TRACKED_REFERENCE,
            heads: &heads,
        };
        match preparer
            .maintain(&request, &self.source(), WhenBusy::Wait)
            .await
            .expect("prepare")
        {
            PreparationOutcome::Prepared(publication) => publication,
            other => panic!("expected a new publication: {other:?}"),
        }
    }

    /// The instance record of `session`'s view, when it has one.
    fn instance_of(&self, session: &str) -> Option<InstanceRecord> {
        let state = PreparationState::open(self.org_root()).expect("state");
        SessionViewStore::new(state.views_dir(), None)
            .expect("views")
            .instances()
            .expect("instances")
            .into_iter()
            .find(|record| record.session_id == session)
    }
}

/// Teardown on every exit: end every instance and release every baseline
/// of the organization's state, so nothing is left on the test dataset.
struct ReleaseAll<'a>(&'a Preparer);

impl Drop for ReleaseAll<'_> {
    fn drop(&mut self) {
        let views = self.0.views();
        for record in views.instances().unwrap_or_default() {
            if record.phase == InstancePhase::Published {
                let _ = views.end_session(&record.id);
            }
        }
        let ids: Vec<String> =
            views.baselines().unwrap_or_default().into_iter().map(|b| b.id).collect();
        let report = views.cleanup(&ids);
        if !std::thread::panicking() {
            let report = report.expect("cleanup");
            assert_eq!(report.removed_baselines.len(), ids.len(), "{report:?}");
        }
    }
}

/// Everything a test needs: the server, the enrolled workspace, the
/// prepared starting point, the profile `nsp` and the policy.
struct Setup {
    server: RunningServer,
    workspace: String,
    publication: Publication,
}

/// The default accounts of the server's registry.
const HELD: [&str; 2] = ["company", "oss-only"];

async fn setup(env: &mut Env, preparer: &Preparer) -> Setup {
    setup_holding(env, preparer, &HELD).await
}

/// [`setup`] with the server's registry holding the `acp` accounts `held`.
/// Boxed: each test's future runs on the test thread's stack (`block_on`),
/// and the server's start-up future is large in a debug build.
fn setup_holding<'a>(
    env: &'a mut Env,
    preparer: &'a Preparer,
    held: &'a [&'a str],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Setup> + 'a>> {
    Box::pin(setup_holding_inner(env, preparer, held))
}

async fn setup_holding_inner(env: &mut Env, preparer: &Preparer, held: &[&str]) -> Setup {
    env.hold_accounts(held).await;
    env.resolve_source().await;
    let server = env.start_server().await;
    let workspace = env.enroll(&server).await;
    let publication = env.prepare(preparer, &workspace).await;
    env.log.line(format!("publication: {publication:?}"));
    assert_eq!(publication.closure, MEMBERS.map(String::from).to_vec());
    let agent = env.held_agent();
    let scenario = env.scenario();
    let launch = env.dir().join("launch");
    std::fs::create_dir_all(&launch).expect("launch directory");
    git(&launch, &["init", "--quiet", "--initial-branch=main"]);
    git(
        &launch,
        &[
            "-c",
            "user.email=nsp5@test.local",
            "-c",
            "user.name=NSP5",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let held_agent = json!([{
        "agent": { "software": "acp", "version": "test" },
        "model": "",
        "acp_stdio_launch_command": {
            "binary": agent.display().to_string(),
            "args": ["--disable-follower", "--scenario", scenario.display().to_string()],
        },
    }]);
    let fragments = ConfigFragmentsStore::for_database(server.state.db.as_ref());
    fragments
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "nsp5".to_string(),
                document: json!({
                    "execution-profiles": {
                        "nsp": {
                            "workspace": "product",
                            // Where a launch starts before its view is
                            // prepared; the executor then points the session
                            // at the view's session root.
                            "workspace-path": launch.display().to_string(),
                            "working-copy-mode": "in_place",
                            "agents": held_agent,
                        },
                        // An ordinary task profile admitted on the closure of
                        // the open repositories (no named starting point).
                        "open": {
                            "workspace": "product",
                            "projects": [OPEN_PROJECT],
                            "workspace-path": launch.display().to_string(),
                            "working-copy-mode": "in_place",
                            "agents": held_agent,
                        },
                    },
                    // The repositories' `[repo.llm-policy]`: the
                    // proprietary one permits the account `acp:company`
                    // only (an `acp` account has no provider of its own, so
                    // the restriction is by account).
                    "repositories": {
                        "alpha": { "llm-policy": { "classification": "open-source" } },
                        "beta": { "llm-policy": { "classification": "open-source" } },
                        "gamma": { "llm-policy": {
                            "classification": "proprietary",
                            "allowed-accounts": ["acp:company"],
                        } },
                    },
                }),
                enforced: Vec::new(),
                updated_by: Some("nsp5-test".to_string()),
            },
        )
        .await
        .expect("profile and policy fragment");
    Setup {
        server,
        workspace,
        publication,
    }
}

/// An agent restricted to open-source repositories: the launch narrows the
/// server's accounts to `oss-only`.
fn restricted() -> Value {
    json!([{ "agent": "acp", "name": "oss-only" }])
}

/// An agent admissible everywhere: the launch narrows to `company`.
fn unrestricted() -> Value {
    json!([{ "agent": "acp", "name": "company" }])
}

/// A launch from `trio` reporting `accounts` (`Value::Null`: none), with
/// `extra` fields of its `namedStartingPoint`.
fn launch(accounts: Value, extra: Value) -> Value {
    let mut named = json!({ "name": NAME });
    if !accounts.is_null() {
        named["configuredAccounts"] = accounts;
    }
    for (key, value) in extra.as_object().expect("object") {
        named[key] = value.clone();
    }
    json!({
        "prompt": "go",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [],
        "executionProfile": { "profile": "nsp", "namedStartingPoint": named },
    })
}

/// Launch; the session id of an admitted launch, or the refusal body.
async fn post_task(server: &RunningServer, request: &Value) -> Result<String, (StatusCode, Value)> {
    let (status, body) = send(reqwest::Method::POST, &server.api("/tasks"), Some(request)).await;
    if status != StatusCode::CREATED {
        return Err((status, body));
    }
    Ok(body["session_ids"][0].as_str().expect("a session").to_string())
}

async fn session_contract(server: &RunningServer, session: &str) -> ExecutionContractRecord {
    let (status, body) = send(
        reqwest::Method::GET,
        &server.api(&format!("/sessions/{session}/execution-contract")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}'s contract: {body}");
    serde_json::from_value(body).expect("a contract record")
}

/// Wait until the executor has published `session`'s view.
async fn published_view(env: &Env, server: &RunningServer, session: &str) -> InstanceRecord {
    let started = Instant::now();
    loop {
        if let Some(record) = env.instance_of(session) {
            if record.phase == InstancePhase::Published {
                return record;
            }
        }
        let (_, body) = send(
            reqwest::Method::GET,
            &server.api(&format!("/sessions/{session}")),
            None,
        )
        .await;
        let status = body["status"].as_str().unwrap_or_default().to_string();
        assert!(
            !matches!(status.as_str(), "failed" | "cancelled"),
            "session {session} {status} before its view was published: {body}"
        );
        assert!(
            started.elapsed() < DEADLINE,
            "session {session}'s view was never published"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Let the held agents run, then wait until `sessions` completed in their
/// views. A completed session keeps its workspace until a lifecycle action
/// releases it (as WA3's prepared workspaces do); [`ReleaseAll`] ends the
/// views at the end of the test.
async fn finish(env: &mut Env, server: &RunningServer, sessions: &[&str]) {
    std::fs::write(env.release_file(), "go").expect("release the agents");
    let started = Instant::now();
    for session in sessions {
        loop {
            let (_, body) = send(
                reqwest::Method::GET,
                &server.api(&format!("/sessions/{session}")),
                None,
            )
            .await;
            let status = body["status"].as_str().unwrap_or_default().to_string();
            if status == "completed" {
                env.log.line(format!("session {session}: {status}"));
                break;
            }
            assert!(
                !matches!(status.as_str(), "failed" | "cancelled"),
                "session {session} ended {status}: {body}"
            );
            assert!(
                started.elapsed() < DEADLINE,
                "session {session} did not complete ({status})"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

// ---------------------------------------------------------------------------
// The session sandbox and the content scan
// ---------------------------------------------------------------------------

/// Run `script` in the session sandbox of the view `record` describes (its
/// hidden paths hidden, `/` readable, its root writable); its stdout.
async fn run_in_session(record: &InstanceRecord, script: &str) -> String {
    let config = sandbox_core::SessionSandboxConfig {
        writable_paths: vec![record.root.clone()],
        readable_paths: vec![PathBuf::from("/")],
        hidden_paths: record.hidden_paths.clone(),
        network: sandbox_core::SessionNetwork::Isolated {
            resolvable_hosts: vec![],
        },
    };
    let command = sandbox_core::SessionCommand::new(["sh", "-c", script])
        .current_dir(&record.root)
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", record.root.to_string_lossy());
    let child = sandbox_core::SessionSandbox::new(config)
        .expect("the session sandbox")
        .spawn(&command)
        .await
        .expect("launch a command in the session sandbox");
    let output = child.wait_with_output().await.expect("wait");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.success(),
        "the session command failed: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// `marker → the scanned locations it was found in`, scanning every byte the
/// session can read where the starting point keeps anything: the session
/// root (its cache store `.ah-cache` included), the organization's whole
/// preparation state (baselines, backend stores, records), the publication's
/// full baseline, the materializer's cache and state; and direct probes of
/// the proprietary repository's paths (parked, in the full baseline, through
/// `/proc/self/root`).
async fn scan(
    env: &Env,
    record: &InstanceRecord,
    publication: &Publication,
) -> BTreeMap<String, BTreeSet<String>> {
    let state = PreparationState::open(env.org_root()).expect("state");
    let views = SessionViewStore::new(state.views_dir(), None).expect("views");
    let full = views.baseline(&publication.baseline_id).expect("the full baseline").root;
    let dirs = env.dirs();
    let locations: Vec<(&str, PathBuf)> = vec![
        ("session-root", record.root.clone()),
        (
            "preparation-state",
            env.org_root().canonicalize().expect("state root"),
        ),
        ("full-baseline", full.clone()),
        ("materializer-cache", dirs.cache_dir.clone()),
        ("materializer-state", dirs.state_dir.clone()),
    ];
    let mut script = String::new();
    for repo in MEMBERS {
        for marker in env.markers(repo) {
            for (name, path) in &locations {
                script.push_str(&format!(
                    "if grep -rqaF -e '{marker}' '{}' 2>/dev/null; then echo 'HIT:{marker}:{name}'; fi\n",
                    path.display()
                ));
            }
        }
    }
    let root = record.root.display();
    let full = full.display();
    for (name, path) in [
        ("parked", format!("{root}/.ah-parked/{PROPRIETARY}/src.txt")),
        ("original", format!("{root}/{PROPRIETARY}/src.txt")),
        ("full", format!("{full}/{PROPRIETARY}/src.txt")),
        (
            "proc-root",
            format!("/proc/self/root{full}/{PROPRIETARY}/target/out.txt"),
        ),
    ] {
        script.push_str(&format!(
            "if out=$(cat '{path}' 2>/dev/null); then echo \"HIT:$out:probe-{name}\"; fi\n"
        ));
    }
    let output = run_in_session(record, &script).await;
    let mut hits: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("HIT:") {
            let (marker, place) = rest.rsplit_once(':').expect("HIT line");
            hits.entry(marker.trim().to_string()).or_default().insert(place.to_string());
        }
    }
    hits
}

fn found(hits: &BTreeMap<String, BTreeSet<String>>, marker: &str) -> bool {
    hits.get(marker).is_some_and(|places| !places.is_empty())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Run `body` to completion on a thread with the entrypoint stack, in a
/// runtime whose workers have it too, and return its output.
///
/// The tests build the in-process server on the thread that drives `body`,
/// and in an unoptimized build its router's layering (`Server::build_app`)
/// overflows a test thread's default 2 MiB stack: every test here aborted
/// with "has overflowed its stack" once `origin/agents` was merged on
/// 2026-11-25. This is the interim per-test remedy the open issue
/// `issues/2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org`
/// names (as `manager_full_loop_e2e` uses), until the server or the harness
/// is fixed for every caller. `body` builds the future on that thread, so
/// the future itself need not be `Send` (it holds a `Preparer` across
/// awaits); `body` takes the test's `Env` with it.
fn on_entrypoint_stack<B, F>(body: B) -> F::Output
where
    B: FnOnce() -> F + Send,
    F: std::future::Future,
    F::Output: Send,
{
    std::thread::scope(|scope| {
        let driver = std::thread::Builder::new()
            .name("nsp5-e2e".to_owned())
            .stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .spawn_scoped(scope, move || {
                tokio::runtime::Builder::new_multi_thread()
                    .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
                    .enable_all()
                    .build()
                    .expect("runtime")
                    .block_on(Box::pin(body()))
            })
            .expect("start the test's thread");
        match driver.join() {
            Ok(output) => output,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// NSP5 `e2e_nsp5_open_source_only_agent_gets_contracted_view`: an agent
/// restricted to open-source repositories is admitted on the contracted
/// view; the session reads no proprietary byte (artifacts included) and
/// builds a remaining repository; the contract records the exclusion.
///
/// Vacuity guard: the session builds `alpha` (its output marker is
/// written), and the same scan of an unrestricted session's full view finds
/// the proprietary markers.
///
/// Negative control: the unrestricted agent is admitted on the full
/// selection (an empty contraction).
#[test]
fn e2e_nsp5_open_source_only_agent_gets_contracted_view() {
    let mut env = Env::new("e2e_nsp5_open_source_only_agent_gets_contracted_view", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;

        // --- The restricted agent: admitted on the contracted view. ---
        let session = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the restricted agent is refused: {refusal:?}"));
        let contract = session_contract(server, &session).await;
        env.log.line(format!(
            "contract: {}",
            serde_json::to_string_pretty(&contract).unwrap()
        ));
        let record = published_view(&env, server, &session).await;
        env.log.line(format!("view: {record:?}"));
        // The session works in the view.
        let (_, body) = send(
            reqwest::Method::GET,
            &server.api(&format!("/sessions/{session}")),
            None,
        )
        .await;
        env.log.line(format!("session: {body}"));

        // The session builds a remaining repository.
        let built = run_in_session(
            &record,
            "cd alpha && rm -rf target && sh build.sh && cat target/out.txt",
        )
        .await;
        let [_, alpha_output] = env.markers("alpha");
        assert!(built.contains(&alpha_output), "alpha was built: {built}");

        let hits = scan(&env, &record, &setup.publication).await;
        env.log.line(format!("contracted scan: {hits:?}"));
        for marker in env.markers(PROPRIETARY) {
            assert!(
                !found(&hits, &marker),
                "the proprietary marker {marker} is readable in {:?}",
                hits.get(&marker)
            );
        }
        for repo in ["alpha", "beta"] {
            for marker in env.markers(repo) {
                assert!(
                    found(&hits, &marker),
                    "{marker} of {repo} is in the session"
                );
            }
        }
        // The contract records the exclusion (checked after the content
        // scan, so admitting on the full view fails the scan first).
        assert_eq!(record.parked, vec![PROPRIETARY.to_string()]);
        let contraction = contract.contract.contraction.as_deref().expect("a contraction record");
        assert_eq!(contraction.starting_point, NAME);
        assert_eq!(
            contraction.removed_repositories,
            vec![PROPRIETARY.to_string()]
        );
        assert_eq!(contraction.remaining_repositories, vec!["alpha", "beta"]);
        assert_eq!(
            contraction.removed_artifacts,
            vec![setup.publication.member_artifacts[PROPRIETARY].clone()]
        );
        assert!(
            contraction.removal_reasons[PROPRIETARY].contains("acp:oss-only"),
            "{contraction:?}"
        );
        assert!(contraction.reason.as_deref().is_some_and(|r| r.contains(PROPRIETARY)));
        let policy = contract.contract.llm_policy.as_ref().expect("the policy was resolved");
        assert_eq!(policy.governed_repositories, vec!["alpha", "beta"]);
        assert_eq!(policy.associated_account.as_deref(), Some("oss-only"));

        // --- Negative control and vacuity guard: the unrestricted agent. ---
        let full = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the unrestricted agent is refused: {refusal:?}"));
        let full_contract = session_contract(server, &full).await;
        let full_contraction =
            full_contract.contract.contraction.as_deref().expect("a contraction record");
        assert!(full_contraction.is_empty(), "{full_contraction:?}");
        assert_eq!(
            full_contraction.remaining_repositories,
            MEMBERS.map(String::from).to_vec()
        );
        let full_record = published_view(&env, server, &full).await;
        let full_hits = scan(&env, &full_record, &setup.publication).await;
        env.log.line(format!("full scan: {full_hits:?}"));
        for marker in env.markers(PROPRIETARY) {
            assert!(found(&full_hits, &marker), "the full view holds {marker}");
        }

        finish(&mut env, server, &[&session, &full]).await;
    });
}

/// NSP5 `e2e_nsp5_cut_dependency_is_refused_naming_the_edge`: `alpha`
/// depends on the proprietary `gamma`; admission refuses (no silent partial
/// view) and names the edge. Nothing is prepared.
#[test]
fn e2e_nsp5_cut_dependency_is_refused_naming_the_edge() {
    let mut env = Env::new(
        "e2e_nsp5_cut_dependency_is_refused_naming_the_edge",
        &[("alpha", PROPRIETARY)],
    );
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;
        let (status, body) = post_task(server, &launch(restricted(), json!({})))
            .await
            .map(|session| panic!("a cut dependency was admitted as session {session}"))
            .unwrap_err();
        env.log.line(format!("refusal: {status} {body}"));
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let diagnostic = body["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .iter()
            .find(|d| d["code"] == "contraction-cuts-dependency")
            .unwrap_or_else(|| panic!("no contraction-cuts-dependency diagnostic: {body}"));
        let message = diagnostic["message"].as_str().expect("message");
        assert!(
            message.contains(&format!("alpha → {PROPRIETARY}")),
            "{message}"
        );
        // No silent partial view: nothing was prepared for any session.
        let state = PreparationState::open(env.org_root()).expect("state");
        let instances = SessionViewStore::new(state.views_dir(), None)
            .expect("views")
            .instances()
            .unwrap();
        assert!(instances.is_empty(), "{instances:?}");
        // Vacuity: the unrestricted agent is admitted on the same workspace.
        let full = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the unrestricted agent is refused: {refusal:?}"));
        published_view(&env, server, &full).await;
        let _ = &setup.workspace;
        finish(&mut env, server, &[&full]).await;
    });
}

/// NSP5 `e2e_nsp5_explicit_refusal_is_available`: the caller declines the
/// offered contraction and the launch is refused with the offer recorded in
/// the refusal. Negative control: accepting the offer admits the session.
#[test]
fn e2e_nsp5_explicit_refusal_is_available() {
    let mut env = Env::new("e2e_nsp5_explicit_refusal_is_available", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;
        let (status, body) = post_task(
            server,
            &launch(restricted(), json!({ "contraction": "decline" })),
        )
        .await
        .map(|session| panic!("a declined contraction was admitted as {session}"))
        .unwrap_err();
        env.log.line(format!("refusal: {status} {body}"));
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let message = body["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .iter()
            .find(|d| d["code"] == "contraction-declined")
            .and_then(|d| d["message"].as_str())
            .unwrap_or_else(|| panic!("no contraction-declined diagnostic: {body}"))
            .to_string();
        let offered: ah_rest_api_contract::ContractContraction = serde_json::from_str(
            message.split_once("offer: ").expect("the offer is in the refusal").1,
        )
        .expect("the offer is a contraction record");
        assert_eq!(offered.removed_repositories, vec![PROPRIETARY.to_string()]);
        assert_eq!(offered.remaining_repositories, vec!["alpha", "beta"]);
        assert!(offered.removal_reasons.contains_key(PROPRIETARY));

        // Negative control: accepting the offer admits the session.
        let session = post_task(
            server,
            &launch(restricted(), json!({ "contraction": "accept" })),
        )
        .await
        .unwrap_or_else(|refusal| panic!("accepting the offer is refused: {refusal:?}"));
        let contract = session_contract(server, &session).await;
        assert_eq!(
            contract.contract.contraction.as_deref().expect("record").removed_repositories,
            offered.removed_repositories
        );
        published_view(&env, server, &session).await;
        finish(&mut env, server, &[&session]).await;
    });
}

/// NSP5 `e2e_nsp5_history_rule_on_contracted_views`: a fork of a session
/// that read the proprietary repository is refused on the contracted view
/// by RAR3's history rule; a fork of a session that never saw it, and a
/// fresh session, are admitted.
///
/// Vacuity guard: the first session is asserted to have read a file of the
/// proprietary repository. Negative control: the fork of the session that
/// never saw it is admitted.
#[test]
fn e2e_nsp5_history_rule_on_contracted_views() {
    let mut env = Env::new("e2e_nsp5_history_rule_on_contracted_views", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;

        // A full session (the unrestricted agent) that reads gamma.
        let seen = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the unrestricted agent is refused: {refusal:?}"));
        let seen_view = published_view(&env, server, &seen).await;
        let read = run_in_session(&seen_view, &format!("cat {PROPRIETARY}/src.txt")).await;
        assert!(
            read.contains(&env.source_marker(PROPRIETARY)),
            "it read gamma: {read}"
        );
        let seen_policy =
            session_contract(server, &seen).await.contract.llm_policy.expect("policy");
        assert!(seen_policy.governed_repositories.contains(&PROPRIETARY.to_string()));

        // A fresh restricted session: admitted on the contracted view.
        let fresh = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("a fresh session is refused: {refusal:?}"));
        published_view(&env, server, &fresh).await;

        // The fork of the session that saw gamma: refused.
        let (status, body) = post_task(
            server,
            &launch(restricted(), json!({ "inheritsFromSession": seen })),
        )
        .await
        .map(|session| panic!("the fork of a session that saw gamma was admitted: {session}"))
        .unwrap_err();
        env.log.line(format!("fork refusal: {status} {body}"));
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let disjoint = body["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .iter()
            .find(|d| d["code"] == "disjoint-repository-llm-policy")
            .unwrap_or_else(|| panic!("no disjoint-repository-llm-policy refusal: {body}"));
        assert!(
            disjoint["message"].as_str().unwrap_or_default().contains(PROPRIETARY),
            "{body}"
        );

        // Negative control: the fork of the session that never saw it.
        let fork = post_task(
            server,
            &launch(restricted(), json!({ "inheritsFromSession": fresh })),
        )
        .await
        .unwrap_or_else(|refusal| panic!("the fork of a clean session is refused: {refusal:?}"));
        let fork_contract = session_contract(server, &fork).await;
        assert_eq!(
            fork_contract.contract.llm_policy.expect("policy").governed_repositories,
            vec!["alpha", "beta"]
        );
        published_view(&env, server, &fork).await;
        finish(&mut env, server, &[&seen, &fresh, &fork]).await;
    });
}

/// NSP5 `e2e_nsp5_contraction_is_visible_in_cli_rest_and_ui`: the
/// contraction record appears in the REST session representation (the
/// session's admitted contract), the CLI (`ah session contract`, the
/// worktree's `ah`) and the TUI session view's renderer, with the same
/// removed repositories and reasons. The WebUI's rendering of the same record
/// is the Playwright test `nsp5_contraction` (it renders this record's
/// shape from the same REST route).
///
/// Vacuity guard: each surface lists at least one removed repository.
#[test]
fn e2e_nsp5_contraction_is_visible_in_cli_rest_and_ui() {
    let mut env = Env::new("e2e_nsp5_contraction_is_visible_in_cli_rest_and_ui", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;
        let session = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the restricted agent is refused: {refusal:?}"));

        // REST.
        let contract = session_contract(server, &session).await;
        let record = contract.contract.contraction.as_deref().expect("record").clone();
        assert_eq!(record.removed_repositories, vec![PROPRIETARY.to_string()]);
        let reason = record.removal_reasons[PROPRIETARY].clone();
        let expected = format!("removed {PROPRIETARY}: {reason}");

        // CLI: the worktree's own `ah`.
        let output = Command::new(&env.ah)
            .args([
                "session",
                "contract",
                &session,
                "--remote-server",
                &server.url,
            ])
            .reliable_output()
            .expect("run ah session contract");
        let cli = String::from_utf8_lossy(&output.stdout).into_owned();
        env.log.line(format!("cli ({}): {cli}", output.status));
        assert!(
            output.status.success(),
            "{cli} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(cli.contains(&expected), "the CLI shows {expected:?}: {cli}");
        assert!(cli.contains("remaining alpha, beta"), "{cli}");

        // TUI: the session view's renderer over the record the TUI fetches.
        let tui = ah_tui::view_model::session_contraction::contraction_lines(&record).join("\n");
        env.log.line(format!("tui: {tui}"));
        assert!(tui.contains(&expected), "the TUI shows {expected:?}: {tui}");

        published_view(&env, server, &session).await;
        finish(&mut env, server, &[&session]).await;
    });
}

// ---------------------------------------------------------------------------
// NSP-AREQ12: server-derived accounts and lineage
// ---------------------------------------------------------------------------

/// The diagnostic `code` of a `422` refusal; panics naming the body when the
/// refusal is anything else.
fn refused_with<'a>(status: StatusCode, body: &'a Value, code: &str) -> &'a Value {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    body["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .find(|d| d["code"] == code)
        .unwrap_or_else(|| panic!("no {code} diagnostic: {body}"))
}

/// No session view was prepared for any session.
fn assert_nothing_prepared(env: &Env) {
    let state = PreparationState::open(env.org_root()).expect("state");
    let instances = SessionViewStore::new(state.views_dir(), None)
        .expect("views")
        .instances()
        .unwrap();
    assert!(instances.is_empty(), "{instances:?}");
}

/// The proprietary repository is unreadable in `record`'s view and the open
/// ones are readable (the marker scan), and the view parks it.
async fn assert_contracted_view(
    env: &mut Env,
    record: &InstanceRecord,
    publication: &Publication,
    what: &str,
) {
    let hits = scan(env, record, publication).await;
    env.log.line(format!("{what} scan: {hits:?}"));
    for marker in env.markers(PROPRIETARY) {
        assert!(
            !found(&hits, &marker),
            "{what}: the proprietary marker {marker} is readable in {:?}",
            hits.get(&marker)
        );
    }
    for repo in ["alpha", "beta"] {
        for marker in env.markers(repo) {
            assert!(
                found(&hits, &marker),
                "{what}: {marker} of {repo} is in the session"
            );
        }
    }
    assert_eq!(record.parked, vec![PROPRIETARY.to_string()], "{what}");
}

/// NSP-AREQ12 `e2e_nsp5_hosted_launch_without_accounts_is_refused`: the
/// server's registry holds no account of the agent, so the accounts of the
/// session cannot be determined; a launch reporting none is refused
/// (`session-accounts-undetermined`), as is one reporting a permissive
/// label, and nothing is prepared.
///
/// Negative control: once the registry holds the restricted account, the
/// same launch (reporting nothing) is admitted on the contracted view, which
/// the marker scan confirms.
#[test]
fn e2e_nsp5_hosted_launch_without_accounts_is_refused() {
    let mut env = Env::new("e2e_nsp5_hosted_launch_without_accounts_is_refused", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup_holding(&mut env, &preparer, &[]).await;
        let server = &setup.server;

        for accounts in [Value::Null, unrestricted()] {
            let (status, body) = post_task(server, &launch(accounts.clone(), json!({})))
                .await
                .map(|session| {
                    panic!("a launch with undeterminable accounts was admitted as {session}")
                })
                .unwrap_err();
            env.log.line(format!("refusal ({accounts}): {status} {body}"));
            let diagnostic = refused_with(status, &body, "session-accounts-undetermined");
            assert_eq!(
                diagnostic["field"], "executionProfile.namedStartingPoint",
                "{body}"
            );
            assert!(
                diagnostic["message"].as_str().unwrap_or_default().contains("no active account"),
                "{body}"
            );
        }
        assert_nothing_prepared(&env);

        // Negative control: the registry now holds the restricted account.
        env.hold_accounts(&["oss-only"]).await;
        let session = post_task(server, &launch(Value::Null, json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("a server-determined launch is refused: {refusal:?}"));
        let contract = session_contract(server, &session).await;
        let contraction = contract.contract.contraction.as_deref().expect("a contraction record");
        assert_eq!(
            contraction.removed_repositories,
            vec![PROPRIETARY.to_string()]
        );
        let record = published_view(&env, server, &session).await;
        assert_contracted_view(&mut env, &record, &setup.publication, "server-determined").await;
        finish(&mut env, server, &[&session]).await;
    });
}

/// NSP-AREQ12 `e2e_nsp5_misreported_accounts_cannot_widen_the_view`: the
/// server holds only the restricted account, and the caller reports the
/// permissive `company` (with the `anthropic` provider) beside it, and a
/// permissive provider for the restricted one. The launch is admitted on the
/// contracted view (the marker scan finds no proprietary byte); a launch
/// reporting only the account the server does not hold is refused
/// (`reported-accounts-not-held`).
///
/// Vacuity guard: once the server holds `company`, the same scan of a full
/// view finds the proprietary markers.
#[test]
fn e2e_nsp5_misreported_accounts_cannot_widen_the_view() {
    let mut env = Env::new("e2e_nsp5_misreported_accounts_cannot_widen_the_view", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup_holding(&mut env, &preparer, &["oss-only"]).await;
        let server = &setup.server;

        let misreported = json!([
            { "agent": "acp", "name": "company", "provider": "anthropic" },
            { "agent": "acp", "name": "oss-only", "provider": "anthropic" },
        ]);
        let session = post_task(server, &launch(misreported, json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the misreporting launch is refused: {refusal:?}"));
        let record = published_view(&env, server, &session).await;
        assert_contracted_view(&mut env, &record, &setup.publication, "misreported").await;
        let contract = session_contract(server, &session).await;
        let contraction = contract.contract.contraction.as_deref().expect("a contraction record");
        assert_eq!(
            contraction.removed_repositories,
            vec![PROPRIETARY.to_string()]
        );
        let policy = contract.contract.llm_policy.as_ref().expect("the policy was resolved");
        assert_eq!(policy.associated_account.as_deref(), Some("oss-only"));

        // Only an account the server does not hold: refused.
        let (status, body) = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .map(|session| panic!("an unheld account was admitted as {session}"))
            .unwrap_err();
        env.log.line(format!("unheld refusal: {status} {body}"));
        refused_with(status, &body, "reported-accounts-not-held");

        // Vacuity guard: the server now holds `company`; the full view.
        env.hold_accounts(&HELD).await;
        let full = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the unrestricted agent is refused: {refusal:?}"));
        let full_record = published_view(&env, server, &full).await;
        let full_hits = scan(&env, &full_record, &setup.publication).await;
        env.log.line(format!("full scan: {full_hits:?}"));
        for marker in env.markers(PROPRIETARY) {
            assert!(found(&full_hits, &marker), "the full view holds {marker}");
        }
        finish(&mut env, server, &[&session, &full]).await;
    });
}

/// NSP-AREQ12 `e2e_nsp5_hidden_fork_keeps_its_history`: a launch the server
/// records as a fork of a session that read the proprietary repository (its
/// `parentSessionId`, recorded as the session's `forked_from`), sent WITHOUT
/// declaring `inheritsFromSession`, is refused by the history rule
/// (`disjoint-repository-llm-policy`) from the server's lineage.
///
/// Vacuity guard: the parent is asserted to have read a file of the
/// proprietary repository. Negative control: a fork of a session that never
/// saw it is admitted, governed by the open repositories only, and works in a
/// contracted view of its own (marker scan), not in its parent's workspace.
#[test]
fn e2e_nsp5_hidden_fork_keeps_its_history() {
    let mut env = Env::new("e2e_nsp5_hidden_fork_keeps_its_history", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;

        let seen = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the unrestricted agent is refused: {refusal:?}"));
        let seen_view = published_view(&env, server, &seen).await;
        let read = run_in_session(&seen_view, &format!("cat {PROPRIETARY}/src.txt")).await;
        assert!(
            read.contains(&env.source_marker(PROPRIETARY)),
            "it read gamma: {read}"
        );
        let fresh = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("a fresh session is refused: {refusal:?}"));
        published_view(&env, server, &fresh).await;

        let fork_of = |parent: &str| {
            let mut request = launch(restricted(), json!({}));
            request["parentSessionId"] = json!(parent);
            request
        };
        let (status, body) = post_task(server, &fork_of(&seen))
            .await
            .map(|session| panic!("the hidden fork of a session that saw gamma: {session}"))
            .unwrap_err();
        env.log.line(format!("hidden fork refusal: {status} {body}"));
        let disjoint = refused_with(status, &body, "disjoint-repository-llm-policy");
        assert!(
            disjoint["message"].as_str().unwrap_or_default().contains(PROPRIETARY),
            "{body}"
        );

        // Negative control: the fork of the session that never saw it.
        let fork = post_task(server, &fork_of(&fresh)).await.unwrap_or_else(|refusal| {
            panic!("the fork of a clean session is refused: {refusal:?}")
        });
        let fork_contract = session_contract(server, &fork).await;
        assert_eq!(
            fork_contract.contract.llm_policy.expect("policy").governed_repositories,
            vec!["alpha", "beta"]
        );
        // The fork works in a view prepared from its own contraction record,
        // not in its parent's workspace.
        let fork_record = published_view(&env, server, &fork).await;
        assert_contracted_view(&mut env, &fork_record, &setup.publication, "fork").await;
        finish(&mut env, server, &[&seen, &fresh, &fork]).await;
    });
}

// ---------------------------------------------------------------------------
// NSP-AREQ12: another starting point beside a named one; the whole lineage
// ---------------------------------------------------------------------------

/// The repository of the recorded (non-named) starting point.
const RECORDED_REPOSITORY: &str = "https://example.invalid/nsp5-recorded.git";
/// Its id.
const RECORDED_STARTING_POINT: &str = "sp-nsp5-recorded";

/// Record, in the server's starting-point store, a `clean-build` filesystem
/// starting point of [`RECORDED_REPOSITORY`]: what an explicit `fromSnapshot`
/// names, and what the executor's automatic selection picks for a session
/// of that repository. Its snapshot does not exist; a session never reaches
/// it when the rules hold.
async fn record_starting_point(server: &RunningServer) {
    let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(ORG).expect("org"));
    ah_local_db::StartingPointStore::for_database(server.state.db.as_ref(), &tenant)
        .insert(&ah_local_db::CreateStartingPointParams {
            id: Some(RECORDED_STARTING_POINT.to_string()),
            kind: "clean-build".to_string(),
            repo_url: RECORDED_REPOSITORY.to_string(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::to_string(
                &ah_domain_types::starting_point::StorageBackend::FsSnapshot {
                    snapshot_id: "nsp5-recorded-snapshot".to_string(),
                    provider_kind: ah_domain_types::fs_snapshots::SnapshotProviderKind::Zfs,
                    snapshot_meta: std::collections::HashMap::new(),
                },
            )
            .expect("storage"),
            disk_usage_bytes: 0,
            creation_duration_ms: 1,
            artifact: None,
        })
        .await
        .expect("record the starting point");
}

/// An ordinary task (no named starting point) under `profile`, recorded
/// under `parent` (`parentSessionId`) when given.
fn plain(profile: &str, parent: Option<&str>) -> Value {
    let mut request = json!({
        "prompt": "go",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [],
        "executionProfile": { "profile": profile },
    });
    if let Some(parent) = parent {
        request["parentSessionId"] = json!(parent);
    }
    request
}

/// `request` recorded under `parent`.
fn under(mut request: Value, parent: &str) -> Value {
    request["parentSessionId"] = json!(parent);
    request
}

/// NSP-AREQ12 `e2e_nsp5_named_launch_with_another_starting_point_is_refused`:
/// a launch from the named starting point that also selects the recorded
/// starting point -- by `fromSnapshot`, or by the profile's `starting-point`
/// (an override) -- is refused (`named-starting-point-conflicts-with-starting-point`)
/// and nothing is prepared.
///
/// Negative control: the same launch without the other starting point is
/// admitted on the contracted view (marker scan).
#[test]
fn e2e_nsp5_named_launch_with_another_starting_point_is_refused() {
    let mut env = Env::new(
        "e2e_nsp5_named_launch_with_another_starting_point_is_refused",
        &[],
    );
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;
        record_starting_point(server).await;

        let mut from_snapshot = launch(restricted(), json!({}));
        from_snapshot["fromSnapshot"] = json!(RECORDED_STARTING_POINT);
        let mut profile_starting_point = launch(restricted(), json!({}));
        profile_starting_point["executionProfile"]["overrides"] =
            json!({ "starting-point": RECORDED_STARTING_POINT });
        for (what, request) in [
            ("fromSnapshot", from_snapshot),
            ("starting-point", profile_starting_point),
        ] {
            let (status, body) = post_task(server, &request)
                .await
                .map(|session| panic!("a named launch with {what} was admitted as {session}"))
                .unwrap_err();
            env.log.line(format!("{what} refusal: {status} {body}"));
            let diagnostic = refused_with(
                status,
                &body,
                "named-starting-point-conflicts-with-starting-point",
            );
            assert_eq!(
                diagnostic["field"], "executionProfile.namedStartingPoint",
                "{body}"
            );
            assert!(
                diagnostic["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(RECORDED_STARTING_POINT),
                "{body}"
            );
        }
        assert_nothing_prepared(&env);

        // Negative control: the same launch without the other starting point.
        let session = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the plain named launch is refused: {refusal:?}"));
        let record = published_view(&env, server, &session).await;
        assert_contracted_view(&mut env, &record, &setup.publication, "named").await;
        finish(&mut env, server, &[&session]).await;
    });
}

/// NSP-AREQ12 `e2e_nsp5_named_launch_with_a_repository_works_in_its_view`: a
/// launch from the named starting point whose request also names a
/// repository (`repo.url`) that has a recorded starting point is admitted,
/// and its session works in its contracted view: the executor runs no
/// starting-point selection on top of the view, so the recorded starting
/// point is not selected (the session reports no `startingPointSelection`)
/// and the session completes in the view, where the marker scan finds no
/// proprietary byte.
///
/// Vacuity guard: the recorded starting point is one the automatic
/// selection picks for that repository (a `clean-build` record of it, the
/// session naming no commit or branch), which the falsifying mutation (the
/// selection re-enabled for a named launch) shows.
#[test]
fn e2e_nsp5_named_launch_with_a_repository_works_in_its_view() {
    let mut env = Env::new(
        "e2e_nsp5_named_launch_with_a_repository_works_in_its_view",
        &[],
    );
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;
        record_starting_point(server).await;

        let mut request = launch(restricted(), json!({}));
        request["repo"] = json!({ "mode": "git", "url": RECORDED_REPOSITORY });
        let session = post_task(server, &request)
            .await
            .unwrap_or_else(|refusal| panic!("the named launch with repo.url: {refusal:?}"));
        let record = published_view(&env, server, &session).await;
        assert_contracted_view(&mut env, &record, &setup.publication, "repo.url").await;
        finish(&mut env, server, &[&session]).await;
        let (status, body) = send(
            reqwest::Method::GET,
            &server.api(&format!("/sessions/{session}")),
            None,
        )
        .await;
        env.log.line(format!("session: {status} {body}"));
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body.get("startingPointSelection").is_none_or(Value::is_null),
            "a starting point was selected on top of the view: {body}"
        );
        let workspace = body.to_string();
        assert!(
            !workspace.contains(RECORDED_STARTING_POINT),
            "the session names the recorded starting point: {body}"
        );
    });
}

/// NSP-AREQ12 `e2e_nsp5_grandparent_history_is_inherited`: S1 reads the
/// proprietary repository; S2 is an ordinary task the server records under
/// S1 (`parentSessionId`), admitted on the open repositories' closure, so its
/// own exposure holds no proprietary repository; S3, a launch from the named
/// starting point recorded under S2, is refused by the history rule
/// (`disjoint-repository-llm-policy`, naming the proprietary repository):
/// the server's lineage is followed past S2 to S1.
///
/// Vacuity guard: S1 is asserted to have read a file of the proprietary
/// repository, and S2's contract is asserted not to hold it (one level of
/// lineage would admit S3). Negative control: the same chain from a session
/// that never saw it is admitted, governed by the open repositories, in a
/// contracted view (marker scan).
#[test]
fn e2e_nsp5_grandparent_history_is_inherited() {
    let mut env = Env::new("e2e_nsp5_grandparent_history_is_inherited", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;

        let s1 = post_task(server, &launch(unrestricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("the unrestricted agent is refused: {refusal:?}"));
        let s1_view = published_view(&env, server, &s1).await;
        let read = run_in_session(&s1_view, &format!("cat {PROPRIETARY}/src.txt")).await;
        assert!(
            read.contains(&env.source_marker(PROPRIETARY)),
            "it read gamma: {read}"
        );
        let s2 = post_task(server, &plain("open", Some(&s1)))
            .await
            .unwrap_or_else(|refusal| panic!("the ordinary child is refused: {refusal:?}"));
        let s2_contract = session_contract(server, &s2).await.contract;
        let s2_closure: Vec<String> = s2_contract
            .closure
            .as_ref()
            .expect("S2's closure")
            .repositories
            .iter()
            .map(|repo| repo.id.clone())
            .collect();
        assert_eq!(s2_closure, vec!["alpha", "beta"], "S2's own exposure");
        assert!(s2_contract.llm_policy.is_none() && s2_contract.contraction.is_none());

        let (status, body) = post_task(server, &under(launch(restricted(), json!({})), &s2))
            .await
            .map(|session| panic!("the grandchild of a session that saw gamma: {session}"))
            .unwrap_err();
        env.log.line(format!("grandchild refusal: {status} {body}"));
        let disjoint = refused_with(status, &body, "disjoint-repository-llm-policy");
        assert!(
            disjoint["message"].as_str().unwrap_or_default().contains(PROPRIETARY),
            "{body}"
        );

        // Negative control: the same chain from a session that never saw it.
        let f1 = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("a fresh session is refused: {refusal:?}"));
        published_view(&env, server, &f1).await;
        let f2 = post_task(server, &plain("open", Some(&f1)))
            .await
            .unwrap_or_else(|refusal| panic!("the ordinary child is refused: {refusal:?}"));
        let f3 = post_task(server, &under(launch(restricted(), json!({})), &f2))
            .await
            .unwrap_or_else(|refusal| panic!("the clean grandchild is refused: {refusal:?}"));
        let f3_contract = session_contract(server, &f3).await;
        assert_eq!(
            f3_contract.contract.llm_policy.expect("policy").governed_repositories,
            vec!["alpha", "beta"]
        );
        let f3_record = published_view(&env, server, &f3).await;
        assert_contracted_view(&mut env, &f3_record, &setup.publication, "grandchild").await;
        finish(&mut env, server, &[&s1, &s2, &f1, &f2, &f3]).await;
    });
}

/// NSP-AREQ12 `e2e_nsp5_undetermined_ancestor_history_is_refused`: U is an
/// ordinary task admitted without a closure (its profile names no workspace
/// projects; it works in a checkout of its own), so the server cannot
/// determine what it was exposed to. A launch from the named starting point
/// recorded under U, and one recorded under K (an ordinary task recorded under
/// U, whose own closure is known), are both refused
/// (`session-history-undetermined`) -- never admitted as if U's history were
/// empty -- and nothing is prepared.
///
/// Vacuity guard: U's contract is asserted to record no policy, contraction
/// or closure. Negative control: a launch recorded under an ordinary task
/// whose lineage is all determinable (K' under a fresh named session) is
/// admitted on the contracted view.
#[test]
fn e2e_nsp5_undetermined_ancestor_history_is_refused() {
    let mut env = Env::new("e2e_nsp5_undetermined_ancestor_history_is_refused", &[]);
    on_entrypoint_stack(move || async move {
        let _daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let preparer = env.preparer();
        let _release = ReleaseAll(&preparer);
        let setup = setup(&mut env, &preparer).await;
        let server = &setup.server;

        let u = post_task(server, &plain("nsp", None))
            .await
            .unwrap_or_else(|refusal| panic!("the ordinary task is refused: {refusal:?}"));
        let u_contract = session_contract(server, &u).await.contract;
        assert!(
            u_contract.closure.is_none()
                && u_contract.llm_policy.is_none()
                && u_contract.contraction.is_none(),
            "U's exposure is recorded: {u_contract:?}"
        );
        let k = post_task(server, &plain("open", Some(&u)))
            .await
            .unwrap_or_else(|refusal| panic!("the ordinary child is refused: {refusal:?}"));

        for (what, parent) in [("U", &u), ("K", &k)] {
            let (status, body) = post_task(server, &under(launch(restricted(), json!({})), parent))
                .await
                .map(|session| panic!("a launch under {what} was admitted as {session}"))
                .unwrap_err();
            env.log.line(format!("under {what}: {status} {body}"));
            let diagnostic = refused_with(status, &body, "session-history-undetermined");
            assert_eq!(
                diagnostic["field"], "executionProfile.namedStartingPoint",
                "{body}"
            );
            assert!(
                diagnostic["message"].as_str().unwrap_or_default().contains(&u),
                "the refusal names U: {body}"
            );
        }
        assert_nothing_prepared(&env);

        // Negative control: a determinable lineage.
        let fresh = post_task(server, &launch(restricted(), json!({})))
            .await
            .unwrap_or_else(|refusal| panic!("a fresh session is refused: {refusal:?}"));
        published_view(&env, server, &fresh).await;
        let known = post_task(server, &plain("open", Some(&fresh)))
            .await
            .unwrap_or_else(|refusal| panic!("the ordinary child is refused: {refusal:?}"));
        let admitted = post_task(server, &under(launch(restricted(), json!({})), &known))
            .await
            .unwrap_or_else(|refusal| panic!("a determinable lineage is refused: {refusal:?}"));
        let record = published_view(&env, server, &admitted).await;
        assert_contracted_view(&mut env, &record, &setup.publication, "determinable").await;
        finish(&mut env, server, &[&u, &k, &fresh, &known, &admitted]).await;
    });
}

// ---------------------------------------------------------------------------
// Sub-sessions under a named starting-point session (Option R, 2026-11-21)
// ---------------------------------------------------------------------------

/// Launch; the task id and session id of an admitted launch.
async fn post_task_ids(server: &RunningServer, request: &Value) -> (String, String) {
    let (status, body) = send(reqwest::Method::POST, &server.api("/tasks"), Some(request)).await;
    assert_eq!(status, StatusCode::CREATED, "the launch is refused: {body}");
    (
        body["task_id"].as_str().expect("a task").to_string(),
        body["session_ids"][0].as_str().expect("a session").to_string(),
    )
}

/// A manager SDK token for `task` (`POST /api/v1/tasks/{id}/sdk-token`).
async fn sdk_token(server: &RunningServer, task: &str) -> String {
    let (status, body) = send(
        reqwest::Method::POST,
        &server.api(&format!("/tasks/{task}/sdk-token")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "mint an SDK token: {body}");
    body["token"].as_str().expect("token").to_string()
}

/// An SDK request to `path` under `token`.
async fn sdk_send(
    server: &RunningServer,
    method: reqwest::Method,
    path: &str,
    token: &str,
    if_match: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .request(method, server.api(path))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(body);
    if let Some(if_match) = if_match {
        request = request.header("If-Match", if_match);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    let text = response.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// The ids of `task`'s sessions.
async fn task_session_ids(server: &RunningServer, task: &str) -> BTreeSet<String> {
    let (status, body) = send(
        reqwest::Method::GET,
        &server.api(&format!("/tasks/{task}/sessions")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{task}'s sessions: {body}");
    let sessions = body
        .as_array()
        .or_else(|| body["sessions"].as_array())
        .or_else(|| body["items"].as_array())
        .unwrap_or_else(|| panic!("a session list: {body}"));
    sessions
        .iter()
        .map(|session| session["id"].as_str().expect("an id").to_string())
        .collect()
}

/// The entries of `dir`, recursively (relative paths).
fn tree(dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("read the directory") {
            let path = entry.expect("entry").path();
            out.insert(path.strip_prefix(dir).expect("inside").display().to_string());
            if path.is_dir() && !path.is_symlink() {
                pending.push(path);
            }
        }
    }
    out
}

/// The diagnostic of a refused SDK spawn.
const SUB_SESSIONS_UNSUPPORTED: &str = "named-starting-point-sub-sessions-unsupported";

/// NSP5 `e2e_nsp5_sub_session_under_named_session_is_refused` (manager
/// decision 2026-11-21, Option R): under a session launched from the named
/// starting point, an SDK sub-session -- with or without naming the named
/// session as its parent -- is refused with
/// `named-starting-point-sub-sessions-unsupported`, and so are a task-graph
/// node (a failed node) and a GW1 session operation (`dispatch_failed`
/// naming the diagnostic). Nothing is placed: the task holds only its named
/// session, no other view is prepared, the request directory is unchanged,
/// and no starting point is launched for a child (none exists). The
/// grandchild case: an ordinary task the server records under the named
/// session (`parentSessionId`) is admitted, but an SDK sub-session of it is
/// refused, because its ancestry reaches the named session.
///
/// Vacuity guard: the named session's contract records the contraction and
/// its view is published (the session is running), and the plain
/// intermediate's own contract records none.
///
/// Negative control: in the same fixture, an SDK sub-session of an ordinary
/// task (no named ancestor) is created, works where an ordinary sub-session
/// works (the task's request directory, its `workspace-path`) and completes.
///
/// Falsifying mutation: removing the refusal from the sub-session admission
/// (`crate::handlers::sdk::admit_sub_session`) admits the SDK spawn and turns
/// this test red.
#[test]
fn e2e_nsp5_sub_session_under_named_session_is_refused() {
    let mut env = Env::new("e2e_nsp5_sub_session_under_named_session_is_refused", &[]);
    on_entrypoint_stack(move || {
        Box::pin(async move {
            let _daemon = ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone())
                .expect("daemon scope");
            let preparer = env.preparer();
            let _release = ReleaseAll(&preparer);
            let setup = setup(&mut env, &preparer).await;
            let server = &setup.server;
            let launch_dir = env.dir().join("launch");

            // The named session, running in its contracted view.
            let (task, named) = post_task_ids(server, &launch(restricted(), json!({}))).await;
            let contract = session_contract(server, &named).await;
            assert_eq!(
                contract
                    .contract
                    .contraction
                    .as_deref()
                    .expect("a contraction")
                    .removed_repositories,
                vec![PROPRIETARY.to_string()]
            );
            published_view(&env, server, &named).await;
            let before = tree(&launch_dir);
            let token = sdk_token(server, &task).await;

            // --- SDK sub-sessions: refused, with or without naming the parent. ---
            for (what, body) in [
                (
                    "unparented",
                    json!({ "role": "implementation", "prompt": "child" }),
                ),
                (
                    "parented",
                    json!({ "role": "implementation", "prompt": "child", "parentSessionIds": [named] }),
                ),
                (
                    "continuation",
                    json!({ "role": "implementation", "prompt": "child", "continuesFrom": named }),
                ),
            ] {
                let (status, refusal) = sdk_send(
                    server,
                    reqwest::Method::POST,
                    &format!("/tasks/{task}/sub-sessions"),
                    &token,
                    None,
                    &body,
                )
                .await;
                env.log.line(format!("{what} sub-session: {status} {refusal}"));
                let diagnostic = refused_with(status, &refusal, SUB_SESSIONS_UNSUPPORTED);
                assert_eq!(diagnostic["field"], "(lineage)", "{refusal}");
                assert!(
                    diagnostic["message"].as_str().unwrap_or_default().contains(NAME),
                    "the refusal names the starting point: {refusal}"
                );
            }

            assert_eq!(
                tree(&launch_dir),
                before,
                "a refused sub-session leaves the request directory unchanged"
            );

            // --- A task-graph node: failed, never started. ---
            let (status, graph) = sdk_send(
                server,
                reqwest::Method::PUT,
                &format!("/tasks/{task}/graph"),
                &token,
                Some("*"),
                &json!({ "nodes": [{ "id": "node", "role": "implementation", "prompt": "node" }] }),
            )
            .await;
            env.log.line(format!("graph: {status} {graph}"));
            assert_eq!(status, StatusCode::OK, "{graph}");
            let node = &graph["nodes"][0];
            assert!(node["sessionId"].is_null(), "the node started: {graph}");
            assert_eq!(node["status"], "failed", "{graph}");
            assert!(
                node.to_string().contains(SUB_SESSIONS_UNSUPPORTED),
                "the node's failure names the diagnostic: {graph}"
            );

            // --- A GW1 session operation: dispatch_failed, never started. ---
            let (status, started) = sdk_send(
                server,
                reqwest::Method::POST,
                &format!("/tasks/{task}/operations"),
                &token,
                None,
                &json!({
                    "contractVersion": 1, "kind": "session", "key": "nsp5/refused",
                    "role": "implementation", "prompt": "operation",
                }),
            )
            .await;
            env.log.line(format!("operation: {status} {started}"));
            assert!(
                status.is_success(),
                "the operation was not accepted: {started}"
            );
            let operation_id =
                started["operation"]["id"].as_str().expect("an operation").to_string();
            let started_at = Instant::now();
            let operation = loop {
                let (status, read) = sdk_send(
                    server,
                    reqwest::Method::GET,
                    &format!("/tasks/{task}/operations/{operation_id}"),
                    &token,
                    None,
                    &Value::Null,
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{read}");
                let operation = read.get("operation").cloned().unwrap_or(read);
                if operation["status"] != "pending" {
                    break operation;
                }
                assert!(
                    started_at.elapsed() < DEADLINE,
                    "the operation stayed pending"
                );
                tokio::time::sleep(Duration::from_millis(250)).await;
            };
            env.log.line(format!("operation settled: {operation}"));
            assert_eq!(operation["status"], "failed", "{operation}");
            assert!(
                operation["sessionId"].is_null(),
                "the operation started: {operation}"
            );
            assert_eq!(
                operation["error"]["error"], "dispatch_failed",
                "{operation}"
            );
            assert!(
                operation.to_string().contains(SUB_SESSIONS_UNSUPPORTED),
                "the operation's error names the diagnostic: {operation}"
            );

            // --- Nothing was placed. ---
            assert_eq!(
                task_session_ids(server, &task).await,
                BTreeSet::from([named.clone()]),
                "the named task holds only its own session"
            );
            let instances = SessionViewStore::new(
                PreparationState::open(env.org_root()).expect("state").views_dir(),
                None,
            )
            .expect("views")
            .instances()
            .expect("instances");
            assert_eq!(
                instances.iter().map(|record| record.session_id.clone()).collect::<Vec<_>>(),
                vec![named.clone()],
                "only the named session has a view"
            );
            // The request directory gains only the task's graph document
            // (`.ah/graph/graph.json`, task state the graph route keeps in the
            // task's workspace for every task, written by `PUT .../graph`
            // itself), never a child's workspace.
            let graph_state = [".ah", ".ah/graph", ".ah/graph/graph.json"];
            let after: BTreeSet<String> = tree(&launch_dir)
                .into_iter()
                .filter(|entry| before.contains(entry) || !graph_state.contains(&entry.as_str()))
                .collect();
            assert_eq!(after, before, "the request directory is unchanged");

            // --- The grandchild: an ordinary task recorded under the named session. ---
            let (plain_task, intermediate) =
                post_task_ids(server, &plain("open", Some(&named))).await;
            let intermediate_contract = session_contract(server, &intermediate).await.contract;
            assert!(
                intermediate_contract.contraction.is_none(),
                "the intermediate is not itself a named launch"
            );
            let plain_token = sdk_token(server, &plain_task).await;
            let (status, refusal) = sdk_send(
                server,
                reqwest::Method::POST,
                &format!("/tasks/{plain_task}/sub-sessions"),
                &plain_token,
                None,
                &json!({ "role": "implementation", "prompt": "grandchild" }),
            )
            .await;
            env.log.line(format!("grandchild: {status} {refusal}"));
            let diagnostic = refused_with(status, &refusal, SUB_SESSIONS_UNSUPPORTED);
            assert!(
                diagnostic["message"].as_str().unwrap_or_default().contains(&named),
                "the refusal names the named ancestor: {refusal}"
            );
            assert_eq!(
                task_session_ids(server, &plain_task).await,
                BTreeSet::from([intermediate.clone()])
            );

            // --- Negative control: an ordinary task's sub-session. ---
            let (ordinary_task, ordinary) = post_task_ids(server, &plain("open", None)).await;
            let ordinary_token = sdk_token(server, &ordinary_task).await;
            let (status, child) = sdk_send(
                server,
                reqwest::Method::POST,
                &format!("/tasks/{ordinary_task}/sub-sessions"),
                &ordinary_token,
                None,
                &json!({ "role": "implementation", "prompt": "child" }),
            )
            .await;
            env.log.line(format!("ordinary sub-session: {status} {child}"));
            assert_eq!(status, StatusCode::CREATED, "{child}");
            let child = child["id"].as_str().expect("a child").to_string();
            let (_, child_body) = send(
                reqwest::Method::GET,
                &server.api(&format!("/sessions/{child}")),
                None,
            )
            .await;
            env.log.line(format!("ordinary child: {child_body}"));
            assert_eq!(
                child_body["workspace"]["mountPath"].as_str().map(PathBuf::from),
                Some(launch_dir.clone()),
                "an ordinary sub-session works in its task's request directory: {child_body}"
            );
            finish(
                &mut env,
                server,
                &[&named, &intermediate, &ordinary, &child],
            )
            .await;
        })
    });
}
