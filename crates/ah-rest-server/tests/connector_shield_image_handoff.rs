// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7f**, slice S2: which image hand-offs a task
//! whose connectors declare `shield_patterns` may take
//! (`specs/Department-SaaS-Connectors.md` § Outbound Secret Shielding for
//! Department Data, "Every launch path hands the patterns to the session's
//! proxy").
//!
//! A remote REST hand-off delivers the task's Extension selection (SaaS M8
//! slice B1) and the receiving server shields it as a task of its own, so it
//! is no longer refused; that route runs end to end in
//! `crates/ah-cli/tests/connector_shield_handed_off_launch.rs`
//! (`a_remote_rest_handoff_delivers_the_connector_and_the_target_session_is_shielded`).
//! A delegated cloud VM, whose guest is delivered no selection until M7f S3,
//! still refuses such a task, before the launcher runs:
//!
//! - `a_pattern_declaring_connector_is_refused_a_delegated_vm_launch_before_the_launcher_runs`:
//!   the production `TaskExecutor::start_task` of a cloud VM image task naming
//!   a connector that declares `iban` fails the session with the shared
//!   refusal, and the image launcher is never called. The same task naming a
//!   connector that declares no pattern is launched (the vacuity guard: the
//!   launch would have reached the launcher).
//! - `a_launch_that_may_delegate_after_the_check_is_refused_before_the_launcher_runs`:
//!   when the launch's own resolution may run the session in a delegated VM
//!   although the check before provisioning assumed it would not (the
//!   starting point resolved differently in between), provisioning refuses
//!   the launch before the launcher runs.
//! - `a_path_list_is_refused_a_delegated_vm_launch_before_the_launcher_runs`:
//!   that guest is handed no sandbox settings either, so a task that hides or
//!   overlays a place is refused there by the setting's name.
//!
//! # Mocks
//!
//! `RecordingImageLauncher` stands in for the cloud VM image launcher, which
//! would boot a cloud instance. The executor's whole contract with it is the
//! `ProviderNativeImageLauncher` trait: whether a launch may run the session
//! in a delegated VM (`may_run_in_delegated_vm`) and the launch itself, which
//! the stand-in records and answers with a delegated VM session. The claim is
//! that the executor never calls the launch, which only a recording launcher
//! can show. In the second test the stand-in changes its answer after the
//! first question, which is how a starting point resolving differently
//! between the check and the launch looks to the executor; no real launcher
//! can be made to do that on demand. Everything else is production: the
//! executor, the session store, the starting-point store, the Extension store
//! and the manifests over real directories, and an in-memory database.
//!
//! The connectors live in this process's `AH_HOME` Extension store, set
//! before the runtime (and so any other thread) exists; nextest runs each
//! test in its own process.
//!
//! @spec specs/Department-SaaS-Connectors.md
//! @spec specs/Outbound-Secret-Shielding.md

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    Database, RecordLayer4BranchStartingPointArtifactParams, StartingPointStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, ExtensionsRequest, ExtensionsWithEntry, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_server::executor::TaskExecutor;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::starting_point_image_launcher::{
    ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};
use async_trait::async_trait;

const REPO_URL: &str = "https://example.test/m7f-s2-image-handoff.git";
const COMMIT: &str = "m7f-s2-image-handoff-commit";

/// A connector manifest declaring `patterns` (none, or department patterns
/// the registry knows), read-only, with no MCP server or credential, recorded as
/// signed by a known publisher: a server starts no task with another.
fn install_connector(store: &Path, name: &str, patterns: &[&str]) {
    let dir = store.join(name);
    std::fs::create_dir_all(&dir).expect("create the connector directory");
    let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} connector\"\n\
             categories = [\"saas-connector\"]\n\n[[skills]]\npath = \"SKILL.md\"\n\n\
             [connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.{name}.example\"]\n\
             read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\n\
             forbidden_tools = [\"*\"]\nshield_patterns = [{}]\n",
            list.join(", "),
            tool = name.replace('-', "_"),
        ),
    )
    .expect("write the connector manifest");
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n"),
    )
    .expect("write the connector skill");
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(&dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&dir)
    .expect("the record of a signed install");
}

/// The cloud VM image stand-in (see the header's "Mocks").
struct RecordingImageLauncher {
    /// How many times it was asked whether a launch may delegate.
    asked: AtomicUsize,
    /// Answer `false` to the first this-many questions, `true` afterwards.
    answers_no_first: usize,
    /// How many launches it was asked for.
    launched: AtomicUsize,
}

impl RecordingImageLauncher {
    fn new(answers_no_first: usize) -> Arc<Self> {
        Arc::new(Self {
            asked: AtomicUsize::new(0),
            answers_no_first,
            launched: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for RecordingImageLauncher {
    fn may_run_in_delegated_vm(
        &self,
        _runtime_type: &RuntimeType,
        _artifact_kind: StartingPointArtifactKind,
        _provider: &str,
    ) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst) >= self.answers_no_first
    }

    async fn launch_image_starting_point(
        &self,
        _request: ProviderNativeImageLaunchRequest,
    ) -> anyhow::Result<ProviderNativeImageLaunchOutcome> {
        self.launched.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderNativeImageLaunchOutcome::delegated_vm_session(
            "child-m7f-s2",
            "executor-m7f-s2",
            "agent_exited",
            Some(0),
            "",
        ))
    }
}

/// Record the exact cloud VM image the tasks select; returns its id.
async fn record_cloud_image(db: &Database) -> String {
    StartingPointStore::new(db.pool(), &TenantContext::default())
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: REPO_URL.to_string(),
                resolved_source_commit: COMMIT.to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                recipe_cache_key: "m7f-s2-recipe".to_string(),
                recipe_name: "m7f-s2".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: "m7f-s2-parent".to_string(),
                artifact_kind: StartingPointArtifactKind::CloudVmImage,
                provider: "aws-ec2".to_string(),
                provider_reference: "ami-0m7fs2handoff".to_string(),
                provider_metadata: Default::default(),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::CloudVm,
                    name: "aws-ec2".to_string(),
                },
                architecture: StartingPointArchitecture::current(),
                size_bytes: 4096,
                actual_size_bytes: Some(2048),
                logical_size_bytes: Some(4096),
                build_duration: Duration::from_millis(10),
                created_at: chrono::Utc::now(),
            },
        )
        .await
        .expect("record the cloud VM image")
        .id
}

/// A task selecting the image `starting_point` exactly and naming `connector`.
fn image_task(workspace: &Path, starting_point: &str, connector: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "reconcile the ledger".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(REPO_URL).expect("valid repo URL")),
            branch: Some("main".to_string()),
            commit: Some(COMMIT.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: Some(ExtensionsRequest {
            with: vec![ExtensionsWithEntry::name(connector)],
            ..ExtensionsRequest::default()
        }),
        manager: None,
        labels: HashMap::new(),
        origin: None,
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: Some(starting_point.to_string()),
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// What one start of a task left behind.
struct Started {
    outcome: Result<(), String>,
    status: SessionStatus,
    errors: Vec<String>,
}

/// Create the task naming `connector` and start it through the production
/// executor with `launcher` as its image launcher.
async fn start(
    db: &Arc<Database>,
    launcher: Arc<RecordingImageLauncher>,
    workspace: &Path,
    starting_point: &str,
    connector: &str,
) -> Started {
    start_request(
        db,
        launcher,
        &image_task(workspace, starting_point, connector),
    )
    .await
}

/// [`start`] for the task `request`.
async fn start_request(
    db: &Arc<Database>,
    launcher: Arc<RecordingImageLauncher>,
    request: &CreateTaskRequest,
) -> Started {
    let sessions = Arc::new(DatabaseSessionStore::new(Arc::clone(db)));
    let executor = TaskExecutor::new(Arc::clone(db), Arc::clone(&sessions), None)
        .with_provider_native_image_launcher(launcher);
    let session_id = sessions
        .create_session(request)
        .await
        .expect("create the session")
        .pop()
        .expect("one session");
    let outcome = executor.start_task(&session_id).await.map_err(|error| format!("{error:#}"));
    let status = sessions
        .get_session(&session_id)
        .await
        .expect("read the session")
        .expect("the session exists")
        .session
        .status;
    let errors = sessions
        .get_session_events(&session_id)
        .await
        .expect("read the events")
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Error(error) => {
                Some(String::from_utf8_lossy(&error.message).into_owned())
            }
            _ => None,
        })
        .collect();
    Started {
        outcome,
        status,
        errors,
    }
}

/// Run `body` on a fresh runtime after pointing `AH_HOME` at `home` (before
/// any other thread exists; see the header).
fn with_store<F: std::future::Future<Output = ()>>(home: &Path, body: F) {
    // SAFETY: no other thread exists yet (nextest runs each test in its own
    // process, and the runtime is built below).
    unsafe {
        std::env::set_var("AH_HOME", home);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(body);
}

/// M7f S2: a cloud VM image launch, which runs the agent in the guest as a
/// child session, is still refused a connector declaring `shield_patterns`
/// (its guest is delivered no Extension selection until S3), before the
/// launcher runs; a connector declaring none is launched.
///
/// Falsifying mutation (applied 2026-12-05): answering `MayHandOffOverRest`
/// for every image in `connector_check_route` (the S2 lift applied to the
/// delegated VM too) fails it: the check lets the connector through, and the
/// launch is refused only by the provisioning guard, without the shared
/// refusal naming the connector and its patterns.
#[test]
fn a_pattern_declaring_connector_is_refused_a_delegated_vm_launch_before_the_launcher_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    install_connector(&home.join("extensions"), "ledger-vm", &["iban"]);
    install_connector(&home.join("extensions"), "ledger-plain", &[]);
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    with_store(&home, async {
        let mut log = failure_log::FailureLog::new(
            "connector_shield_image_handoff",
            "a_pattern_declaring_connector_is_refused_a_delegated_vm_launch_before_the_launcher_runs",
        );
        let db = Arc::new(Database::open_in_memory().await.expect("database"));
        let image = record_cloud_image(&db).await;

        // A cloud VM launcher: every launch may delegate.
        let launcher = RecordingImageLauncher::new(0);
        let refused = start(&db, Arc::clone(&launcher), &workspace, &image, "ledger-vm").await;
        log.record(format_args!(
            "pattern connector: {:?} {:?} {:?}",
            refused.outcome, refused.status, refused.errors
        ));
        let message = refused.outcome.expect_err("the delegated VM launch is refused");
        for needle in [
            "connector(s) [\"ledger-vm\"] declare shield_patterns [\"iban\"]",
            "may run the session as a child session in a cloud VM",
            "would reach the provider untokenized",
        ] {
            assert!(message.contains(needle), "missing {needle:?} in: {message}");
        }
        assert_eq!(refused.status, SessionStatus::Failed);
        assert!(
            refused.errors.iter().any(|error| error.contains("declare shield_patterns")),
            "the session's own record says why: {:?}",
            refused.errors
        );
        assert_eq!(
            launcher.launched.load(Ordering::SeqCst),
            0,
            "the image launcher never ran"
        );

        // The vacuity guard: the same launch of a connector without patterns
        // reaches the launcher (and hands off to the delegated VM).
        let launcher = RecordingImageLauncher::new(0);
        let launched = start(
            &db,
            Arc::clone(&launcher),
            &workspace,
            &image,
            "ledger-plain",
        )
        .await;
        log.record(format_args!(
            "plain connector: {:?} {:?} {:?}",
            launched.outcome, launched.status, launched.errors
        ));
        assert!(
            launched.errors.iter().all(|error| !error.contains("shield_patterns")),
            "no shield-pattern refusal: {:?}",
            launched.errors
        );
        assert_eq!(
            launcher.launched.load(Ordering::SeqCst),
            1,
            "a connector without patterns reaches the image launcher"
        );
    });
}

/// The launch request of a cloud VM image carries no sandbox settings, so a
/// task whose sandbox hides or overlays a place is refused by the setting's
/// name, in the static mode too, before the launcher runs. Control: the same
/// task without the list reaches the launcher.
#[test]
fn a_path_list_is_refused_a_delegated_vm_launch_before_the_launcher_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    install_connector(&home.join("extensions"), "ledger-plain", &[]);
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    with_store(&home, async {
        let mut log = failure_log::FailureLog::new(
            "connector_shield_image_handoff",
            "a_path_list_is_refused_a_delegated_vm_launch_before_the_launcher_runs",
        );
        let db = Arc::new(Database::open_in_memory().await.expect("database"));
        let image = record_cloud_image(&db).await;
        for key in ["blacklist-paths", "overlay-paths", ""] {
            let mut sandbox = serde_json::json!({ "mode": "static" });
            if !key.is_empty() {
                sandbox[key] = serde_json::json!(["/srv/place"]);
            }
            let mut request = image_task(&workspace, &image, "ledger-plain");
            request.sandbox = Some(serde_json::from_value(sandbox).expect("a sandbox"));
            let launcher = RecordingImageLauncher::new(0);
            let started = start_request(&db, Arc::clone(&launcher), &request).await;
            log.record(format_args!(
                "{key:?}: {:?} {:?} {:?}",
                started.outcome, started.status, started.errors
            ));
            let refused = !key.is_empty();
            let why = started.outcome.err().unwrap_or_default();
            assert_eq!(
                why.contains(&format!("sandbox.{key} names \"/srv/place\"")),
                refused,
                "{key:?} on a cloud VM image: {why:?}"
            );
            assert_eq!(
                launcher.launched.load(Ordering::SeqCst),
                usize::from(!refused),
                "{key:?}: only the task without a list reaches the launcher"
            );
            if refused {
                assert_eq!(started.status, SessionStatus::Failed, "{key}");
                assert!(
                    started.errors.iter().any(|error| error.contains(key)),
                    "{key}: the session's own record says why: {:?}",
                    started.errors
                );
            }
        }
    });
}

/// M7f S2: provisioning holds the image launch to the route the connector
/// check assumed. Here the launcher answers that the check's launch would not
/// delegate (so the pattern-declaring connector passes the check, as on a
/// remote REST hand-off) and that the launch provisioning makes may: the
/// launch is refused before the launcher runs, naming the reason.
///
/// Falsifying mutation (applied 2026-12-05): making
/// `refuse_unchecked_delegated_vm_launch` return `Ok(())` fails it: the launch
/// is not refused, and the session is handed to a delegated VM with the
/// connector's patterns nowhere.
#[test]
fn a_launch_that_may_delegate_after_the_check_is_refused_before_the_launcher_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    install_connector(&home.join("extensions"), "ledger-vm", &["iban"]);
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    with_store(&home, async {
        let mut log = failure_log::FailureLog::new(
            "connector_shield_image_handoff",
            "a_launch_that_may_delegate_after_the_check_is_refused_before_the_launcher_runs",
        );
        let db = Arc::new(Database::open_in_memory().await.expect("database"));
        let image = record_cloud_image(&db).await;

        let launcher = RecordingImageLauncher::new(1);
        let refused = start(&db, Arc::clone(&launcher), &workspace, &image, "ledger-vm").await;
        log.record(format_args!(
            "asked {} launched {}: {:?} {:?} {:?}",
            launcher.asked.load(Ordering::SeqCst),
            launcher.launched.load(Ordering::SeqCst),
            refused.outcome,
            refused.status,
            refused.errors
        ));
        let message = refused.outcome.expect_err("the launch is refused");
        assert!(
            message.contains("may run the session in a cloud VM")
                && message.contains("the connector check before provisioning assumed a launch"),
            "{message}"
        );
        assert_eq!(refused.status, SessionStatus::Failed);
        assert_eq!(
            launcher.asked.load(Ordering::SeqCst),
            2,
            "asked once by the check and once by the launch"
        );
        assert_eq!(
            launcher.launched.load(Ordering::SeqCst),
            0,
            "the image launcher never ran"
        );
    });
}
