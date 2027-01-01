// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The front and the stand-in agent are scripts.
#![cfg(unix)]

//! A task that picks no Extension, started by the REST server while the
//! configuration enables one (`specs/Extensions.md` § "Network egress for
//! third-party Extensions"). The server leaves such an Extension to the launcher
//! it starts, so these tests run both: the production `TaskExecutor`, and the
//! real `ah claude` with the arguments and the environment that it passes.
//!
//! Two parts aren't real. The server's `ah` (`AH_BIN`) is a front that drops the
//! recorder (`ah agent record … --`), which needs the server's sockets, and runs
//! the command behind it. The agent is a script, pinned with `AH_CLAUDE_BINARY`,
//! that says that it ran: a real one needs a login.
//!
//! Each test sets the environment of its process, so it needs one of its own:
//! nextest gives it that, and `serial` keeps them apart elsewhere.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_extensions::provenance::{ExtensionProvenance, InstallSource};
use ah_rest_api_contract::{CreateTaskRequest, SandboxConfig};
use ah_rest_server::models::SessionStore as _;
use private_daemon::{INHERITED_DAEMON_ENDPOINTS, PrivateDaemon};
use serial_test::serial;

#[path = "common/private_daemon.rs"]
mod private_daemon;

/// How long the launcher may take, on a loaded host with a debug build.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(180);

/// What the launcher said, and whether the agent ran.
struct Launched {
    said: String,
    agent_ran: bool,
}

fn write_script(path: &Path, text: &str) {
    ah_test_process_tree::write_executable(path, text).expect("write a script");
}

fn quoted(path: &Path) -> String {
    shell_words::quote(&path.to_string_lossy()).into_owned()
}

/// Install `tool`, which connects to a host, and enable it in the user's
/// configuration. `signed` tells whether a known publisher signed it.
fn install_and_enable(ah_home: &Path, signed: bool) {
    let dir = ah_home.join("extensions/tool");
    std::fs::create_dir_all(&dir).expect("the Extension's folder");
    std::fs::write(
        dir.join("extension.toml"),
        "name = \"tool\"\nversion = \"1.0.0\"\ndescription = \"tool\"\n\
         [[mcp_servers]]\nname = \"tool\"\ntype = \"http\"\nurl = \"https://mcp.tool.example/mcp\"\n\
         [requires]\nmcp = true\n",
    )
    .expect("the manifest");
    let record = if signed {
        let extension = ah_extensions::load_extension(&dir).expect("the Extension");
        let identity = extension.version_identity().to_string();
        ExtensionProvenance::known_publisher(InstallSource::Marketplace, "us", identity)
    } else {
        ExtensionProvenance::local_unsigned()
    };
    record.write_to_store_dir(&dir).expect("the record of the install");
    std::fs::write(
        ah_home.join("config.toml"),
        "[extensions.tool]\nenabled = true\n",
    )
    .expect("the user's configuration");
}

/// The front that the server starts as its `ah`. It answers every command but the
/// launch of the agent with success.
fn write_front(root: &Path, daemon: &PrivateDaemon) -> PathBuf {
    let agent = root.join("claude");
    write_script(
        &agent,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.322 (Claude Code)'; exit 0; fi\n\
             touch {}\n",
            quoted(&root.join("agent-ran"))
        ),
    );
    let mut command = Command::new("true");
    daemon.configure(&mut command);
    for name in INHERITED_DAEMON_ENDPOINTS {
        command.env_remove(name);
    }
    command
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env(
            "AH_MANAGED_CONFIG",
            ah_test_private_daemon::absent_managed_config(root),
        )
        .env("AH_TEST_HARNESS", "1");
    let environment: String = command
        .get_envs()
        .map(|(name, value)| {
            let name = name.to_string_lossy();
            value.map_or_else(
                || format!("unset {name}\n"),
                |value| format!("export {name}={}\n", quoted(Path::new(value))),
            )
        })
        .collect();
    let front = root.join("ah-front");
    write_script(
        &front,
        &format!(
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *' -- '*)\n\
             while [ \"$1\" != -- ]; do shift; done\n\
             shift 2\n\
             ;;\n\
             esac\n\
             [ \"$1\" = claude ] || exit 0\n\
             {environment}\
             {ah} \"$@\" --no-monitoring > {said} 2>&1 < /dev/null\n\
             code=$?\n\
             echo \"$code\" > {exit}.new\n\
             mv {exit}.new {exit}\n\
             exit \"$code\"\n",
            ah = quoted(Path::new(env!("CARGO_BIN_EXE_ah"))),
            said = quoted(&root.join("said")),
            exit = quoted(&root.join("exit")),
        ),
    );
    front
}

/// A task that picks no Extension.
fn task(workspace: &Path, sandbox: Option<SandboxConfig>) -> CreateTaskRequest {
    use ah_rest_api_contract::{RepoConfig, RepoMode, RuntimeConfig, RuntimeType};

    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "a task without Extensions".to_string(),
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
        sandbox,
        secret_shielding: None,
        sudo: None,
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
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
        origin: None,
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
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

/// Start a task through the server's executor while the configuration enables
/// `tool`, `signed` or not; `without_a_sandbox` is what the task asks for.
fn launch(signed: bool, without_a_sandbox: bool) -> Launched {
    let scratch = tempfile::tempdir().expect("a folder");
    let root = scratch.path().canonicalize().expect("the folder");
    let (ah_home, workspace) = (root.join("ah-home"), root.join("workspace"));
    for dir in [&workspace, &root.join("home")] {
        std::fs::create_dir_all(dir).expect("a folder");
    }
    install_and_enable(&ah_home, signed);
    let daemon = PrivateDaemon::new(&ah_home);
    let front = write_front(&root, &daemon);
    // SAFETY: no other thread exists yet, and the runtime below starts the first
    // one.
    unsafe {
        std::env::set_var("AH_HOME", &ah_home);
        std::env::set_var("AH_BIN", &front);
        std::env::set_var(
            "AH_MANAGED_CONFIG",
            ah_test_private_daemon::absent_managed_config(&root),
        );
        std::env::set_var("AH_TEST_HARNESS", "1");
    }
    let sandbox = without_a_sandbox.then(|| SandboxConfig {
        profile: Some("disabled".to_string()),
        ..SandboxConfig::default()
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("a database"));
        let sessions = Arc::new(ah_rest_server::models::DatabaseSessionStore::new(
            Arc::clone(&db),
        ));
        let executor = ah_rest_server::executor::TaskExecutor::new(db, Arc::clone(&sessions), None);
        let session = sessions
            .create_session(&task(&workspace, sandbox))
            .await
            .expect("create the session")
            .pop()
            .expect("one session");
        let started = executor.start_task(&session).await;
        let deadline = Instant::now() + LAUNCH_DEADLINE;
        while !root.join("exit").is_file() {
            assert!(
                Instant::now() < deadline,
                "the server's launcher didn't end; start_task: {started:?}; it said: {}",
                std::fs::read_to_string(root.join("said")).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    Launched {
        said: std::fs::read_to_string(root.join("said")).expect("what the launcher said"),
        agent_ran: root.join("agent-ran").exists(),
    }
}

/// The launcher starts in its own sandbox, whose network it would turn off for
/// the third-party Extension; that one asks for the network, so it refuses.
#[test]
#[serial]
fn a_task_does_not_start_with_a_configured_third_party_extension_that_needs_the_network() {
    let launched = launch(false, false);
    assert!(
        launched.said.contains("[\"tool\"] are third-party")
            && launched.said.contains("a session with them has no network"),
        "not refused: {}",
        launched.said
    );
    assert!(!launched.agent_ran, "the agent ran: {}", launched.said);
}

/// A task that turned the sandbox off has nothing that limits its network.
#[test]
#[serial]
fn a_task_without_a_sandbox_does_not_start_with_a_configured_third_party_extension() {
    let launched = launch(false, true);
    assert!(
        launched.said.contains("[\"tool\"] are third-party")
            && launched
                .said
                .contains("the network of a session without a sandbox can't be limited"),
        "not refused: {}",
        launched.said
    );
    assert!(!launched.agent_ran, "the agent ran: {}", launched.said);
}

/// The same task starts its agent when a known publisher signed the Extension.
#[test]
#[serial]
fn a_task_starts_with_a_configured_extension_of_a_known_publisher() {
    let launched = launch(true, true);
    assert!(
        launched.agent_ran,
        "the agent didn't run: {}",
        launched.said
    );
}
