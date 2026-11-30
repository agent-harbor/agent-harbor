// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP3 end-to-end: the REST server keeps a named starting point prepared
//! and current with no operator step (NSP-AREQ2;
//! `specs/Named-Starting-Points.md` § "Preparation", "What triggers
//! maintenance").
//!
//! # What runs
//!
//! Everything is real and nothing in the test calls the preparer: the
//! production server (`Server::with_state` over `DefaultServerDependencies`)
//! with `[named-starting-points]` configured, which starts the workspace
//! feed's commit sweep and the named starting-point maintenance worker
//! itself; a multi-repository Git workspace with local bare `file://`
//! remotes (`ah_repo::test_helpers::multi_repo`), enrolled in the server's
//! catalog with its definition in the DB workspace layer; the built-in plain
//! Git materializer served by this worktree's `ah` (`ah __project-materializer
//! plain-git`), run confined in the Linux session sandbox; the shipped
//! whole-workspace cache backend; WA3 baselines captured as ZFS snapshots
//! through this checkout's snapshots daemon on the ZFS test dataset
//! (`specs/Test-Filesystem.md` § "Real-ZFS tests stay on the test
//! dataset"); and a session subset cloned from the published baseline, whose
//! first command runs in the session sandbox. The test fails, naming the
//! remedy, when the ZFS test dataset or the daemon is missing; it never
//! skips.
//!
//! The test only moves refs (`git push` to the bare remotes) and waits, with
//! deadlines, on observable state: the heads the feed recorded, the
//! publication record and the worker's status file.
//!
//! # Mocks
//!
//! None.
//!
//! The session sandbox and the ZFS daemon are Linux-only, so the file is too.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_domain_types::sandbox::SandboxKind;
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_local_db::{
    AcceptedSource, ConfigFragmentsStore, DEFAULT_TENANT_ID, Enrollment, EnrollmentState,
    FragmentScope, NewConfigFragment, SourceKind, WorkspaceCatalog, WorkspaceFeedStore,
};
use ah_named_starting_points::prepare::TRACKED_REFERENCE;
use ah_named_starting_points::{PreparationState, Publication, UpdaterKey};
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::protocol::SourceSpec;
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use ah_rest_server::config::{NamedStartingPointsConfig, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::named_starting_point_maintenance::{KeyOutcome, KeyStatus, MaintenanceStatus};
use ah_rest_server::server::Server;
use ah_session_subset::{
    ExecutorPlacement, SessionSubsetRequest, SessionSubsetStore, SubsetOperations,
};
use failure_log::FailureLog;

const MEMBERSHIP: &str = ".agents/projects.toml";
const ENVIRONMENT: &str = "linux-local";
const NAME: &str = "web";
/// How long any one awaited state may take: the first preparation plans,
/// fetches and builds through sandboxed processes on a loaded host.
const DEADLINE: Duration = Duration::from_secs(300);

/// Each repository's build: writes `target/out.txt` from `src.txt` and logs
/// the build (`<repository> <marker>`) to `$NSP3_BUILD_LOG`.
const BUILD_SH: &str = r#"#!/bin/sh
set -e
mkdir -p target
cat src.txt > target/out.txt
echo "$(basename "$PWD") $(head -n 1 src.txt)" >> "$NSP3_BUILD_LOG"
"#;

fn marker(repo: &str, version: u32) -> String {
    format!("NSP3B-MARKER-{repo}-v{version}")
}

/// The ZFS test dataset (`AH_ZFS_TEST_DATASET`, else the one `just
/// create-test-filesystems` creates).
fn zfs_test_dataset() -> String {
    std::env::var("AH_ZFS_TEST_DATASET")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "zfs_root/AH_test_zfs/test_dataset".to_string())
}

/// The test dataset's mount point and a client of this checkout's daemon
/// serving it. Fails, never skips, naming the remedy. The daemon's socket is
/// exported as `AH_FS_SNAPSHOTS_DAEMON_SOCKET`, so the server's maintenance
/// worker (`DaemonClient::new`) reaches the same daemon.
fn zfs_test_environment(log: &mut FailureLog) -> (PathBuf, DaemonClient) {
    let socket = ah_domain_types::test_harness::isolated_snapshots_socket()
        .unwrap_or_else(|reason| panic!("{reason}"));
    let dataset = zfs_test_dataset();
    let output = std::process::Command::new("zfs")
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
    // SAFETY: set before the server, whose workers read it, is started.
    unsafe { std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket) };
    log.record(format_args!(
        "ZFS test dataset {dataset} at {mountpoint}, daemon {}",
        socket.display()
    ));
    (PathBuf::from(mountpoint), client)
}

/// The ZFS datasets and snapshots whose name contains `needle`.
fn zfs_names_containing(needle: &str) -> Vec<String> {
    let output = std::process::Command::new("zfs")
        .args(["list", "-H", "-t", "filesystem,snapshot", "-o", "name"])
        .reliable_output()
        .expect("run `zfs list`");
    assert!(output.status.success(), "`zfs list` failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| name.contains(needle))
        .map(str::to_string)
        .collect()
}

/// The session-subset store the worker publishes baselines in, opened as a
/// session launch opens it (same state directory, the same operations
/// through this checkout's `ah`, WA3b). `client` is the test daemon the
/// environment check validated; `ah` reaches it through the runner's
/// selection.
fn views(org_state: &std::path::Path, client: &DaemonClient) -> SessionSubsetStore {
    let _ = client;
    let ops: Arc<dyn SubsetOperations> =
        Arc::new(ah_rest_server::subset_operations::AhSubsetOperations::new(
            ah_test_paths::require_workspace_binary("ah"),
        ));
    let state = PreparationState::open(org_state).expect("preparation state");
    SessionSubsetStore::new(state.subsets_dir(), Some(ops)).expect("views")
}

/// On a failing test, end every instance and release every baseline the
/// worker published, so a failure leaves nothing on the shared test dataset.
/// (A passing test tears down explicitly and asserts it.)
struct ReleaseOnPanic {
    views: SessionSubsetStore,
}

impl Drop for ReleaseOnPanic {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for record in self.views.instances().unwrap_or_default() {
            let _ = self.views.end_session(&record.id);
        }
        let ids: Vec<String> =
            self.views.baselines().unwrap_or_default().into_iter().map(|b| b.id).collect();
        let _ = self.views.cleanup(&ids);
    }
}

/// Wait, with [`DEADLINE`], until `probe` answers; `what` names the state in
/// the failure.
async fn wait_for<T>(what: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(value) = probe().await {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn status(state_dir: &std::path::Path) -> MaintenanceStatus {
    MaintenanceStatus::load(state_dir).expect("the status file").unwrap_or_default()
}

fn key_status(state_dir: &std::path::Path, workspace: &str) -> Option<KeyStatus> {
    status(state_dir)
        .keys
        .get(&format!(
            "{DEFAULT_TENANT_ID}/{workspace}/{NAME}/{ENVIRONMENT}"
        ))
        .cloned()
}

fn builds(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_nsp3_tracked_ref_move_refreshes_without_operator_steps() {
    let mut log = FailureLog::new(
        "named-starting-points",
        "e2e_nsp3_tracked_ref_move_refreshes_without_operator_steps",
    );
    let (mountpoint, client) = zfs_test_environment(&mut log);
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let ah = ah_core::agent_executor::ah_full_path().expect("this worktree's `ah`");
    log.record(format_args!("the plain Git materializer runs {ah}"));

    // A workspace of three repositories: `app` and `lib` form project `web`,
    // which the starting point selects; `other` is project `rest`, followed
    // by the feed but not by the starting point.
    let fixture = WorkspaceFixture::builder()
        .member("app")
        .member("lib")
        .member("other")
        .project("web", &["app", "lib"])
        .project("rest", &["other"])
        .depends_on("app", "lib")
        .build()
        .expect("fixture");
    for member in ["app", "lib", "other"] {
        fixture
            .commit_and_push(
                member,
                &[
                    ("build.sh", BUILD_SH),
                    ("src.txt", &format!("{}\n", marker(member, 1))),
                    (".gitignore", "target/\n"),
                ],
                "buildable",
            )
            .expect("commit");
    }
    let accepted = fixture.commit_membership(MEMBERSHIP).expect("membership");
    let home = fixture.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // SAFETY: set before the server, whose workers read the environment, is
    // started.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    }
    let head = |member: &str| {
        let path = fixture.member(member).expect("member");
        fixture.git(&path, &["rev-parse", "HEAD"]).expect("rev-parse")
    };
    let app_v1 = head("app");

    // The server's directories: the project materializer directory outside
    // ZFS, the preparation state on the ZFS test dataset.
    let server_dir = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("server dir");
    let materializer_dir = server_dir.path().join("project-materializer");
    let dirs = PreparerDirs {
        cache_dir: materializer_dir.join("cache"),
        state_dir: materializer_dir.join("state"),
    };
    let zfs = tempfile::TempDir::new_in(&mountpoint).expect("a directory on the ZFS test dataset");
    let state_dir = zfs.path().join("named-starting-points");
    let org_state = state_dir.join(DEFAULT_TENANT_ID);
    let build_log = server_dir.path().join("builds.log");
    log.record(format_args!(
        "fixture {}, materializer dir {}, state {}",
        fixture.base.display(),
        materializer_dir.display(),
        state_dir.display()
    ));

    // The accepted commit resolved into the server's materializer directory
    // by the plain Git materializer, as `ah workspace materialize` or a
    // launch records it: the snapshot the feed plans from and the source the
    // worker re-resolves.
    let descriptor = ah_rest_server::workspace_materializers::builtin_plain_git()
        .expect("the plain Git adapter");
    let snapshot = ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(descriptor).expect("client"),
        dirs.clone(),
        PreparerOptions {
            isolation: Isolation::Sandbox,
            fetch_isolation: Isolation::Sandbox,
            readable_paths: vec![fixture.base.clone()],
            ..PreparerOptions::default()
        },
    )
    .resolve(&SourceSpec {
        repository: fixture.root.display().to_string(),
        revision: accepted.clone(),
    })
    .await
    .expect("resolve the accepted commit");
    assert_eq!(snapshot.source.commit, accepted);

    // A real server with named starting-point maintenance configured. Its
    // own cadence is an hour, so every pass this test sees follows a sweep.
    let mut config = ServerConfig {
        database_path: server_dir.path().join("server.sqlite").display().to_string(),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        repository_fetcher: ah_repository_fetcher::FetcherConfig {
            interval: Duration::from_millis(300),
            pass_interval: Duration::from_millis(100),
            set_refresh: Duration::from_millis(300),
            ..ah_repository_fetcher::FetcherConfig::server()
        },
        named_starting_points: Some(Box::new(NamedStartingPointsConfig {
            state_dir: state_dir.clone(),
            environment: ENVIRONMENT.to_string(),
            refresh_cadence: Duration::from_secs(3600),
        })),
        ..Default::default()
    };
    config.execution.project_materializer_dir = Some(materializer_dir.clone());
    let state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies")
        .into_state();

    // The workspace: enrolled at the accepted commit, its definition in the
    // DB workspace layer (where the server reads definitions).
    let workspace = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
    ConfigFragmentsStore::new(state.db.pool())
        .upsert_fragment(
            DEFAULT_TENANT_ID,
            &NewConfigFragment {
                scope: FragmentScope::Workspace,
                scope_key: workspace.clone(),
                fragment_name: "starting-points".to_string(),
                document: serde_json::json!({"starting-points": {NAME: {
                    "source": { "workspace": workspace, "subset": "web" },
                    "recipe": {
                        "commands": [["sh", "-c", "for d in */; do (cd \"$d\" && sh build.sh); done"]],
                        "environment": { "NSP3_BUILD_LOG": build_log.display().to_string() },
                    },
                    "cache": { "mode": "whole-workspace" },
                }}}),
                enforced: Vec::new(),
                updated_by: Some("admin".to_string()),
            },
        )
        .await
        .expect("define the starting point");
    {
        let source = AcceptedSource {
            kind: SourceKind::Root,
            repository: Some(".".to_string()),
            path: Some(".agents/workspace.toml".to_string()),
            revision: Some(accepted.clone()),
            materializer: None,
        };
        let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
        WorkspaceCatalog::create(tx.as_mut(), DEFAULT_TENANT_ID, None, &workspace, "nsp3b")
            .await
            .expect("catalog row");
        WorkspaceCatalog::enroll(
            tx.as_mut(),
            DEFAULT_TENANT_ID,
            None,
            &workspace,
            Enrollment {
                name: "nsp3b",
                source: &source,
                principal: "admin",
                state: EnrollmentState::Enrolled,
            },
        )
        .await
        .expect("enroll");
        tx.commit().await.expect("commit");
    }
    let db = Arc::clone(&state.db);
    let feed = WorkspaceFeedStore::new(db.pool());
    let key = UpdaterKey::new(&workspace, NAME, ENVIRONMENT, TRACKED_REFERENCE).expect("key");
    let publication = || PreparationState::open(&org_state).expect("state").publication(&key);
    let release = ReleaseOnPanic {
        views: views(&org_state, &client),
    };

    let server = Server::with_state(config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // 1. Defining it is enough: the worker prepares it after the first sweep.
    let first: Publication = wait_for("the first publication", async || {
        publication().expect("read the publication")
    })
    .await;
    log.record(format_args!("first publication: {first:#?}"));
    // Vacuity guard: the first publication carries the old revision.
    assert_eq!(first.stamp.commit_map["app"].commit, app_v1);
    assert_eq!(
        first.stamp.tracked_heads["app:main"].as_deref(),
        Some(app_v1.as_str())
    );
    assert_eq!(
        first.closure.iter().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from(["app".to_string(), "lib".to_string()])
    );
    // The pass that published it records it once it ends.
    let prepared = wait_for("the first preparation's status", async || {
        key_status(&state_dir, &workspace).filter(|s| s.preparations >= 1)
    })
    .await;
    assert_eq!(prepared.preparations, 1, "{prepared:?}");
    assert_eq!(
        prepared.baseline_id.as_deref(),
        Some(first.baseline_id.as_str())
    );
    let builds_after_first = builds(&build_log);
    assert!(
        builds_after_first
            .iter()
            .any(|line| line == &format!("app {}", marker("app", 1))),
        "the first preparation built app v1: {builds_after_first:?}"
    );

    // 2. Negative control: a ref the starting point does not track moves
    //    (`other`'s main, which the feed follows). The feed records it, and
    //    the passes after that run nothing.
    let other_v2 = fixture
        .commit_and_push(
            "other",
            &[("src.txt", &format!("{}\n", marker("other", 2)))],
            "v2",
        )
        .expect("move other");
    wait_for("the feed to record other's move", async || {
        let tips = feed.ref_tips(DEFAULT_TENANT_ID, &workspace, "other").await.expect("tips");
        (tips.get("main") == Some(&other_v2)).then_some(())
    })
    .await;
    let recorded_at = status(&state_dir).passes;
    // A pass that started after the record was observed has completed.
    wait_for("two passes after other's move", async || {
        (status(&state_dir).passes >= recorded_at + 2).then_some(())
    })
    .await;
    let idle = key_status(&state_dir, &workspace).expect("the key's status");
    log.record(format_args!("after the unrelated move: {idle:?}"));
    assert_eq!(
        idle.outcome,
        KeyOutcome::Idle,
        "an unrelated ref ran the preparer: {idle:?}"
    );
    assert!(idle.pass > recorded_at, "{idle:?}");
    assert_eq!(idle.preparations, 1, "{idle:?}");
    assert_eq!(publication().expect("read").as_ref(), Some(&first));
    assert_eq!(builds(&build_log), builds_after_first, "nothing was built");

    // 3. A member's tracked ref moves: the worker publishes the new revision.
    let app_v2 = fixture
        .commit_and_push(
            "app",
            &[("src.txt", &format!("{}\n", marker("app", 2)))],
            "v2",
        )
        .expect("move app");
    let second: Publication = wait_for("the publication of app v2", async || {
        publication()
            .expect("read the publication")
            .filter(|p| p.stamp.commit_map["app"].commit == app_v2)
    })
    .await;
    log.record(format_args!("second publication: {second:#?}"));
    assert_ne!(second.baseline_id, first.baseline_id);
    assert_eq!(
        second.stamp.tracked_heads["app:main"].as_deref(),
        Some(app_v2.as_str())
    );
    let refreshed = wait_for("the second preparation's status", async || {
        key_status(&state_dir, &workspace).filter(|s| s.preparations >= 2)
    })
    .await;
    assert_eq!(refreshed.preparations, 2, "{refreshed:?}");
    assert_eq!(
        refreshed.baseline_id.as_deref(),
        Some(second.baseline_id.as_str())
    );
    let why = refreshed.last_preparation.clone().unwrap_or_default();
    assert!(
        why.contains("app:main") && !why.contains("other"),
        "{refreshed:?}"
    );

    // 4. A session started after it starts from the new revision.
    let views = &release.views;
    let view = views
        .prepare(&SessionSubsetRequest {
            session_id: "nsp3b-session".to_string(),
            baseline_id: second.baseline_id.clone(),
            selection: second.closure.clone(),
            placement: ExecutorPlacement::Developer,
            backend: SandboxKind::Local,
            host_os: "linux".to_string(),
            fallback: None,
            focus: None,
            cache: None,
        })
        .expect("a session view of the published starting point");
    let command = sandbox_core::SessionCommand::new([
        "sh",
        "-c",
        "for d in */; do cat \"$d/target/out.txt\"; done",
    ])
    .current_dir(view.session_root())
    .env("PATH", std::env::var("PATH").unwrap_or_default())
    .env("HOME", view.session_root().to_string_lossy());
    let child = view
        .launch_first_command(
            vec![PathBuf::from("/")],
            sandbox_core::SessionNetwork::Isolated {
                resolvable_hosts: vec![],
            },
            &command,
        )
        .await
        .expect("launch the session's first command");
    let output = child.wait_with_output().await.expect("wait for it");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.record(format_args!("session output: {stdout}"));
    assert!(
        output.success(),
        "the session's first command failed: {stdout}"
    );
    assert!(stdout.contains(&marker("app", 2)), "{stdout}");
    assert!(stdout.contains(&marker("lib", 1)), "{stdout}");
    assert!(!stdout.contains(&marker("app", 1)), "{stdout}");
    let instance = view.record().id.clone();

    // Teardown: stop the server, end the session, release every baseline and
    // show nothing is left on the test dataset.
    serving.abort();
    let _ = serving.await;
    views.end_session(&instance).expect("end the session");
    let baselines: Vec<String> = views.baselines().unwrap().into_iter().map(|b| b.id).collect();
    let mut objects: Vec<String> = views
        .instances()
        .unwrap()
        .into_iter()
        .filter_map(|record| record.branch_id.map(|id| format!("ah_branch_{id}")))
        .collect();
    objects.extend(views.baselines().unwrap().into_iter().filter_map(|b| b.snapshot_native));
    let report = views.cleanup(&baselines).expect("release the baselines");
    log.record(format_args!("teardown: {report:?}"));
    assert_eq!(
        report.removed_baselines.len(),
        baselines.len(),
        "{report:?}"
    );
    for object in &objects {
        let leftovers = zfs_names_containing(object);
        assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
    }
}
