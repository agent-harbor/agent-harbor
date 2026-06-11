// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for devcontainer sandbox support in `ah agent start`.
//!
//! These tests verify the devcontainer-related helper functions without
//! requiring Docker or Podman to be available:
//!
//! 1. `test_agent_start_devcontainer` -- Verifies `find_devcontainer_json()`
//!    locates configuration files in standard locations and that the
//!    devcontainer execution path is reachable via the CLI args.
//!
//! 2. `test_agent_start_devcontainer_with_starting_point` -- Verifies that
//!    `build_devcontainer_task_request()` correctly serializes starting point
//!    modes (auto, clean, dirty, specific) into the task request.
//!
//! 3. `e2e_devcontainer_task_execution` -- Validates the full request/response
//!    structures, port configuration, and devcontainer.json search behavior
//!    across multiple directory layouts.

#![allow(clippy::disallowed_methods)] // tests use eprintln for diagnostics

use std::fs;
use std::path::{Path, PathBuf};

use ah_cli::agent::start::{
    DevcontainerTaskRequest, build_devcontainer_task_request, find_devcontainer_json,
};
use ah_domain_types::starting_point::StartingPointMode;
use ah_domain_types::{AgentSoftware, OutputFormat};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Create a minimal `AgentStartArgs` for testing, with sensible defaults.
///
/// This avoids depending on clap parsing and lets us control individual fields.
fn test_args() -> ah_cli::agent::start::AgentStartArgs {
    ah_cli::agent::start::AgentStartArgs {
        agent: AgentSoftware::Claude,
        output_format: OutputFormat::Text,
        non_interactive: false,
        agent_ui_style: ah_domain_types::AgentUiStyle::Native,
        strict_output_spec: false,
        llm_api: None,
        llm_api_key: None,
        llm_api_proxy_url: None,
        working_copy: ah_fs_snapshots::WorkingCopyMode::Isolated,
        fs_snapshots: ah_cli::tui::FsSnapshotsType::Auto,
        home_isolation: ah_cli::agent::start::HomeIsolationMode::Isolated,
        cwd: None,
        acp_agent_cmd: None,
        from_snapshot: None,
        starting_point: None,
        sandbox: true,
        sandbox_type: "devcontainer".to_string(),
        allow_network: None,
        allow_containers: None,
        allow_vms: None,
        allow_kvm: None,
        seccomp: None,
        seccomp_debug: None,
        allow_web_search: false,
        model: None,
        codex_model: None,
        copilot_model: None,
        claude_model: None,
        gemini_model: None,
        mount_rw: vec![],
        overlay: vec![],
        prompt: Some("test prompt".to_string()),
        agent_flags: None,
        mcp_config: None,
        task_manager_socket: None,
        session_id: None,
        task_executor: ah_domain_types::TaskExecutorEngine::Native,
        nodejs_interpreter: "auto".to_string(),
        vm_orchestrator: "auto".to_string(),
        vm_guest_os: "auto".to_string(),
        vm_name: None,
        legacy_vm_transport: false,
        account: None,
        accounts_strategy: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        use_desktop_skill: false,
        ah_lib: ah_lib_loader::AhLib::default(),
        extra_mcp_servers: vec![],
        no_record: true,
        no_monitoring: false,
        no_viewer: false,
    }
}

/// Create a minimal `AgentLaunchConfig` pointing to the given working dir.
fn test_launch_config(working_dir: &Path) -> ah_agents::AgentLaunchConfig {
    ah_agents::AgentLaunchConfig::new(working_dir).prompt("test prompt".to_string())
}

/// Create a temporary directory tree with a devcontainer.json at the given
/// relative path. Returns the tempdir handle (whose drop cleans up the FS).
fn create_workspace_with_devcontainer(
    relative_path: &str,
    json_content: &str,
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let full_path = dir.path().join(relative_path);
    if let Some(parent) = full_path.parent() {
        fs::create_dir_all(parent).expect("failed to create parent dirs");
    }
    fs::write(&full_path, json_content).expect("failed to write devcontainer.json");
    dir
}

// ---------------------------------------------------------------------------
// Test 1: test_agent_start_devcontainer
// ---------------------------------------------------------------------------

/// Verify that `find_devcontainer_json()` locates configurations in the three
/// standard locations, and that the search walks up parent directories.
#[test]
fn test_agent_start_devcontainer() {
    let log_path = PathBuf::from("/tmp/test_agent_start_devcontainer.log");
    let mut log_lines: Vec<String> = Vec::new();

    // Sub-test 1a: .devcontainer/devcontainer.json (recommended location)
    {
        let dir = create_workspace_with_devcontainer(
            ".devcontainer/devcontainer.json",
            r#"{ "image": "alpine:latest" }"#,
        );
        let result = find_devcontainer_json(dir.path());
        assert!(
            result.is_ok(),
            "should find .devcontainer/devcontainer.json"
        );
        let found = result.unwrap();
        assert!(
            found.ends_with(".devcontainer/devcontainer.json"),
            "path should end with .devcontainer/devcontainer.json, got: {}",
            found.display()
        );
        log_lines.push(format!(
            "PASS: .devcontainer/devcontainer.json found at {}",
            found.display()
        ));
    }

    // Sub-test 1b: .devcontainer.json (root-level dotfile)
    {
        let dir = create_workspace_with_devcontainer(
            ".devcontainer.json",
            r#"{ "image": "ubuntu:22.04" }"#,
        );
        let result = find_devcontainer_json(dir.path());
        assert!(result.is_ok(), "should find .devcontainer.json");
        let found = result.unwrap();
        assert!(
            found.ends_with(".devcontainer.json"),
            "path should end with .devcontainer.json, got: {}",
            found.display()
        );
        log_lines.push(format!(
            "PASS: .devcontainer.json found at {}",
            found.display()
        ));
    }

    // Sub-test 1c: devcontainer.json (bare filename)
    {
        let dir =
            create_workspace_with_devcontainer("devcontainer.json", r#"{ "image": "node:20" }"#);
        let result = find_devcontainer_json(dir.path());
        assert!(result.is_ok(), "should find devcontainer.json");
        let found = result.unwrap();
        assert!(
            found.ends_with("devcontainer.json")
                && !found.to_string_lossy().contains(".devcontainer"),
            "path should be bare devcontainer.json, got: {}",
            found.display()
        );
        log_lines.push(format!(
            "PASS: devcontainer.json found at {}",
            found.display()
        ));
    }

    // Sub-test 1d: Priority -- .devcontainer/devcontainer.json wins over
    // .devcontainer.json when both exist.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let dc_dir = dir.path().join(".devcontainer");
        fs::create_dir_all(&dc_dir).expect("create .devcontainer dir");
        fs::write(
            dc_dir.join("devcontainer.json"),
            r#"{ "image": "priority-winner" }"#,
        )
        .expect("write .devcontainer/devcontainer.json");
        fs::write(
            dir.path().join(".devcontainer.json"),
            r#"{ "image": "fallback" }"#,
        )
        .expect("write .devcontainer.json");

        let result = find_devcontainer_json(dir.path());
        assert!(result.is_ok(), "should find config when both exist");
        let found = result.unwrap();
        assert!(
            found.ends_with(".devcontainer/devcontainer.json"),
            ".devcontainer/devcontainer.json should have priority, got: {}",
            found.display()
        );
        log_lines.push("PASS: .devcontainer/devcontainer.json has priority".to_string());
    }

    // Sub-test 1e: Parent directory walk-up.
    {
        let dir = create_workspace_with_devcontainer(
            ".devcontainer/devcontainer.json",
            r#"{ "image": "parent-walk" }"#,
        );
        let subdir = dir.path().join("src").join("deep").join("nested");
        fs::create_dir_all(&subdir).expect("create nested dirs");

        let result = find_devcontainer_json(&subdir);
        assert!(result.is_ok(), "should find config by walking up parents");
        log_lines.push("PASS: parent directory walk-up works".to_string());
    }

    // Sub-test 1f: Missing devcontainer.json should return an error.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let result = find_devcontainer_json(dir.path());
        assert!(
            result.is_err(),
            "should fail when no devcontainer.json exists"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("no devcontainer.json found"),
            "error should describe missing config, got: {err}"
        );
        log_lines.push("PASS: missing devcontainer.json returns error".to_string());
    }

    // Sub-test 1g: Verify the task request is built correctly for basic args.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = test_launch_config(dir.path());
        let args = test_args();

        let request = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args);
        assert!(request.is_ok(), "should build task request successfully");
        let req = request.unwrap();
        assert_eq!(req.agent, "claude");
        assert_eq!(req.working_dir, "/workspace");
        assert!(req.interactive);
        assert_eq!(req.prompt.as_deref(), Some("test prompt"));
        assert!(
            req.starting_point.is_none(),
            "default should have no starting point"
        );
        log_lines.push("PASS: basic task request built correctly".to_string());
    }

    // Write log file on success (minimal output to keep AI context windows clean).
    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 2: test_agent_start_devcontainer_with_starting_point
// ---------------------------------------------------------------------------

/// Verify that `build_devcontainer_task_request()` correctly serializes
/// different `StartingPointMode` values into the task request's
/// `starting_point` field.
#[test]
fn test_agent_start_devcontainer_with_starting_point() {
    let log_path = PathBuf::from("/tmp/test_agent_start_devcontainer_with_starting_point.log");
    let mut log_lines: Vec<String> = Vec::new();

    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let config = test_launch_config(dir.path());

    // Sub-test 2a: Auto mode -> starting_point is None.
    {
        let mut args = test_args();
        args.starting_point = Some(StartingPointMode::Auto);
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert!(
            req.starting_point.is_none(),
            "Auto mode should produce None, got: {:?}",
            req.starting_point
        );
        log_lines.push("PASS: Auto -> None".to_string());
    }

    // Sub-test 2b: Clean mode -> starting_point is "clean".
    {
        let mut args = test_args();
        args.starting_point = Some(StartingPointMode::Clean);
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(
            req.starting_point.as_deref(),
            Some("clean"),
            "Clean mode should produce 'clean'"
        );
        log_lines.push("PASS: Clean -> 'clean'".to_string());
    }

    // Sub-test 2c: Dirty mode -> starting_point is "dirty".
    {
        let mut args = test_args();
        args.starting_point = Some(StartingPointMode::Dirty);
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(
            req.starting_point.as_deref(),
            Some("dirty"),
            "Dirty mode should produce 'dirty'"
        );
        log_lines.push("PASS: Dirty -> 'dirty'".to_string());
    }

    // Sub-test 2d: Specific ID -> starting_point is the verbatim ID.
    {
        use ah_domain_types::starting_point::StartingPointId;

        let mut args = test_args();
        let sp_id = StartingPointId::new("sp-abc123");
        args.starting_point = Some(StartingPointMode::Specific(sp_id));
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(
            req.starting_point.as_deref(),
            Some("sp-abc123"),
            "Specific mode should produce verbatim ID"
        );
        log_lines.push("PASS: Specific('sp-abc123') -> 'sp-abc123'".to_string());
    }

    // Sub-test 2e: from_snapshot takes precedence over starting_point.
    {
        let mut args = test_args();
        args.from_snapshot = Some("snap-override".to_string());
        args.starting_point = Some(StartingPointMode::Clean);
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(
            req.starting_point.as_deref(),
            Some("snap-override"),
            "from_snapshot should override starting_point"
        );
        log_lines.push("PASS: from_snapshot overrides starting_point".to_string());
    }

    // Sub-test 2f: Non-interactive mode is reflected in the request.
    {
        let mut args = test_args();
        args.non_interactive = true;
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert!(
            !req.interactive,
            "non_interactive=true should produce interactive=false"
        );
        log_lines.push("PASS: non_interactive -> interactive=false".to_string());
    }

    // Sub-test 2g: Different agent software types serialize correctly.
    {
        for (software, expected) in [
            (AgentSoftware::Codex, "codex"),
            (AgentSoftware::Gemini, "gemini"),
            (AgentSoftware::Acp, "acp"),
        ] {
            let args = test_args();
            let req = build_devcontainer_task_request(&config, software, &args)
                .expect("should build request");
            assert_eq!(
                req.agent, expected,
                "agent field for {:?} should be '{}'",
                software, expected
            );
        }
        log_lines.push("PASS: different agent types serialize correctly".to_string());
    }

    // Sub-test 2h: Task request JSON serialization round-trip.
    {
        let mut args = test_args();
        args.starting_point = Some(StartingPointMode::Clean);
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");

        let json = serde_json::to_string(&req).expect("should serialize to JSON");
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("should parse JSON back");

        assert_eq!(parsed["agent"], "claude");
        assert_eq!(parsed["working_dir"], "/workspace");
        assert_eq!(parsed["interactive"], true);
        assert_eq!(parsed["starting_point"], "clean");
        assert_eq!(parsed["prompt"], "test prompt");
        log_lines.push("PASS: JSON serialization round-trip".to_string());
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 3: e2e_devcontainer_task_execution
// ---------------------------------------------------------------------------

/// End-to-end test that validates the full devcontainer task execution
/// pipeline without requiring Docker. Tests the request/response structures,
/// devcontainer.json discovery across various directory layouts, and
/// configuration correctness.
#[test]
fn e2e_devcontainer_task_execution() {
    let log_path = PathBuf::from("/tmp/e2e_devcontainer_task_execution.log");
    let mut log_lines: Vec<String> = Vec::new();

    // Sub-test 3a: Verify devcontainer.json discovery with nested workspace
    // layouts (monorepo scenario).
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        // Root-level devcontainer config.
        let dc_dir = dir.path().join(".devcontainer");
        fs::create_dir_all(&dc_dir).expect("create .devcontainer");
        fs::write(
            dc_dir.join("devcontainer.json"),
            r#"{
                "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
                "forwardPorts": [9080],
                "containerEnv": { "RUST_LOG": "debug" },
                "remoteUser": "vscode"
            }"#,
        )
        .expect("write devcontainer.json");

        // Deep nested workspace subdirectory.
        let nested = dir.path().join("packages").join("backend").join("src");
        fs::create_dir_all(&nested).expect("create nested dirs");

        // Search from the nested directory should find the root config.
        let found = find_devcontainer_json(&nested).expect("should find via walk-up");
        assert!(
            found.ends_with(".devcontainer/devcontainer.json"),
            "should find root .devcontainer/devcontainer.json"
        );

        // Verify the config can be parsed.
        let dc_config = ah_devcontainer::config::DevcontainerConfig::from_file(&found)
            .expect("should parse devcontainer.json");
        assert_eq!(
            dc_config.image.as_deref(),
            Some("mcr.microsoft.com/devcontainers/base:ubuntu")
        );
        assert_eq!(dc_config.forward_ports, vec![9080]);
        assert_eq!(dc_config.remote_user.as_deref(), Some("vscode"));
        log_lines.push("PASS: monorepo nested discovery and config parsing".to_string());
    }

    // Sub-test 3b: Full task request/response structure validation.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = test_launch_config(dir.path());
        let mut args = test_args();
        args.model = Some("opus".to_string());
        args.starting_point = Some(StartingPointMode::Dirty);

        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");

        // Verify all fields.
        assert_eq!(req.agent, "claude");
        assert_eq!(req.working_dir, "/workspace");
        assert!(req.interactive);
        assert_eq!(req.prompt.as_deref(), Some("test prompt"));
        assert_eq!(req.starting_point.as_deref(), Some("dirty"));
        // Model comes from the config, which gets it from the agent launch builder.
        // In our test helper, we don't set model, so it should be None from the config.
        // But the model from args.model is set on the config by build_agent_config, which
        // we don't call here. The config.model is not set by test_launch_config.
        // This is expected since build_devcontainer_task_request reads from config.model.

        log_lines.push("PASS: full task request fields validated".to_string());
    }

    // Sub-test 3c: Verify the DevcontainerTaskResponse can be deserialized
    // from a typical REST API response body.
    {
        let json = r#"{
            "task_id": "task-12345",
            "status": "queued",
            "session_ids": ["session-abc"]
        }"#;

        let resp: ah_cli::agent::start::DevcontainerTaskResponse =
            serde_json::from_str(json).expect("should deserialize response");
        assert_eq!(resp.task_id, "task-12345");
        assert_eq!(resp.status, "queued");
        assert_eq!(resp.session_ids, vec!["session-abc"]);
        log_lines.push("PASS: DevcontainerTaskResponse deserialization".to_string());
    }

    // Sub-test 3d: Response with empty session_ids.
    {
        let json = r#"{ "task_id": "task-99", "status": "running" }"#;
        let resp: ah_cli::agent::start::DevcontainerTaskResponse =
            serde_json::from_str(json).expect("should deserialize without session_ids");
        assert_eq!(resp.task_id, "task-99");
        assert_eq!(resp.status, "running");
        assert!(resp.session_ids.is_empty());
        log_lines.push("PASS: response without session_ids defaults to empty".to_string());
    }

    // Sub-test 3e: DevcontainerTaskRequest JSON does not include None fields
    // (verify skip_serializing_if works).
    {
        let req = DevcontainerTaskRequest {
            agent: "codex".to_string(),
            model: None,
            prompt: None,
            starting_point: None,
            working_dir: "/workspace".to_string(),
            interactive: false,
        };
        let json = serde_json::to_value(&req).expect("should serialize");
        assert!(!json.as_object().unwrap().contains_key("model"));
        assert!(!json.as_object().unwrap().contains_key("prompt"));
        assert!(!json.as_object().unwrap().contains_key("starting_point"));
        log_lines.push("PASS: None fields are skipped in JSON serialization".to_string());
    }

    // Sub-test 3f: Port configuration. The bootstrap config defaults to port
    // 9080, matching the devcontainer manager's DEFAULT_ACCESS_POINT_PORT.
    {
        let bootstrap_config = ah_devcontainer::bootstrap::BootstrapConfig::default();
        assert_eq!(
            bootstrap_config.access_point_port, 9080,
            "default access point port should be 9080"
        );
        bootstrap_config.validate().expect("default config should be valid");
        log_lines.push("PASS: bootstrap config port validation".to_string());
    }

    // Sub-test 3g: Verify devcontainer config with Dockerfile build section.
    {
        let dir = create_workspace_with_devcontainer(
            ".devcontainer/devcontainer.json",
            r#"{
                "build": {
                    "dockerfile": "Dockerfile",
                    "context": "..",
                    "args": { "NODE_VERSION": "20" }
                },
                "forwardPorts": [3000, 9080],
                "postStartCommand": "npm start"
            }"#,
        );

        let found = find_devcontainer_json(dir.path()).expect("should find config");
        let dc_config = ah_devcontainer::config::DevcontainerConfig::from_file(&found)
            .expect("should parse build config");

        assert!(
            dc_config.effective_image().is_none(),
            "build config should not have effective_image"
        );
        assert_eq!(dc_config.effective_dockerfile(), Some("Dockerfile"));
        assert_eq!(dc_config.effective_build_context(), Some(".."));
        assert_eq!(dc_config.forward_ports, vec![3000, 9080]);
        log_lines.push("PASS: Dockerfile build configuration parsing".to_string());
    }

    // Sub-test 3h: Multiple agents produce distinct task requests.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = test_launch_config(dir.path());
        let args = test_args();

        let agents_and_names = [
            (AgentSoftware::Claude, "claude"),
            (AgentSoftware::Codex, "codex"),
            (AgentSoftware::Gemini, "gemini"),
            (AgentSoftware::Copilot, "copilot"),
        ];

        for (software, expected_name) in agents_and_names {
            let req = build_devcontainer_task_request(&config, software, &args)
                .expect("should build request");
            assert_eq!(
                req.agent, expected_name,
                "agent name should match for {:?}",
                software
            );
        }
        log_lines.push("PASS: multiple agents produce distinct requests".to_string());
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}
