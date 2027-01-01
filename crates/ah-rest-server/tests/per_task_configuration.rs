// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CKS-M2: the daemon resolves each task's configuration from that task's
//! inputs (`specs/Configuration.md` § "Key scopes" → "Per-task resolution"),
//! never from the directory it runs in, and hands the same inputs to the
//! launch it starts.
//!
//! - `one_daemon_two_workspaces_each_task_gets_its_own_configuration`: one
//!   executor, started in a third directory, launches a task in each of two
//!   workspaces whose workspace files set an Extension option and whose
//!   repository files set `inbox.default-priority`. The daemon's own reader
//!   (Extension materialization) applies each workspace's option to its own
//!   task, and each launch is handed inputs that resolve to its workspace's
//!   values and to the same host value.
//! - `a_task_resolution_includes_the_workspace_file`: a `[telemetry.otel]`
//!   table set only in an enrolled workspace file reaches the daemon's
//!   per-task telemetry reader, which hands it to the launch.
//!
//! The executor, the session store, the database (in memory), the Extension
//! store, the workspaces (Git repositories with `.ah-workspace` markers) and
//! the configuration loader are the production ones over real directories.
//! One stand-in, because no `ah` binary is built for this crate's tests: the
//! `ah` the executor spawns (`AH_BIN`, the production seam naming it) is a
//! script that records its arguments, the telemetry table it was handed and
//! the task configuration file it was named, and exits. Resolving that file
//! with the launcher's resolver (`resolve_task_configuration`) is the
//! launcher's half; `ah-cli`'s
//! `the_daemon_and_the_launched_process_resolve_the_same_layers` runs it
//! through the launcher's own configuration loading.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::AgentSoftware;
use ah_local_db::Database;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry};
use ah_rest_server::executor::TaskExecutor;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::task_config::{TaskConfigInputs, resolve_task_configuration};

/// The stand-in for the `ah` the executor spawns: one JSON line per start
/// with its arguments, its working directory, the telemetry table and the
/// contents of the task configuration file it was named.
const STAND_IN_AH: &str = r#"#!/usr/bin/env python3
import json, os, sys
named = os.environ.get("AH_TASK_CONFIG")
contents = None
if named:
    with open(named) as f:
        contents = f.read()
with open(os.environ["CKS_STAND_IN_AH_LOG"], "a") as f:
    f.write(json.dumps({
        "argv": sys.argv[1:],
        "cwd": os.getcwd(),
        "otel": os.environ.get("AH_TELEMETRY_OTEL"),
        "task_config": contents,
    }) + "\n")
"#;

/// Run `git` in `dir`, failing the test when it fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=cks",
            "-c",
            "user.email=cks@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A workspace at `root`: a Git repository with an `.ah-workspace` marker
/// (naming `uid` when given), the workspace file `workspace_toml` and the
/// repository file `repo_toml`, all committed. Answers the commit.
fn workspace(
    root: &Path,
    uid: Option<&ah_core::workspace::WorkspaceUid>,
    workspace_toml: &str,
    repo_toml: &str,
) -> String {
    std::fs::create_dir_all(root.join(".agents")).expect("mkdir .agents");
    git(root, &["init", "-q"]);
    ah_core::workspace::write_workspace_config(
        root,
        &ah_core::workspace::WorkspaceConfig {
            id: uid.cloned(),
            ..Default::default()
        },
    )
    .expect("write the workspace marker");
    std::fs::write(root.join(".agents/workspace.toml"), workspace_toml).expect("workspace file");
    std::fs::write(root.join(".agents/config.toml"), repo_toml).expect("repository file");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "workspace"]);
    git(root, &["rev-parse", "HEAD"])
}

/// Write an Extension `name` whose skill interpolates a `greeting` option
/// (default `hello`), so the option a task's configuration sets is
/// observable in what the daemon materializes. It is recorded as signed by a
/// known publisher: a server starts no task with another.
fn write_option_extra(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} helper\"\n\
             [[skills]]\npath = \"SKILL.md\"\n\
             [[options]]\nkey = \"greeting\"\ntype = \"string\"\ndefault = \"hello\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\ngreeting = ${{options.greeting}}\n"),
    )
    .unwrap();
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(&dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&dir)
    .unwrap();
}

/// Every file under `root` whose contents contain `needle`.
fn files_containing(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == ".git") {
                    continue;
                }
                stack.push(path);
            } else if std::fs::read_to_string(&path).map(|c| c.contains(needle)).unwrap_or(false) {
                out.push(path);
            }
        }
    }
    out
}

/// A REST task request for one Claude session working in place in
/// `workspace`, naming `extension` in `extras.with` when given.
fn task_request(
    workspace: &Path,
    extension: Option<&str>,
) -> ah_rest_api_contract::CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "cks-m2 per-task configuration".into(),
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
        extensions: extension.map(|name| ExtensionsRequest {
            with: vec![ExtensionsWithEntry::name(name)],
            ..ExtensionsRequest::default()
        }),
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

/// The per-user locations, the stand-in `ah` and the daemon's working
/// directory of one test.
struct Host {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    launches: PathBuf,
}

impl Host {
    /// Point `AH_HOME` at a private directory holding `user_toml`, `AH_BIN`
    /// at the stand-in, and the process working directory at a third
    /// directory that is in no workspace and holds a configuration of its
    /// own, which no task may read.
    fn enter(user_toml: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::write(home.join("config.toml"), user_toml).expect("user file");
        let stand_in = root.join("ah");
        std::fs::write(&stand_in, STAND_IN_AH).expect("stand-in");
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let launches = root.join("launches.jsonl");
        let daemon_dir = root.join("daemon-cwd");
        std::fs::create_dir_all(daemon_dir.join(".agents")).expect("daemon dir");
        git(&daemon_dir, &["init", "-q"]);
        std::fs::write(
            daemon_dir.join(".agents/config.toml"),
            "[inbox]\ndefault-priority = \"urgent\"\n",
        )
        .expect("daemon directory configuration");
        // SAFETY: set before the executor or any other thread reads the
        // environment; nextest runs each test in its own process.
        unsafe {
            std::env::set_var("AH_HOME", &home);
            std::env::set_var("AH_BIN", &stand_in);
            std::env::set_var("CKS_STAND_IN_AH_LOG", &launches);
            std::env::remove_var(ah_rest_server::task_config::TASK_CONFIG_ENV);
            std::env::remove_var("AH_TELEMETRY_OTEL");
        }
        std::env::set_current_dir(&daemon_dir).expect("enter the daemon's directory");
        Self {
            _tmp: tmp,
            root,
            home,
            launches,
        }
    }

    /// The recorded start whose working directory or `--cwd` is `workspace`,
    /// waiting for it: the launcher may start a moment after `start_task`
    /// returns.
    async fn launch_in(&self, workspace: &Path) -> serde_json::Value {
        let workspace = workspace.to_string_lossy().into_owned();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let text = std::fs::read_to_string(&self.launches).unwrap_or_default();
            let found = text
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|launch| {
                    launch["cwd"].as_str() == Some(workspace.as_str())
                        || launch["argv"]
                            .as_array()
                            .is_some_and(|argv| argv.iter().any(|a| a.as_str() == Some(&workspace)))
                });
            if let Some(found) = found {
                return found;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no launch in {workspace}; recorded:\n{text}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

/// Start `session_id` and fail with the session's events when it is refused.
async fn start(
    executor: &TaskExecutor,
    sessions: &DatabaseSessionStore,
    session_id: &str,
    log: &mut failure_log::FailureLog,
) {
    let outcome = executor.start_task(session_id).await;
    let events = sessions.get_session_events(session_id).await.expect("events");
    log.record(format_args!(
        "{session_id}: start_task -> {outcome:?}\nevents: {events:#?}"
    ));
    outcome.unwrap_or_else(|error| panic!("the launch of {session_id} is refused: {error:#}"));
}

/// The value at dotted `key` of `json`.
fn at<'a>(json: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    key.split('.').fold(json, |node, part| &node[part])
}

/// CKS-M2 verification 1. One daemon, started in a third directory, launches
/// a task in each of two workspaces whose workspace files set an Extension
/// option and whose repository files set a task key; each task gets its own
/// values, in the daemon's own reader and in the inputs its launch is handed,
/// and both get the same host value. The milestone's "sandbox narrowing" is a
/// plain `task` key here: per-task narrowing of `host-narrowable` keys awaits
/// operator approval.
#[tokio::test]
#[serial_test::serial(env)]
async fn one_daemon_two_workspaces_each_task_gets_its_own_configuration() {
    let mut log = failure_log::FailureLog::new(
        "per_task_configuration",
        "one_daemon_two_workspaces_each_task_gets_its_own_configuration",
    );
    let host = Host::enter("[repository-fetcher]\ninterval = \"7m\"\n");
    write_option_extra(&host.home.join("extensions"), "delta");
    let mut roots = Vec::new();
    for (name, greeting, priority) in [("a", "from-a", "high"), ("b", "from-b", "low")] {
        let root = host.root.join(format!("workspace-{name}"));
        workspace(
            &root,
            None,
            &format!(
                "[extensions.delta.options]\ngreeting = \"{greeting}\"\n\
                 [repository-fetcher]\ninterval = \"1m\"\n"
            ),
            &format!("[inbox]\ndefault-priority = \"{priority}\"\n"),
        );
        roots.push((root, greeting, priority));
    }

    let db = Arc::new(Database::open_in_memory().await.expect("database"));
    let sessions = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&sessions), None);
    for (root, _, _) in &roots {
        let session_id = sessions
            .create_session(&task_request(root, Some("delta")))
            .await
            .expect("create the session")
            .pop()
            .expect("one session");
        start(&executor, &sessions, &session_id, &mut log).await;
    }

    for (root, greeting, priority) in &roots {
        // The daemon's own reader: the Extension it materialized into the
        // task's workspace carries that workspace's option.
        assert!(
            !files_containing(root, &format!("greeting = {greeting}")).is_empty(),
            "{}: the daemon materialized delta with the workspace file's option",
            root.display()
        );
        for other in ["hello", "from-a", "from-b"].iter().filter(|other| *other != greeting) {
            assert!(
                files_containing(root, &format!("greeting = {other}")).is_empty(),
                "{}: no other value of the option reached the task ({other})",
                root.display()
            );
        }

        // The launch: named the inputs, which resolve to the task's values.
        let launch = host.launch_in(root).await;
        log.record(format_args!("launch in {}: {launch}", root.display()));
        let contents = launch["task_config"].as_str().unwrap_or_else(|| {
            panic!(
                "the launch in {} was named its task configuration: {launch}",
                root.display()
            )
        });
        let inputs: TaskConfigInputs = serde_json::from_str(contents).expect("the inputs parse");
        assert_eq!(inputs.workspace_root.as_deref(), Some(root.as_path()));
        let resolved = resolve_task_configuration(&inputs, None, None, &[])
            .expect("the launch's inputs resolve")
            .resolved;
        assert_eq!(
            at(&resolved.json, "extensions.delta.options.greeting"),
            &serde_json::json!(greeting),
            "the workspace file's option"
        );
        assert_eq!(
            at(&resolved.json, "inbox.default-priority"),
            &serde_json::json!(priority),
            "the repository file's task key, not the daemon directory's"
        );
        assert_eq!(
            at(&resolved.json, "repository-fetcher.interval"),
            &serde_json::json!("7m"),
            "the host value, the same for both tasks; the workspace file's is refused"
        );
    }
}

/// CKS-M2 verification 3. A task key set only in the enrolled workspace file
/// (`[telemetry.otel]`, which only a trusted layer may set) reaches the
/// daemon's own per-task reader, the session telemetry it hands the launch.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_task_resolution_includes_the_workspace_file() {
    let mut log = failure_log::FailureLog::new(
        "per_task_configuration",
        "a_task_resolution_includes_the_workspace_file",
    );
    let host = Host::enter("");
    let uid = ah_core::workspace::WorkspaceUid::generate();
    let root = host.root.join("workspace");
    let head = workspace(
        &root,
        Some(&uid),
        "[telemetry.otel]\nenabled = true\nendpoint = \"http://127.0.0.1:4318\"\n",
        "",
    );

    let db = Arc::new(Database::open_in_memory().await.expect("database"));
    {
        use ah_local_db::{
            AcceptedSource, Enrollment, EnrollmentState, SourceKind, WorkspaceCatalog,
        };
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let mut tx = db.begin_tenant_tx(org).await.expect("tenant transaction");
        let source = AcceptedSource {
            kind: SourceKind::Root,
            repository: Some(".".to_string()),
            path: Some(".agents/workspace.toml".to_string()),
            revision: Some(head),
            materializer: None,
        };
        WorkspaceCatalog::enroll(
            tx.as_mut(),
            org,
            None,
            uid.as_str(),
            Enrollment {
                name: "workspace",
                source: &source,
                principal: "local:cks",
                state: EnrollmentState::Enrolled,
            },
        )
        .await
        .expect("enroll the workspace");
        tx.commit().await.expect("commit");
    }
    let sessions = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&sessions), None);
    let session_id = sessions
        .create_session(&task_request(&root, None))
        .await
        .expect("create the session")
        .pop()
        .expect("one session");
    start(&executor, &sessions, &session_id, &mut log).await;

    let launch = host.launch_in(&root).await;
    log.record(format_args!("launch: {launch}"));
    let otel: serde_json::Value = serde_json::from_str(
        launch["otel"]
            .as_str()
            .unwrap_or_else(|| panic!("the launch was handed a telemetry table: {launch}")),
    )
    .expect("the table parses");
    assert_eq!(otel["enabled"], serde_json::json!(true), "{otel}");
    assert_eq!(
        otel["endpoint"],
        serde_json::json!("http://127.0.0.1:4318"),
        "the enrolled workspace file's table: {otel}"
    );
}
