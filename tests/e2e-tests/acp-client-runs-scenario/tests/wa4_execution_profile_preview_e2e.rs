// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA4 end to end: the execution profile preview is pure
//! (`specs/Execution-Profiles.md` § "API and WebUI"; campaign
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! A real `ah-rest-server` (in process, its production dependencies and task
//! executor, a SQLite database file) serves a profile from its database
//! configuration (the `execution-profiles` fragment) for a workspace enrolled
//! in its catalog. The workspace is the shared multi-repository fixture with
//! local bare `file://` remotes (`ah_repo::test_helpers::multi_repo`); its
//! source was resolved beforehand by the project materializer (the plain Git
//! adapter `ah` serves), as a launch or `ah workspace materialize` would have.
//!
//! The server counts its side effects where they happen
//! (`ah_rest_server::side_effects`): task creation, clones (workspace
//! provisioning and materializer fetches), process starts, credential release
//! and subscriptions. Previewing over REST and through the real `ah` binary
//! returns resolved fields, the dependency closure and diagnostics, and every
//! counter stays at zero. Negative control: a real launch of the same profile
//! moves every counter.
//!
//! # Mocks
//!
//! None. The agent of the real launch is `mock-agent` (the repository's
//! scripted ACP agent), the configured provider endpoint is never reached
//! (`mock-agent` makes no LLM request), and the provider key is a test value.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_execution_profiles::normalize::{TaskLaunchInput, launch_request};
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
    capability,
};
use ah_repo::test_helpers::multi_repo::{GitLayout, WorkspaceFixture};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateWorkspaceRequest, DiagnosticCode, EnrollWorkspaceRequest,
    ExecutionProfilePreview, ExecutionProfilePreviewRequest, LlmApiStyle, LlmProviderConfig,
    OutputConfig, WorkspaceSourceRef,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::{ExecutionConfig, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::side_effects::{SideEffectCounters, SideEffectSnapshot};
use serde_json::{Value, json};

const MEMBERSHIP: &str = ".agents/projects.toml";
/// The organization of a local, single-user server.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// The per-test log, reported on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/wa4");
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
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A plain Git checkout to launch in.
fn launch_repository(dir: &Path) {
    std::fs::create_dir_all(dir).expect("launch repository");
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    git(dir, &["config", "user.email", "wa4@test.local"]);
    git(dir, &["config", "user.name", "WA4"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("README.md"), "launch target\n").expect("readme");
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "--quiet", "-m", "init"]);
}

/// The production `ah` binary of this build.
fn ah_binary() -> PathBuf {
    PathBuf::from(ah_core::agent_executor::ah_full_path().expect("locate the ah binary"))
}

/// The built-in plain Git materializer, served by `ah` itself.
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

struct RunningServer {
    url: String,
    side_effects: Arc<SideEffectCounters>,
    db: Arc<ah_local_db::Database>,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

async fn start_server(dir: &Path, materializer_dir: &Path) -> RunningServer {
    let recordings_dir = dir.join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("server.sqlite").display().to_string(),
        recordings_dir: Some(recordings_dir),
        execution: ExecutionConfig {
            project_materializer_dir: Some(materializer_dir.to_path_buf()),
            ..ExecutionConfig::default()
        },
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let side_effects = Arc::clone(&state.side_effects);
    let db = Arc::clone(&state.db);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    abort_handles.push(serving.abort_handle());
    RunningServer {
        url,
        side_effects,
        db,
        abort_handles,
    }
}

/// The launch settings the preview resolves, through the server's database
/// configuration.
fn profile(scenario: &Path, launch_dir: &Path) -> Value {
    json!({
        "workspace": "product",
        "projects": ["web"],
        "repositories": ["app", "lib"],
        "capabilities": ["issues.read"],
        "credential-refs": ["tracker-bot"],
        "agents": [{
            "agent": { "software": "acp", "version": "test" },
            "model": "test-model",
            "acp_stdio_launch_command": {
                "binary": "mock-agent",
                "args": ["--disable-follower", "--scenario", scenario.display().to_string()],
            },
        }],
        "workspace-path": launch_dir.display().to_string(),
        "working-copy-mode": "git_worktree",
        "max-runtime": "30m",
    })
}

/// A plain inline launch of `mock-agent` (the parent of the profile launch).
fn inline_launch(scenario: &Path, dir: &Path) -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "parent session",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": dir.display().to_string(),
        "agents": [{
            "agent": { "software": "acp", "version": "test" },
            "model": "test-model",
            "acp_stdio_launch_command": {
                "binary": "mock-agent",
                "args": ["--disable-follower", "--scenario", scenario.display().to_string()],
            },
        }],
        "output": { "format": "text", "flavor": "native" },
    }))
    .expect("a valid request")
}

/// Wait until `done` holds for the counters, or fail after `timeout`.
async fn wait_for(
    counters: &SideEffectCounters,
    timeout: Duration,
    what: &str,
    done: impl Fn(&SideEffectSnapshot) -> bool,
) -> SideEffectSnapshot {
    let deadline = Instant::now() + timeout;
    loop {
        let snapshot = counters.snapshot();
        if done(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: counters stayed at {snapshot:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Run the real `ah` with an isolated home and no inherited `AH_*` variable.
fn run_ah(home: &Path, args: &[&str], log: &mut TestLog) -> std::process::Output {
    for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
        std::fs::create_dir_all(home.join(dir)).expect("isolated home");
    }
    let mut command = Command::new(ah_binary());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("AH_") {
            command.env_remove(key);
        }
    }
    let output = command
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", home.join("ah"))
        .env("AH_LOG_LEVEL", "error")
        .reliable_output()
        .expect("run ah");
    log.line(format!(
        "== ah {}: {}\n-- stdout\n{}\n-- stderr\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    output
}

/// Real server with counters on cloning, script execution, token release,
/// subscriptions and task creation. Preview returns resolved fields, closure
/// and diagnostics; every counter stays at zero. Negative control: a real
/// launch of the same profile moves the counters.
#[test]
fn e2e_wa4_preview_has_no_side_effects() {
    let mut log = TestLog::new("e2e_wa4_preview_has_no_side_effects");
    let temp = tempfile::tempdir().expect("temp dir");

    // The workspace: project `web` holds `app`, which depends on `lib`.
    let fixture = WorkspaceFixture::builder()
        .member("app")
        .member("lib")
        .member("tool")
        .project("web", &["app"])
        .project("tools", &["tool"])
        .depends_on("app", "lib")
        .git_layout(GitLayout::ClonesCache)
        .build()
        .expect("fixture");
    let commit = fixture.commit_membership(MEMBERSHIP).expect("membership");
    log.line(format!("workspace source commit {commit}"));

    // Set before any thread exists (nextest runs this test in its own
    // process): the fixture's Git configuration admits its `file://`
    // remotes, and the server's materializer and workspace provisioning run
    // this build's `ah`.
    let ah = ah_binary();
    std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    std::env::set_var("AH_BIN", &ah);
    // The launches' workspace provisioning (`ah branch create`, Git
    // worktrees) caches under the test's own directory, which is removed with
    // it, never the developer's `~/.cache/ah/git-worktrees`: the server is
    // dropped while the launched sessions still run, so their worktrees are
    // never cleaned up by the executor.
    let cache = temp.path().join("cache");
    std::fs::create_dir_all(&cache).expect("cache directory");
    std::env::set_var("AH_CACHE_HOME", &cache);
    std::env::set_var("XDG_CACHE_HOME", &cache);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(scenario(&mut log, temp.path(), &fixture, &commit, &ah));
}

async fn scenario(
    log: &mut TestLog,
    dir: &Path,
    fixture: &WorkspaceFixture,
    commit: &str,
    ah: &Path,
) {
    let mut daemon_scope =
        ScopedTestDaemonEnvironment::install(dir, ah.to_path_buf()).expect("daemon scope");
    let scenario_file =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scenarios/e2e/simple_text.yaml");
    assert!(scenario_file.is_file(), "{}", scenario_file.display());

    // The workspace source was resolved beforehand (by a launch or
    // `ah workspace materialize`): the preparer recorded the snapshot.
    let materializer_dir = dir.join("project-materializers");
    let preparer = ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(plain_git(ah)).expect("client"),
        PreparerDirs {
            cache_dir: materializer_dir.join("cache"),
            state_dir: materializer_dir.join("state"),
        },
        // `resolve` runs confined (WA5): it may read the fixture's local
        // `file://` remotes, which live in the fixture's directory.
        PreparerOptions {
            readable_paths: vec![fixture.base.clone()],
            ..PreparerOptions::default()
        },
    );
    let root = dunce::canonicalize(&fixture.root).expect("root");
    let snapshot = preparer
        .resolve(&SourceSpec {
            repository: root.display().to_string(),
            revision: "HEAD".to_string(),
        })
        .await
        .expect("resolve the workspace source");
    assert_eq!(
        snapshot.source.commit, commit,
        "the snapshot is of the enrolled commit"
    );

    let server = start_server(dir, &materializer_dir).await;
    let client = RestClient::from_url(&server.url, AuthConfig::default()).expect("client");

    // The workspace, enrolled at that commit.
    let workspace = client
        .create_workspace(&CreateWorkspaceRequest {
            name: "product".to_string(),
        })
        .await
        .expect("create the workspace");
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
                revision: Some(commit.to_string()),
            },
        )
        .await
        .expect("enroll the workspace");

    // The profile, as the organization's `execution-profiles` fragment.
    let launch_dir = dir.join("launch");
    launch_repository(&launch_dir);
    ConfigFragmentsStore::for_database(&server.db)
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "execution-profiles".to_string(),
                document: json!({ "execution-profiles": {
                    "triage": profile(&scenario_file, &launch_dir),
                } }),
                enforced: Vec::new(),
                updated_by: Some("wa4-test".to_string()),
            },
        )
        .await
        .expect("profile fragment");

    // Vacuity: nothing so far counted as a side effect.
    assert!(
        server.side_effects.snapshot().is_zero(),
        "setup moved a counter: {:?}",
        server.side_effects.snapshot()
    );

    // --- The preview over REST. ---
    let preview = client
        .preview_execution_profile(&ExecutionProfilePreviewRequest {
            profile: Some("triage".to_string()),
            ..ExecutionProfilePreviewRequest::default()
        })
        .await
        .expect("preview");
    log.line(format!(
        "preview: {}",
        serde_json::to_string_pretty(&preview).unwrap()
    ));
    assert!(preview.launchable, "{:?}", preview.diagnostics);
    assert!(preview.diagnostics.is_empty(), "{:?}", preview.diagnostics);
    assert_eq!(preview.profile.as_deref(), Some("triage"));
    assert!(preview.revision.as_deref().is_some_and(|r| r.starts_with("sha256:")));
    assert_eq!(
        preview.workspace.as_ref().map(|w| (w.id.as_str(), w.name.as_str())),
        Some((workspace.id.as_str(), "product"))
    );
    assert_eq!(preview.fields["max-runtime"], json!("30m"));
    assert_eq!(preview.fields["repositories"], json!(["app", "lib"]));
    assert!(
        matches!(&preview.origins["repositories"][..], [ah_rest_api_contract::FieldOrigin::Layer { scope, .. }] if scope == "db-org"),
        "{:?}",
        preview.origins["repositories"]
    );
    assert_eq!(
        preview.required_connections.credential_refs,
        vec!["tracker-bot"]
    );
    let closure = preview.closure.as_ref().expect("the closure");
    assert_eq!(closure.source.commit, commit);
    assert_eq!(closure.snapshot_id, snapshot.id);
    let ids: Vec<&str> = closure.repositories.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["app", "lib"], "{closure:?}");
    let reasons = |id: &str| {
        closure
            .repositories
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.reasons.join("; "))
            .unwrap_or_default()
    };
    assert!(
        reasons("app").contains("member of project web"),
        "{}",
        reasons("app")
    );
    assert!(
        reasons("lib").contains("dependency of app"),
        "{}",
        reasons("lib")
    );
    assert!(closure.repositories.iter().all(|r| r.in_grant));

    // Diagnostics: a grant that leaves out a dependency the closure adds.
    let narrowed: ExecutionProfilePreview = client
        .preview_execution_profile(&ExecutionProfilePreviewRequest {
            profile: Some("triage".to_string()),
            overrides: Some(
                serde_json::from_value(json!({ "repositories": ["app"] })).expect("overrides"),
            ),
            ..ExecutionProfilePreviewRequest::default()
        })
        .await
        .expect("narrowed preview");
    assert!(!narrowed.launchable);
    let outside: Vec<_> = narrowed
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::ClosureOutsideGrant)
        .collect();
    assert_eq!(outside.len(), 1, "{:?}", narrowed.diagnostics);
    assert!(outside[0].message.contains("lib") && outside[0].message.contains("dependency of app"));

    // --- The same preview through the real `ah` binary. ---
    let output = run_ah(
        &dir.join("cli-home"),
        &[
            "execution-profile",
            "preview",
            "triage",
            "--remote-server",
            &server.url,
            "--format",
            "json",
        ],
        log,
    );
    assert!(
        output.status.success(),
        "ah execution-profile preview: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli: ExecutionProfilePreview =
        serde_json::from_slice(&output.stdout).expect("the CLI prints the preview");
    assert_eq!(cli.revision, preview.revision);
    assert_eq!(cli.closure, preview.closure);

    // Every counter stayed at zero.
    let after_preview = server.side_effects.snapshot();
    assert!(
        after_preview.is_zero(),
        "preview had side effects: {after_preview:?}"
    );

    // --- Negative control: a real launch of the same profile. ---
    // A parent session first, whose events the launch subscribes to.
    let parent = client
        .create_task(&inline_launch(&scenario_file, &launch_dir))
        .await
        .expect("parent task");
    let parent_session = parent.session_ids.first().cloned().expect("parent session");
    let before = wait_for(
        &server.side_effects,
        Duration::from_secs(90),
        "the parent session starts",
        |s| s.task_creations >= 1 && s.script_executions >= 1,
    )
    .await;
    log.line(format!("before the profile launch: {before:?}"));

    let mut fields: ah_config_types::execution_profiles::ExecutionProfileBody =
        serde_json::from_value(preview.fields.clone()).expect("the preview's fields");
    // The contract names the workspace by identity (what admission records).
    fields.workspace = preview.workspace.as_ref().map(|w| w.id.clone());
    let request = launch_request(
        &fields,
        &TaskLaunchInput {
            execution_profile: None,
            prompt: "triage the issue".to_string(),
            org_id: None,
            project_id: None,
            labels: Default::default(),
            origin: None,
            webhooks: Vec::new(),
            output: OutputConfig::default(),
            statistics: None,
            llm_provider: Some(LlmProviderConfig {
                api_style: LlmApiStyle::OpenAi,
                base_url: "http://127.0.0.1:9/v1".parse().expect("url"),
                api_key: "wa4-test-key".to_string(),
                api_key_is_placeholder: false,
                model: Some("test-model".to_string()),
            }),
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: Some(parent_session),
            priority: None,
            origin_front_end: None,
            sub_session_supervisor: None,
            allowed_tools: None,
            sandbox_ro_paths: Vec::new(),
            completion_criteria: None,
            question_automation: None,
            auto_answer_timing: None,
        },
    )
    .expect("the contract launches");
    client.create_task(&request).await.expect("launch the profile");
    let after = wait_for(
        &server.side_effects,
        Duration::from_secs(120),
        "the profile launch",
        |s| {
            s.task_creations > before.task_creations
                && s.clones > before.clones
                && s.script_executions > before.script_executions
                && s.token_releases > before.token_releases
                && s.subscriptions > before.subscriptions
        },
    )
    .await;
    log.line(format!("after the profile launch: {after:?}"));

    drop(server);
    daemon_scope.cleanup().expect("daemon cleanup");
}

/// The team's `triage` profile with this `max-runtime`, for publication.
fn publishable_profile(max_runtime: &str) -> Value {
    json!({
        "description": "issue triage",
        "workspace": "product",
        "projects": ["web"],
        "repositories": ["lib", "app"],
        "sandbox-profile": "local",
        "agent": "claude",
        "model": "sonnet",
        "capabilities": ["issues.read"],
        "credential-refs": ["tracker-bot"],
        "max-runtime": max_runtime,
    })
}

async fn set_profiles(server: &RunningServer, profiles: Value) {
    ConfigFragmentsStore::for_database(&server.db)
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "execution-profiles".to_string(),
                document: json!({ "execution-profiles": profiles }),
                enforced: Vec::new(),
                updated_by: Some("wa4-test".to_string()),
            },
        )
        .await
        .expect("profile fragment");
}

fn status_of(error: &ah_rest_client::RestClientError) -> Option<u16> {
    match error {
        ah_rest_client::RestClientError::ServerError { status, .. } => Some(status.as_u16()),
        _ => None,
    }
}

/// Publication over REST and through the real `ah`: a revision stores the
/// workspace by identity and the sandbox profile pinned; publishing the same
/// definition again is the same revision; editing the profile makes a draft
/// with another revision while the published one reads back unchanged and can
/// still be previewed; an unknown revision is `404`; a profile with an error
/// is refused with its diagnostics (`422`).
#[test]
fn e2e_wa4_publish_and_read_back_revisions() {
    let mut log = TestLog::new("e2e_wa4_publish_and_read_back_revisions");
    let temp = tempfile::tempdir().expect("temp dir");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let dir = temp.path();
        let server = start_server(dir, &dir.join("project-materializers")).await;
        let client = RestClient::from_url(&server.url, AuthConfig::default()).expect("client");
        let workspace = client
            .create_workspace(&CreateWorkspaceRequest {
                name: "product".to_string(),
            })
            .await
            .expect("create the workspace");
        set_profiles(&server, json!({ "triage": publishable_profile("30m") })).await;

        let first = client
            .publish_execution_profile(
                "triage",
                &ah_rest_api_contract::PublishExecutionProfileRequest::default(),
            )
            .await
            .expect("publish");
        log.line(format!(
            "published: {}",
            serde_json::to_string_pretty(&first).unwrap()
        ));
        assert!(first.created);
        assert_eq!(first.name, "triage");
        assert!(first.revision.starts_with("sha256:"));
        assert_eq!(
            first.document["fields"]["workspace"],
            json!(workspace.id),
            "a workspace given by name is stored as its identity"
        );
        assert_eq!(
            first.document["fields"]["repositories"],
            json!(["app", "lib"])
        );
        assert!(first.document["fields"].get("description").is_none());
        let pin = &first.document["pins"]["sandbox-profile"];
        assert_eq!(pin["name"], json!("local"));
        assert!(pin["revision"].as_str().is_some_and(|r| r.starts_with("sha256:")));

        let again = client
            .publish_execution_profile(
                "triage",
                &ah_rest_api_contract::PublishExecutionProfileRequest::default(),
            )
            .await
            .expect("publish again");
        assert!(!again.created, "the same definition is the same revision");
        assert_eq!(
            (again.revision.as_str(), again.published_at.as_str()),
            (first.revision.as_str(), first.published_at.as_str())
        );

        // The real `ah` reads and republishes it.
        let home = dir.join("cli-home");
        let output = run_ah(
            &home,
            &[
                "execution-profile",
                "revision",
                &first.revision,
                "--remote-server",
                &server.url,
            ],
            &mut log,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let read: ah_rest_api_contract::ExecutionProfileRevision =
            serde_json::from_slice(&output.stdout).expect("revision JSON");
        assert_eq!(read.document, first.document);
        let output = run_ah(
            &home,
            &[
                "execution-profile",
                "publish",
                "triage",
                "--remote-server",
                &server.url,
                "--format",
                "json",
            ],
            &mut log,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let republished: ah_rest_api_contract::ExecutionProfileRevision =
            serde_json::from_slice(&output.stdout).expect("revision JSON");
        assert_eq!(
            (republished.revision, republished.created),
            (first.revision.clone(), false)
        );

        // Editing the profile makes a draft: another revision, while the
        // published one is unchanged and still previews as itself.
        set_profiles(&server, json!({ "triage": publishable_profile("45m") })).await;
        let draft = client
            .preview_execution_profile(&ExecutionProfilePreviewRequest {
                profile: Some("triage".to_string()),
                ..ExecutionProfilePreviewRequest::default()
            })
            .await
            .expect("preview the draft");
        assert!(draft.launchable, "{:?}", draft.diagnostics);
        let draft_revision = draft.revision.clone().expect("a draft revision");
        assert_ne!(draft_revision, first.revision);
        let read = client
            .get_execution_profile_revision(&first.revision)
            .await
            .expect("read the published revision");
        assert_eq!(
            read.document, first.document,
            "the published revision is unchanged"
        );
        assert_eq!(read.document["fields"]["max-runtime"], json!("30m"));
        let pinned = client
            .preview_execution_profile(&ExecutionProfilePreviewRequest {
                revision: Some(first.revision.clone()),
                ..ExecutionProfilePreviewRequest::default()
            })
            .await
            .expect("preview the published revision");
        assert_eq!(pinned.revision.as_deref(), Some(first.revision.as_str()));
        assert_eq!(pinned.fields["max-runtime"], json!("30m"));
        assert_eq!(
            pinned.origins["max-runtime"],
            vec![ah_rest_api_contract::FieldOrigin::Revision {
                revision: first.revision.clone()
            }]
        );
        let second = client
            .publish_execution_profile(
                "triage",
                &ah_rest_api_contract::PublishExecutionProfileRequest::default(),
            )
            .await
            .expect("publish the draft");
        assert!(second.created);
        assert_eq!(second.revision, draft_revision);

        let missing = client
            .get_execution_profile_revision(
                "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            )
            .await
            .expect_err("no such revision");
        assert_eq!(status_of(&missing), Some(404), "{missing}");

        set_profiles(
            &server,
            json!({ "broken": { "agent": "claude", "capabilities": ["issues.delete"] } }),
        )
        .await;
        let refused = client
            .publish_execution_profile(
                "broken",
                &ah_rest_api_contract::PublishExecutionProfileRequest::default(),
            )
            .await
            .expect_err("a profile with an error is refused");
        assert_eq!(status_of(&refused), Some(422), "{refused}");
        assert!(
            refused.to_string().contains("unknown-capability"),
            "{refused}"
        );
        assert!(
            server.side_effects.snapshot().is_zero(),
            "publication has no launch side effects"
        );
    });
}
