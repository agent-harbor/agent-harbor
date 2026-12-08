// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::Database;
use ah_rest_api_contract::{CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
use ah_rest_server::{
    executor::TaskExecutor,
    models::{DatabaseSessionStore, SessionStore},
};
use std::sync::Arc;
use std::{fs::File, io::Write, path::PathBuf};

struct FailureLog {
    path: PathBuf,
    file: File,
}

impl FailureLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-task-controller-{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create task-controller test log");
        Self { path, file }
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn make_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "pause me".into(),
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
        workspace_path: None,
        working_copy_mode: None,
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
        task_executor: None, // Uses default (native for API)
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

/// Verifies task controller pause/resume updates session status.
#[tokio::test]
async fn task_controller_pause_resume_updates_status() {
    let db = Arc::new(Database::open_in_memory().await.expect("db"));
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

    let request = make_request();
    let ids = session_store.create_session(&request).await.expect("session create");
    let session_id = ids.first().cloned().expect("id");

    executor.pause_task(&session_id).await.expect("pause");
    let paused = session_store.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(paused.session.status.to_string(), "paused");

    executor.resume_task(&session_id).await.expect("resume");
    let resumed = session_store.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(resumed.session.status.to_string(), "running");
}

/// Verifies terminal injection reports a missing recorder and never records a
/// false user-delivery event.
#[tokio::test]
async fn task_controller_inject_message_requires_a_recorder() {
    let mut log = FailureLog::new("inject-message-requires-recorder");
    let db = Arc::new(Database::open_in_memory().await.expect("db"));
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None);

    let request = make_request();
    let ids = session_store.create_session(&request).await.expect("session create");
    let session_id = ids.first().cloned().expect("id");

    let result = executor.inject_message(&session_id, "hello world").await;
    let events = session_store.get_session_events(&session_id).await.expect("events");
    let _ = writeln!(log.file, "result={result:?} events={events:?}");

    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.to_string().contains("no recorder connection")),
        "missing recorder must propagate: {result:?}"
    );
    assert!(
        events.iter().all(|event| !matches!(
            event,
            ah_rest_api_contract::SessionEvent::Log(log)
                if String::from_utf8_lossy(&log.message).contains("hello world")
        )),
        "failed terminal injection must not be recorded as delivered"
    );
}
