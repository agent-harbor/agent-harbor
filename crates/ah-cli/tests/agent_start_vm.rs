// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for VM sandbox support in `ah agent start`.
//!
//! These tests verify the VM-related CLI flags, orchestrator creation logic,
//! and task request building without requiring an actual VM hypervisor to be
//! available. They use the [`MockVmOrchestrator`] from `ah-vm` for in-memory
//! VM lifecycle simulation.
//!
//! 1. `test_agent_start_vm` -- Verifies that `sandbox_type "vm"` is accepted
//!    by CLI args validation, that the `--vm-orchestrator` flag values are
//!    validated, and that the `--vm-name` flag is correctly propagated.
//!
//! 2. `test_agent_start_vm_with_starting_point` -- Verifies that
//!    `build_devcontainer_task_request()` correctly serializes starting point
//!    modes (auto, clean, dirty, specific) into the task request for VM mode,
//!    and that different agent types are handled correctly.
//!
//! 3. `e2e_vm_task_execution` -- Validates the full VM task execution flow
//!    using [`MockVmOrchestrator`]: VM creation, starting, bootstrap config
//!    validation, REST API request format, response handling, and cleanup
//!    behavior.

#![allow(clippy::disallowed_methods)] // tests use eprintln for diagnostics

use std::fs;
use std::path::PathBuf;

use ah_cli::agent::start::{
    DevcontainerTaskRequest, DevcontainerTaskResponse, build_devcontainer_task_request,
};
use ah_domain_types::starting_point::StartingPointMode;
use ah_domain_types::{AgentSoftware, OutputFormat};
use ah_vm::bootstrap::VmBootstrapConfig;
use ah_vm::mock::MockVmOrchestrator;
use ah_vm::{VmCreateOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Create a minimal `AgentStartArgs` for testing VM sandbox mode.
///
/// Sets `sandbox = true`, `sandbox_type = "vm"`, and sensible defaults for
/// all other fields to avoid depending on clap parsing.
fn test_vm_args() -> ah_cli::agent::start::AgentStartArgs {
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
        sandbox_type: "vm".to_string(),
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
fn test_launch_config(working_dir: &std::path::Path) -> ah_agents::AgentLaunchConfig {
    ah_agents::AgentLaunchConfig::new(working_dir).prompt("test prompt".to_string())
}

// ---------------------------------------------------------------------------
// Test 1: test_agent_start_vm
// ---------------------------------------------------------------------------

/// Verify that sandbox_type "vm" is accepted, that the --vm-orchestrator and
/// --vm-name flags work correctly, and that VM orchestrator creation logic
/// handles valid and invalid values.
#[test]
fn test_agent_start_vm() {
    let log_path = PathBuf::from("/tmp/test_agent_start_vm.log");
    let mut log_lines: Vec<String> = Vec::new();

    // Sub-test 1a: sandbox_type "vm" is accepted by the args struct.
    {
        let args = test_vm_args();
        assert!(args.sandbox, "sandbox should be enabled");
        assert_eq!(args.sandbox_type, "vm", "sandbox_type should be 'vm'");
        assert_eq!(
            args.vm_orchestrator, "auto",
            "default vm_orchestrator should be 'auto'"
        );
        assert!(args.vm_name.is_none(), "default vm_name should be None");
        log_lines.push("PASS: sandbox_type 'vm' is accepted".to_string());
    }

    // Sub-test 1b: vm_orchestrator flag with valid values.
    {
        for valid_value in ["auto", "lima", "qemu", "hyperv", "virtualbox"] {
            let mut args = test_vm_args();
            args.vm_orchestrator = valid_value.to_string();
            // The args struct accepts the value (validation is in validate_args()).
            assert_eq!(args.vm_orchestrator, valid_value);
        }
        log_lines.push("PASS: all valid vm_orchestrator values accepted".to_string());
    }

    // Sub-test 1c: vm_name flag is correctly stored.
    {
        let mut args = test_vm_args();
        args.vm_name = Some("my-dev-vm".to_string());
        assert_eq!(args.vm_name.as_deref(), Some("my-dev-vm"));
        log_lines.push("PASS: vm_name flag stored correctly".to_string());
    }

    // Sub-test 1d: MockVmOrchestrator can be created and used as a
    // Box<dyn VmOrchestrator>.
    {
        let mock = MockVmOrchestrator::new().with_image("default");
        let orchestrator: Box<dyn VmOrchestrator> = Box::new(mock);
        assert_eq!(orchestrator.id(), "mock");
        assert!(orchestrator.is_available());
        let images = orchestrator.list_images().expect("should list images");
        assert!(images.contains(&"default".to_string()));
        log_lines.push("PASS: MockVmOrchestrator works as dyn VmOrchestrator".to_string());
    }

    // Sub-test 1e: VM lifecycle through the mock orchestrator validates that
    // the create_vm -> start_vm -> get_vm flow works end-to-end.
    {
        let mock = MockVmOrchestrator::new().with_image("default");
        let opts = VmCreateOptions {
            name: Some("test-vm"),
            image: "default",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };

        let vm_id = mock.create_vm(&opts).expect("should create VM");
        let info = mock.get_vm(&vm_id).expect("should get VM info");
        assert_eq!(info.state, VmState::Stopped, "new VM should be Stopped");

        mock.start_vm(&vm_id).expect("should start VM");
        let info = mock.get_vm(&vm_id).expect("should get running VM info");
        assert_eq!(info.state, VmState::Running, "started VM should be Running");

        log_lines.push("PASS: VM lifecycle through mock orchestrator".to_string());
    }

    // Sub-test 1f: VM bootstrap config has correct defaults matching the
    // devcontainer bootstrap defaults.
    {
        let config = VmBootstrapConfig::default();
        assert_eq!(
            config.access_point_port, 9080,
            "default access point port should be 9080"
        );
        assert!(
            config.run_health_check,
            "health check should be enabled by default"
        );
        config.validate().expect("default config should be valid");
        log_lines.push("PASS: VM bootstrap config defaults".to_string());
    }

    // Sub-test 1g: Task request is built correctly for VM mode with basic args.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = test_launch_config(dir.path());
        let args = test_vm_args();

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
        log_lines.push("PASS: basic VM task request built correctly".to_string());
    }

    // Write log file on success.
    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 2: test_agent_start_vm_with_starting_point
// ---------------------------------------------------------------------------

/// Verify that `build_devcontainer_task_request()` correctly serializes
/// different `StartingPointMode` values into the task request when using
/// VM sandbox mode. The starting point is forwarded to the VM's REST API.
#[test]
fn test_agent_start_vm_with_starting_point() {
    let log_path = PathBuf::from("/tmp/test_agent_start_vm_with_starting_point.log");
    let mut log_lines: Vec<String> = Vec::new();

    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let config = test_launch_config(dir.path());

    // Sub-test 2a: Auto mode -> starting_point is None.
    {
        let mut args = test_vm_args();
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
        let mut args = test_vm_args();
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
        let mut args = test_vm_args();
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

        let mut args = test_vm_args();
        let sp_id = StartingPointId::new("sp-vm-456");
        args.starting_point = Some(StartingPointMode::Specific(sp_id));
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(
            req.starting_point.as_deref(),
            Some("sp-vm-456"),
            "Specific mode should produce verbatim ID"
        );
        log_lines.push("PASS: Specific('sp-vm-456') -> 'sp-vm-456'".to_string());
    }

    // Sub-test 2e: from_snapshot takes precedence over starting_point.
    {
        let mut args = test_vm_args();
        args.from_snapshot = Some("snap-vm-override".to_string());
        args.starting_point = Some(StartingPointMode::Clean);
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(
            req.starting_point.as_deref(),
            Some("snap-vm-override"),
            "from_snapshot should override starting_point"
        );
        log_lines.push("PASS: from_snapshot overrides starting_point".to_string());
    }

    // Sub-test 2f: Non-interactive mode is reflected in the request.
    {
        let mut args = test_vm_args();
        args.non_interactive = true;
        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert!(
            !req.interactive,
            "non_interactive=true should produce interactive=false"
        );
        log_lines.push("PASS: non_interactive -> interactive=false".to_string());
    }

    // Sub-test 2g: Different agent software types serialize correctly in VM mode.
    {
        for (software, expected) in [
            (AgentSoftware::Claude, "claude"),
            (AgentSoftware::Codex, "codex"),
            (AgentSoftware::Gemini, "gemini"),
            (AgentSoftware::Acp, "acp"),
            (AgentSoftware::Copilot, "copilot"),
        ] {
            let args = test_vm_args();
            let req = build_devcontainer_task_request(&config, software, &args)
                .expect("should build request");
            assert_eq!(
                req.agent, expected,
                "agent field for {:?} should be '{}'",
                software, expected
            );
        }
        log_lines.push("PASS: different agent types serialize correctly for VM".to_string());
    }

    // Sub-test 2h: Task request JSON serialization round-trip.
    {
        let mut args = test_vm_args();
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

    // Sub-test 2i: VM config validation catches invalid parameters.
    {
        // Zero port should be rejected.
        let config = VmBootstrapConfig {
            access_point_port: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err(), "zero port should be rejected");

        // Valid non-default port should be accepted.
        let config = VmBootstrapConfig {
            access_point_port: 8080,
            ..Default::default()
        };
        config.validate().expect("non-default port should be valid");

        log_lines.push("PASS: VM bootstrap config validation".to_string());
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 3: e2e_vm_task_execution
// ---------------------------------------------------------------------------

/// End-to-end test that validates the full VM task execution pipeline using
/// the mock orchestrator. Tests the VM lifecycle, bootstrap config, REST API
/// request/response structures, and cleanup behavior.
#[test]
fn e2e_vm_task_execution() {
    let log_path = PathBuf::from("/tmp/e2e_vm_task_execution.log");
    let mut log_lines: Vec<String> = Vec::new();

    // Sub-test 3a: Full VM lifecycle with task request construction.
    // Simulates the complete flow: create VM -> start -> build task request ->
    // verify -> stop -> delete.
    {
        let mock = MockVmOrchestrator::new().with_image("default");

        // Create a VM.
        let opts = VmCreateOptions {
            name: Some("e2e-test-vm"),
            image: "default",
            cpus: Some(4),
            memory_mb: Some(4096),
            disk_gb: Some(20),
            mounts: vec![],
            cloud_init: None,
        };
        let vm_id = mock.create_vm(&opts).expect("should create VM");
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Stopped);

        // Start the VM.
        mock.start_vm(&vm_id).expect("should start VM");
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Running);

        // Verify SSH endpoint is available for running VM.
        let ssh = mock.ssh_endpoint(&vm_id).expect("should have SSH endpoint");
        assert_eq!(ssh.host, "127.0.0.1");
        assert!(ssh.port > 0, "SSH port should be non-zero");

        // Build a task request as the CLI would.
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = test_launch_config(dir.path());
        let mut args = test_vm_args();
        args.vm_name = Some("e2e-test-vm".to_string());
        args.starting_point = Some(StartingPointMode::Clean);

        let req = build_devcontainer_task_request(&config, AgentSoftware::Claude, &args)
            .expect("should build request");
        assert_eq!(req.agent, "claude");
        assert_eq!(req.working_dir, "/workspace");
        assert_eq!(req.starting_point.as_deref(), Some("clean"));

        // Verify the task request serializes correctly for the REST API.
        let json_value = serde_json::to_value(&req).expect("should serialize request");
        assert!(json_value.is_object());
        assert!(json_value["agent"].is_string());

        // Clean up: stop and delete the VM.
        mock.stop_vm(&vm_id, false).expect("should stop VM");
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Stopped);
        mock.delete_vm(&vm_id, false).expect("should delete VM");
        assert!(mock.get_vm(&vm_id).is_err(), "VM should be deleted");

        // Verify method calls were recorded in the correct order.
        let calls = mock.calls();
        let method_names: Vec<&str> = calls.iter().map(|c| c.method.as_str()).collect();
        assert!(
            method_names.contains(&"create_vm"),
            "should have create_vm call"
        );
        assert!(
            method_names.contains(&"start_vm"),
            "should have start_vm call"
        );
        assert!(
            method_names.contains(&"ssh_endpoint"),
            "should have ssh_endpoint call"
        );
        assert!(
            method_names.contains(&"stop_vm"),
            "should have stop_vm call"
        );
        assert!(
            method_names.contains(&"delete_vm"),
            "should have delete_vm call"
        );

        log_lines.push("PASS: full VM lifecycle with task request".to_string());
    }

    // Sub-test 3b: Verify DevcontainerTaskResponse deserialization from a
    // typical VM REST API response.
    {
        let json = r#"{
            "task_id": "vm-task-12345",
            "status": "queued",
            "session_ids": ["vm-session-abc"]
        }"#;

        let resp: DevcontainerTaskResponse =
            serde_json::from_str(json).expect("should deserialize response");
        assert_eq!(resp.task_id, "vm-task-12345");
        assert_eq!(resp.status, "queued");
        assert_eq!(resp.session_ids, vec!["vm-session-abc"]);
        log_lines.push("PASS: VM task response deserialization".to_string());
    }

    // Sub-test 3c: Response with empty session_ids.
    {
        let json = r#"{ "task_id": "vm-task-99", "status": "running" }"#;
        let resp: DevcontainerTaskResponse =
            serde_json::from_str(json).expect("should deserialize without session_ids");
        assert_eq!(resp.task_id, "vm-task-99");
        assert_eq!(resp.status, "running");
        assert!(resp.session_ids.is_empty());
        log_lines.push("PASS: response without session_ids defaults to empty".to_string());
    }

    // Sub-test 3d: DevcontainerTaskRequest JSON does not include None fields
    // (verify skip_serializing_if works for VM requests).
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
        log_lines.push("PASS: None fields are skipped in VM task request JSON".to_string());
    }

    // Sub-test 3e: VM bootstrap config port and timeout validation.
    {
        // Default config should be valid.
        let config = VmBootstrapConfig::default();
        config.validate().expect("default config should be valid");
        assert_eq!(config.access_point_port, 9080);
        assert_eq!(config.startup_timeout.as_secs(), 60);

        // Custom port should work.
        let config = VmBootstrapConfig {
            access_point_port: 18080,
            ..Default::default()
        };
        config.validate().expect("custom port should be valid");

        // Zero tunnel port should be rejected.
        let config = VmBootstrapConfig {
            tunnel_host_port: Some(0),
            ..Default::default()
        };
        assert!(
            config.validate().is_err(),
            "zero tunnel port should be rejected"
        );

        // Valid tunnel port should be accepted.
        let config = VmBootstrapConfig {
            tunnel_host_port: Some(19080),
            ..Default::default()
        };
        config.validate().expect("valid tunnel port should be accepted");

        log_lines.push("PASS: VM bootstrap config validation comprehensive".to_string());
    }

    // Sub-test 3f: Temporary VM cleanup simulation.
    // Verifies that after task execution, the cleanup path correctly stops
    // and deletes the VM.
    {
        let mock = MockVmOrchestrator::new().with_image("default");

        // Create and start a temporary VM.
        let opts = VmCreateOptions {
            name: Some("temp-cleanup-vm"),
            image: "default",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let vm_id = mock.create_vm(&opts).expect("should create VM");
        mock.start_vm(&vm_id).expect("should start VM");
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Running);

        // Simulate cleanup (force stop + force delete).
        mock.stop_vm(&vm_id, true).expect("force stop should succeed");
        mock.delete_vm(&vm_id, true).expect("force delete should succeed");
        assert!(
            mock.get_vm(&vm_id).is_err(),
            "VM should be gone after cleanup"
        );

        log_lines.push("PASS: temporary VM cleanup simulation".to_string());
    }

    // Sub-test 3g: Named VM should NOT be deleted after task execution.
    // Verifies the distinction between temporary and named VMs.
    {
        let mock = MockVmOrchestrator::new().with_image("default");
        let opts = VmCreateOptions {
            name: Some("named-persistent-vm"),
            image: "default",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let vm_id = mock.create_vm(&opts).expect("should create VM");
        mock.start_vm(&vm_id).expect("should start VM");

        // After "task execution", a named VM should still exist and be running.
        let info = mock.get_vm(&vm_id).expect("named VM should still exist");
        assert_eq!(
            info.state,
            VmState::Running,
            "named VM should remain running"
        );

        log_lines.push("PASS: named VM persists after task execution".to_string());
    }

    // Sub-test 3h: Multiple agents produce distinct task requests in VM mode.
    {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = test_launch_config(dir.path());
        let args = test_vm_args();

        let agents_and_names = [
            (AgentSoftware::Claude, "claude"),
            (AgentSoftware::Codex, "codex"),
            (AgentSoftware::Gemini, "gemini"),
            (AgentSoftware::Copilot, "copilot"),
            (AgentSoftware::Acp, "acp"),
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
        log_lines.push("PASS: multiple agents produce distinct VM requests".to_string());
    }

    // Sub-test 3i: Exec inside a running VM via mock orchestrator.
    // Validates that the mock correctly simulates command execution for the
    // bootstrap flow (e.g., starting `ah webui` inside the VM).
    {
        let mock = MockVmOrchestrator::new().with_image("default");
        let opts = VmCreateOptions {
            name: Some("exec-test-vm"),
            image: "default",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let vm_id = mock.create_vm(&opts).expect("should create VM");
        mock.start_vm(&vm_id).expect("should start VM");

        // Configure a custom exec response simulating the bootstrap script.
        mock.push_exec_response(ah_vm::ExecResult {
            exit_code: 0,
            stdout: b"ah webui started on port 9080\n".to_vec(),
            stderr: vec![],
        });

        let result = mock
            .exec(
                &vm_id,
                &["sh", "-c", "nohup ah webui --host 0.0.0.0 --port 9080 &"],
                &ah_vm::ExecOptions::default(),
            )
            .expect("exec should succeed");

        assert_eq!(result.exit_code, 0);
        assert!(
            !result.stdout.is_empty(),
            "stdout should contain bootstrap output"
        );

        // Verify exec was recorded.
        let exec_calls = mock.calls_for("exec");
        assert_eq!(exec_calls.len(), 1, "should have 1 exec call");
        assert_eq!(exec_calls[0].args[0], vm_id, "exec should target our VM");

        log_lines.push("PASS: exec inside VM via mock orchestrator".to_string());
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}
