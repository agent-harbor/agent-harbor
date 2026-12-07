// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP1** (review regression): the server's executor
//! **refuses to launch** a session whose Extension set fails the final
//! enablement-resolution step, instead of logging the failure and launching
//! the agent without its Extensions (`specs/Extensions.md` §"Slots": "Each
//! failure is a configuration error reported before session launch").
//!
//! [`test_executor_refuses_a_session_whose_extensions_do_not_resolve`] drives
//! the production `TaskExecutor::start_task` over a real (in-memory SQLite)
//! database and a real Extension store under `$AH_HOME/extensions`: the
//! organization's `extensions` fragment enables one `branching-model`
//! provider and the task's `extensions.with` adds a second. The launch is
//! refused with the explained failure (both providers, both origins), the
//! session is `failed`, and its own event record carries the reason.
//!
//! # Mocks
//!
//! None. No agent is started: the refusal comes before the launch, which is
//! what the test proves.

#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_api_contract::{
    CreateTaskRequest, ExtensionsRequest, ExtensionsWithEntry, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent,
};
use ah_rest_server::executor::TaskExecutor;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};

/// A per-test log, whose path is printed only on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ep1-executor");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// Install a `branching-model` provider declaring the slot's full contract.
fn install_branching_provider(store: &Path, name: &str) {
    let dir = store.join(name);
    std::fs::create_dir_all(dir.join("skills")).expect("create the Extension");
    std::fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"EP1 {name}\"\n\
             categories = [\"practice\"]\nprovides = [\"branching-model\"]\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n\n\
             [[options]]\nkey = \"landing-branch\"\ntype = \"string\"\n\n\
             [[options]]\nkey = \"publish-landing-branch-on-start\"\ntype = \"bool\"\n\
             default = false\n"
        ),
    )
    .expect("write the manifest");
    std::fs::write(
        dir.join("skills").join(format!("{name}.md")),
        format!("# {name}\n"),
    )
    .expect("write the skill");
}

fn task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "ep1 executor refusal".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        // In place: the workspace needs no snapshot provider, so the launch
        // reaches Extension consumption on any host.
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

#[tokio::test]
async fn test_executor_refuses_a_session_whose_extensions_do_not_resolve() {
    let mut log = TestLog::new("refuses-unresolvable-extensions");
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create the workspace");
    install_branching_provider(&home.join("extensions"), "fb-practice");
    install_branching_provider(&home.join("extensions"), "abw-practice");
    // SAFETY: set before the executor or any other thread reads the
    // environment; nextest runs each test in its own process.
    unsafe { std::env::set_var("AH_HOME", &home) };

    let db = Arc::new(Database::open_in_memory().await.expect("database"));
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None);
    // The task adds the second provider; the request is stored with the session.
    let mut request = task_request(&workspace);
    request.extensions = Some(ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name("fb-practice")],
        ..ExtensionsRequest::default()
    });
    let session_id = store
        .create_session(&request)
        .await
        .expect("create the session")
        .pop()
        .expect("one session");
    let org = store
        .get_session(&session_id)
        .await
        .expect("read the session")
        .expect("the session exists")
        .session
        .org_id
        .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());

    // The organization enables one provider; the task adds the other.
    ConfigFragmentsStore::new(db.pool())
        .upsert_fragment(
            &org,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
                document: serde_json::json!({ "extensions": { "abw-practice": { "enabled": true } } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("write the org fragment");

    let outcome = executor.start_task(&session_id).await;
    log.record(format!("start_task -> {outcome:?}"));
    let error = format!("{:#}", outcome.expect_err("the launch is refused"));
    for needle in [
        &format!("refusing to launch session {session_id}") as &str,
        "Extension enablement does not resolve",
        "exclusive slot 'branching-model' has 2 effective providers",
        "'abw-practice' (extensions.abw-practice.enabled = true at db-org scope)",
        "'fb-practice' (--with fb-practice (launch override))",
    ] {
        assert!(error.contains(needle), "missing {needle:?} in: {error}");
    }

    let session = store
        .get_session(&session_id)
        .await
        .expect("read the session")
        .expect("the session exists");
    log.record(format!("status: {:?}", session.session.status));
    assert_eq!(
        session.session.status.to_string(),
        "failed",
        "the refused session is failed"
    );
    let events = store.get_session_events(&session_id).await.expect("events");
    log.record(format!("events: {events:#?}"));
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::Error(error) if String::from_utf8_lossy(&error.message)
                .contains("exclusive slot 'branching-model'")
        )),
        "the session's own record carries the refusal: {events:?}"
    );
}
