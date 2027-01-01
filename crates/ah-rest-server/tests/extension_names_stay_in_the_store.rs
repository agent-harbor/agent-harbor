// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension named in a REST task's `extensions` selection is looked up in
//! the Extension store by its name alone. A name with a `..` component, an
//! absolute path, a separator, or the name of an entry of the store that is a
//! link names no Extension: the task naming it is refused, and nothing is
//! loaded from the folder such a name would lead to, for the task's own set
//! and for a role's set alike. A version pin (`name@version`) never becomes a
//! path either.
//!
//! The tests create the task the way `task_create_extensions_consume.rs`
//! does: the production session store creates the session from a
//! `CreateTaskRequest`, and the production executor starts it
//! (`TaskExecutor::start_task`), which resolves the selection through the
//! enablement steps (connector expansion, the enablement resolver, the final
//! step, the role resolver) and materializes it into the task's workspace.
//! The Extension store is the production one (`AH_HOME/extensions`) over real
//! directories, and every folder a name could lead to holds a valid
//! `extension.toml` whose skill carries a marker, so a load is seen in the
//! workspace. One stand-in, because no `ah` binary is built for this crate's
//! tests: the `ah` the executor spawns (`AH_BIN`) is a script that exits.
//!
//! Each test also launches a task naming a plain Extension in the store, as a
//! control that the launch materializes Extensions at all.
//!
//! `the_task_route_takes_the_selection_as_sent` posts such a selection to
//! `POST /api/v1/tasks` on the real router: the route stores the selection,
//! and its names are judged where the launch resolves them.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::AgentSoftware;
use ah_local_db::Database;
use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry, RoleExtensionsRequest};
use ah_rest_server::executor::TaskExecutor;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};

/// Write a skill-only Extension into `dir`, its manifest naming it `name` and
/// its skill carrying `marker-<name>`, with the record that a known publisher
/// signed it: a task that is refused is refused for the name it gives.
fn write_extension(dir: &Path, name: &str) {
    use ah_extensions::provenance::{ExtensionProvenance, InstallSource};
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} helper\"\n\
             [[skills]]\npath = \"SKILL.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\nmarker-{name}\n"),
    )
    .unwrap();
    let extension = ah_extensions::load_extension(dir).expect("the Extension loads");
    let identity = extension.version_identity().to_string();
    ExtensionProvenance::known_publisher(InstallSource::Marketplace, "us", identity)
        .write_to_store_dir(dir)
        .expect("record the publisher");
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
                stack.push(path);
            } else if std::fs::read_to_string(&path).map(|c| c.contains(needle)).unwrap_or(false) {
                out.push(path);
            }
        }
    }
    out
}

/// A REST task request for one Claude session in `workspace`, in place, with
/// the Extension selection `extensions`.
fn task_request(
    workspace: &Path,
    extensions: ExtensionsRequest,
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
        prompt: "extension names".into(),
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
        extensions: Some(extensions),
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

/// The task's own selection: `with` the given entries.
fn task_set(with: Vec<ExtensionsWithEntry>) -> ExtensionsRequest {
    ExtensionsRequest {
        with,
        ..ExtensionsRequest::default()
    }
}

/// A selection adding `entry` to the `reviewer` role's set only.
fn role_set(entry: ExtensionsWithEntry) -> ExtensionsRequest {
    ExtensionsRequest {
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![entry],
                without: Vec::new(),
            },
        )]),
        ..ExtensionsRequest::default()
    }
}

/// One test's folders: `<tmp>/home` is `AH_HOME` (the store is
/// `<tmp>/home/extensions`, holding the plain Extension `plain`).
struct Fixture {
    tmp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        write_extension(&home.join("extensions").join("plain"), "plain");
        let stand_in = tmp.path().join("ah");
        std::fs::write(&stand_in, "#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // SAFETY: set before the executor or any other thread reads the
        // environment; nextest runs each test in its own process.
        unsafe {
            std::env::set_var("AH_HOME", &home);
            std::env::set_var("AH_BIN", &stand_in);
        }
        Self { tmp }
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    fn store(&self) -> PathBuf {
        self.path().join("home").join("extensions")
    }

    /// Start a task with `extensions` in a new workspace `<tmp>/<label>`:
    /// the outcome of `start_task` and the workspace.
    async fn launch(
        &self,
        label: &str,
        extensions: ExtensionsRequest,
    ) -> (Result<(), String>, PathBuf) {
        let workspace = self.path().join(label);
        std::fs::create_dir_all(&workspace).unwrap();
        let db = Arc::new(Database::open_in_memory().await.expect("database"));
        let sessions = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&sessions), None);
        let session_id = sessions
            .create_session(&task_request(&workspace, extensions))
            .await
            .expect("create the session")
            .pop()
            .expect("one session");
        let outcome = executor.start_task(&session_id).await.map_err(|error| format!("{error:#}"));
        tracing::info!("{label}: start_task -> {outcome:?}");
        (outcome, workspace)
    }

    /// The control: a task naming the plain Extension `plain` materializes it.
    async fn control(&self) {
        let (outcome, workspace) = self.launch("control", task_set(vec!["plain".into()])).await;
        outcome.unwrap_or_else(|error| panic!("a task naming a plain Extension starts: {error}"));
        assert!(
            !files_containing(&workspace, "marker-plain").is_empty(),
            "the plain Extension's skill was materialized into the workspace"
        );
    }
}

/// A launch with a name that is not one plain component: nothing from the
/// folder it leads to (whose skill carries `marker`) reaches the workspace,
/// and the task is refused.
fn assert_refused_and_nothing_loaded(
    name: &str,
    marker: &str,
    outcome: &Result<(), String>,
    workspace: &Path,
) {
    let loaded = files_containing(workspace, marker);
    assert!(
        loaded.is_empty(),
        "the Extension name {name:?} names no Extension in the store, yet the files of the \
         folder it leads to were materialized: {loaded:?} (start_task: {outcome:?})"
    );
    assert!(
        outcome.is_err(),
        "a task naming the Extension {name:?}, which the store does not hold, is refused"
    );
}

#[tokio::test]
async fn a_plain_extension_name_is_loaded_from_the_store() {
    let fixture = Fixture::new();
    fixture.control().await;
    let (outcome, workspace) = fixture.launch("role", role_set("plain".into())).await;
    outcome.unwrap_or_else(|error| panic!("a role naming a plain Extension starts: {error}"));
    assert!(
        !files_containing(&workspace.join(".ah/roles/reviewer"), "marker-plain").is_empty(),
        "the plain Extension's skill was materialized under the role's root"
    );
}

#[tokio::test]
async fn an_extension_name_with_parent_components_names_no_extension() {
    let fixture = Fixture::new();
    // `<store>/../../outside-up` is `<tmp>/outside-up`.
    write_extension(&fixture.path().join("outside-up"), "outside-up");
    let name = "../../outside-up";
    let (outcome, workspace) = fixture.launch("task", task_set(vec![name.into()])).await;
    assert_refused_and_nothing_loaded(name, "marker-outside-up", &outcome, &workspace);
    fixture.control().await;
}

#[tokio::test]
async fn a_role_extension_name_with_parent_components_names_no_extension() {
    let fixture = Fixture::new();
    write_extension(&fixture.path().join("outside-up"), "outside-up");
    let name = "../../outside-up";
    let (outcome, workspace) = fixture.launch("role", role_set(name.into())).await;
    assert_refused_and_nothing_loaded(name, "marker-outside-up", &outcome, &workspace);
    fixture.control().await;
}

#[tokio::test]
async fn an_absolute_extension_name_names_no_extension() {
    let fixture = Fixture::new();
    let outside = fixture.path().join("outside-abs");
    write_extension(&outside, "outside-abs");
    let name = outside.to_string_lossy().to_string();
    assert!(Path::new(&name).is_absolute());
    let (outcome, workspace) = fixture.launch("task", task_set(vec![name.as_str().into()])).await;
    assert_refused_and_nothing_loaded(&name, "marker-outside-abs", &outcome, &workspace);
    fixture.control().await;
}

#[tokio::test]
async fn an_extension_name_holding_a_separator_names_no_extension() {
    let fixture = Fixture::new();
    // A folder two levels down in the store: `nested/inner` is not a name.
    write_extension(&fixture.store().join("nested").join("inner"), "inner");
    let name = "nested/inner";
    let (outcome, workspace) = fixture.launch("task", task_set(vec![name.into()])).await;
    assert_refused_and_nothing_loaded(name, "marker-inner", &outcome, &workspace);
    fixture.control().await;
}

#[tokio::test]
async fn a_version_pin_never_becomes_a_path() {
    let fixture = Fixture::new();
    // `<store>/plain/../../outside-version` is `<tmp>/home/outside-version`,
    // and `<store>/../../outside-version` is `<tmp>/outside-version`.
    write_extension(
        &fixture.path().join("home").join("outside-version"),
        "outside-version",
    );
    write_extension(&fixture.path().join("outside-version"), "outside-version");
    let entry = ExtensionsWithEntry {
        name: "plain".to_string(),
        version: Some("../../outside-version".to_string()),
        options: None,
    };
    let (outcome, workspace) = fixture.launch("task", task_set(vec![entry])).await;
    let loaded = files_containing(&workspace, "marker-outside-version");
    assert!(
        loaded.is_empty(),
        "a version pin was used as a path: {loaded:?} (start_task: {outcome:?})"
    );
    tracing::info!(
        "version pin: plain materialized: {}",
        !files_containing(&workspace, "marker-plain").is_empty()
    );
    fixture.control().await;
}

/// An entry of the store that is a link to a folder outside it names no
/// Extension: the task is refused, says that the name is a link, and does not
/// say where it leads.
#[tokio::test]
async fn a_store_entry_that_is_a_link_names_no_extension() {
    let fixture = Fixture::new();
    let target = fixture.path().join("linked-target");
    write_extension(&target, "linked");
    std::os::unix::fs::symlink(&target, fixture.store().join("linked")).unwrap();
    let (outcome, workspace) = fixture.launch("task", task_set(vec!["linked".into()])).await;
    assert_refused_and_nothing_loaded("linked", "marker-linked", &outcome, &workspace);
    let why = outcome.unwrap_err();
    assert!(
        why.contains("linked is a link in the Extension store") && !why.contains("linked-target"),
        "the refusal names the link and not where it leads: {why}"
    );
    fixture.control().await;
}

/// `POST /api/v1/tasks` on the real router takes a selection naming
/// Extensions by any text: the route stores it, and its names are judged
/// where the launch resolves them (the tests above).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_task_route_takes_the_selection_as_sent() {
    use ah_rest_server::{
        DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    // SAFETY: set before the server or any other thread reads the
    // environment; nextest runs each test in its own process.
    unsafe {
        std::env::set_var("AH_HOME", tmp.path().join("home"));
    }
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: DeploymentMode::SingleUser,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let body = serde_json::json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
        "extensions": {
            "with": ["../../outside-up", "/outside-abs", "nested/inner", "plain@../../outside-version"],
            "roles": { "reviewer": { "with": ["../../outside-up"] } },
        },
    });
    let response = client
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&body)
        .send()
        .await
        .expect("post");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    tracing::info!("POST /api/v1/tasks -> {status}: {text}");
    handle.abort();
    assert_eq!(status, reqwest::StatusCode::CREATED, "{text}");
}
