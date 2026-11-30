// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA2b: the workspace feed's sweep plans each workspace through the project
//! materializer the workspace names (`specs/Workspace-Repositories.md`
//! § "Tracked branches"), and reports one whose materializer the server
//! cannot run.
//!
//! # What runs
//!
//! Everything is real: the Reprobuild adapter process
//! (`ah-reprobuild-materializer`, which runs the real `repro` against a real
//! Reprobuild workspace of Git repositories with local bare remotes,
//! `ah_repo::test_helpers::reprobuild`), the server's database and workspace
//! catalog and configuration layers (`DefaultServerDependencies`), its
//! materializer directory, the
//! resolution snapshot the adapter records there, and the commit producer's
//! sweeps of the real remotes through the repository state fetcher it
//! consumes (RSF-M2; `common/feed_fetcher.rs`).
//!
//! The server plans in the Linux session sandbox and never falls back to an
//! unconfined `plan` (`CatalogTrackedRepositories::new`). On Linux the test
//! also starts the production server (`Server::with_state`, whose own
//! `start_commit_sweep` plans through the named materializer) and waits for it
//! to baseline the first workspace's repositories. Where there is no sandbox
//! the sweep source plans unconfined through the documented
//! `with_preparer_options` seam, which the server's wiring never calls; the
//! rest of the test is identical, so the sweep's planning, reporting and
//! fetching are exercised either way.
//!
//! # Mocks
//!
//! None. The task controller is never used (no task is created).

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/feed_fetcher.rs"]
mod feed_fetcher;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_local_db::{
    AcceptedSource, ConfigFragmentsStore, DEFAULT_TENANT_ID, Enrollment, EnrollmentState,
    FragmentScope, NewConfigFragment, SourceKind, WorkspaceCatalog, WorkspaceFeedStore,
};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::reprobuild::{REPOSITORIES, ReprobuildWorkspace};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::workspace_feed::{CommitProducer, TrackedRepositorySource};
use ah_rest_server::workspace_feed_sweep::CatalogTrackedRepositories;
use failure_log::FailureLog;

/// Tracing events collected in memory, so the test can read what the sweep
/// logged.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// How the accepted commit is resolved: confined on Linux (it may read the
/// fixture's local remotes), unconfined where there is no sandbox.
fn resolving_options(readable: &std::path::Path) -> PreparerOptions {
    if cfg!(target_os = "linux") {
        PreparerOptions {
            readable_paths: vec![readable.to_path_buf()],
            ..PreparerOptions::default()
        }
    } else {
        PreparerOptions {
            isolation: Isolation::Unconfined,
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        }
    }
}

fn enroll_source(commit: &str, materializer: &str) -> AcceptedSource {
    AcceptedSource {
        kind: SourceKind::Root,
        repository: Some(".".to_string()),
        path: Some(".agents/workspace.toml".to_string()),
        revision: Some(commit.to_string()),
        materializer: Some(materializer.to_string()),
    }
}

/// Two enrolled workspaces over one server: `reprobuild-ws` names the
/// Reprobuild adapter, which the server's organization configuration registers,
/// and `ghost-ws` names a
/// materializer the server has no registration for. The sweep follows the
/// first workspace's fragment branches (each repository's own branch, never
/// the remote's `HEAD`, which is `main` everywhere), and reports the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_wa2b_feed_sweep_plans_through_workspace_materializer() {
    let mut log = FailureLog::new(
        "workspace-feed",
        "e2e_wa2b_feed_sweep_plans_through_workspace_materializer",
    );
    let captured = Captured::default();
    {
        use tracing_subscriber::layer::SubscriberExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;
        let targets = tracing_subscriber::filter::Targets::new()
            .with_target("ah_rest_server::workspace_feed", tracing::Level::DEBUG)
            .with_target(
                "ah_rest_server::workspace_feed_sweep",
                tracing::Level::DEBUG,
            );
        let _ = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(captured.clone()))
            .with(targets)
            .try_init();
    }

    let parent = tempfile::tempdir().expect("fixture parent");
    let workspace = ReprobuildWorkspace::build_in(parent.path());
    workspace.apply_process_environment();
    let accepted = workspace.git(&workspace.dev, &["rev-parse", "HEAD"]);
    log.record(format_args!("metadata at {accepted}"));

    // The Reprobuild adapter's descriptor (registered below).
    let adapter = ProjectMaterializerDescriptor {
        id: "reprobuild".to_string(),
        argv: vec![
            ah_test_paths::require_executable("ah-reprobuild-materializer")
                .display()
                .to_string(),
        ],
        protocol_version: PROTOCOL_VERSION,
        config: Some(serde_json::json!({"repro": workspace.repro})),
        required_capabilities: vec![capability::NETWORK_FETCH.to_string()],
        origin: DescriptorOrigin::Configuration {
            scope: "server".to_string(),
        },
    };

    // The server's project materializer directory, with the accepted commit
    // resolved into it by the adapter, as a launch or `ah workspace
    // materialize --materializer reprobuild` records it.
    let server_dir = tempfile::tempdir().expect("server dir");
    let materializer_dir = server_dir.path().join("project-materializer");
    let dirs = PreparerDirs {
        cache_dir: materializer_dir.join("cache"),
        state_dir: materializer_dir.join("state"),
    };
    let snapshot = ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(adapter.clone()).expect("client"),
        dirs.clone(),
        resolving_options(&workspace.base),
    )
    .resolve(&SourceSpec {
        repository: workspace.dev.display().to_string(),
        revision: accepted.clone(),
    })
    .await
    .expect("resolve the accepted commit with the Reprobuild adapter");
    assert_eq!(snapshot.materializer, "reprobuild");
    assert_eq!(snapshot.source.commit, accepted);

    // A real server over a fresh database.
    let mut config = ServerConfig {
        database_path: server_dir.path().join("server.sqlite").display().to_string(),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        repository_fetcher: ah_repository_fetcher::FetcherConfig {
            interval: std::time::Duration::from_millis(200),
            pass_interval: std::time::Duration::from_millis(100),
            set_refresh: std::time::Duration::from_millis(200),
            ..ah_repository_fetcher::FetcherConfig::server()
        },
        ..Default::default()
    };
    config.execution.project_materializer_dir = Some(materializer_dir.clone());
    let state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies")
        .into_state();
    // The adapter is registered the documented way: an organization
    // administrator's `[project-materializers.reprobuild]` entry, a database
    // layer of the trusted tier (`specs/Configuration.md`). The workspace that
    // names `reprobuild` is planned through it; `ghost-materializer` has no
    // entry anywhere.
    ConfigFragmentsStore::new(state.db.pool())
        .upsert_fragment(
            DEFAULT_TENANT_ID,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "project-materializers".to_string(),
                document: serde_json::json!({"project-materializers": {"reprobuild": {
                    "argv": adapter.argv,
                    "protocol-version": 1,
                    "required-capabilities": [capability::NETWORK_FETCH],
                    "config": adapter.config,
                }}}),
                enforced: Vec::new(),
                updated_by: Some("admin".to_string()),
            },
        )
        .await
        .expect("register the Reprobuild adapter in the organization's configuration");
    let reprobuild_ws = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
    let ghost_ws = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
    for (uid, name, materializer) in [
        (&reprobuild_ws, "reprobuild-ws", "reprobuild"),
        (&ghost_ws, "ghost-ws", "ghost-materializer"),
    ] {
        let source = enroll_source(&accepted, materializer);
        let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
        WorkspaceCatalog::create(tx.as_mut(), DEFAULT_TENANT_ID, None, uid, name)
            .await
            .expect("catalog row");
        WorkspaceCatalog::enroll(
            tx.as_mut(),
            DEFAULT_TENANT_ID,
            None,
            uid,
            Enrollment {
                name,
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
    let store = WorkspaceFeedStore::new(db.pool());
    let expected: BTreeMap<&str, &str> = REPOSITORIES.into_iter().collect();

    // On Linux the production server plans through the named materializer by
    // itself and baselines the first workspace's repositories.
    #[cfg(target_os = "linux")]
    let serving = {
        use ah_rest_server::server::Server;
        let server = Server::with_state(config.clone(), state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            let mut all = true;
            for (repository, _) in REPOSITORIES {
                all &= store
                    .is_baselined(DEFAULT_TENANT_ID, &reprobuild_ws, repository)
                    .await
                    .expect("baselined");
            }
            if all {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the server never baselined the Reprobuild workspace's repositories"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        handle
    };
    #[cfg(not(target_os = "linux"))]
    drop(state);

    // The sweep source, as the server builds it. Without the Linux session
    // sandbox it plans unconfined (see the module documentation).
    let mut source = CatalogTrackedRepositories::new(Arc::clone(&db), dirs);
    if !cfg!(target_os = "linux") {
        source = source.with_preparer_options(PreparerOptions {
            isolation: Isolation::Unconfined,
            fall_back_to_unconfined: true,
            ..PreparerOptions::default()
        });
    }
    let declarations = source.declarations().await.expect("declarations");
    log.record(format_args!("{declarations:#?}"));

    // The sweep follows the first workspace's fragment branches...
    let mut declared: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for repository in &declarations.repositories {
        assert_eq!(
            repository.workspace_uid, reprobuild_ws,
            "only the Reprobuild workspace declares repositories: {repository:?}"
        );
        assert!(
            repository.url.starts_with("file://"),
            "the URL is the fragment's: {}",
            repository.url
        );
        declared.insert(repository.repository.clone(), repository.branches.clone());
    }
    assert_eq!(
        declared.len(),
        expected.len(),
        "every member once: {declared:?}"
    );
    for (repository, branch) in &expected {
        assert_eq!(
            declared[*repository],
            [branch.to_string()],
            "{repository} follows the branch its fragment declares"
        );
    }

    // ... and reports the second, with the reason, instead of skipping it.
    assert_eq!(declarations.unswept.len(), 1, "{:?}", declarations.unswept);
    let unswept = &declarations.unswept[0];
    assert_eq!(unswept.workspace_uid, ghost_ws);
    assert_eq!(unswept.materializer.as_deref(), Some("ghost-materializer"));
    assert!(
        unswept.reason.contains("ghost-materializer") && unswept.reason.contains("cannot run"),
        "{}",
        unswept.reason
    );
    let logged = String::from_utf8_lossy(&captured.0.lock().expect("log buffer")).into_owned();
    assert!(
        logged.contains(&ghost_ws) && logged.contains("ghost-materializer"),
        "the unswept workspace is logged:\n{logged}"
    );

    // The producer's sweep carries the report, and records the real remotes'
    // tracked branches of the first workspace and nothing of the second.
    let producer = CommitProducer::new(
        Arc::clone(&db),
        feed_fetcher::FeedFetcher::new(&db, &server_dir.path().join("feed-cache")).build(),
    );
    let report = producer.sweep_declarations(&declarations).await;
    assert_eq!(
        report.unswept, declarations.unswept,
        "the sweep's report names the workspace"
    );
    assert_eq!(report.repositories.len(), expected.len());
    for repository in &report.repositories {
        assert!(repository.outcome.is_ok(), "{repository:?}");
    }
    for (repository, branch) in &expected {
        let tips = store
            .ref_tips(DEFAULT_TENANT_ID, &reprobuild_ws, repository)
            .await
            .expect("tips");
        assert_eq!(
            tips.keys().collect::<Vec<_>>(),
            [&branch.to_string()],
            "{repository}: the feed follows the fragment's branch and no other"
        );
        assert!(
            !store
                .is_baselined(DEFAULT_TENANT_ID, &ghost_ws, repository)
                .await
                .expect("baselined"),
            "{repository} of the unswept workspace is not followed"
        );
    }

    #[cfg(target_os = "linux")]
    {
        serving.abort();
        let _ = serving.await;
    }
}
