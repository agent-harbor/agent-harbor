// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `ah vm` CLI commands.
//!
//! These tests exercise the VM CLI command handlers directly against
//! [`MockVmOrchestrator`] instances, verifying:
//!
//! 1. `test_cli_vm_list` — Lists VMs across orchestrators, verifying both
//!    table and JSON output formats, orchestrator aggregation, and the
//!    empty-state message.
//!
//! 2. `test_cli_vm_lifecycle` — VM lifecycle commands (start, stop, delete)
//!    correctly dispatch to the right orchestrator, verify state transitions,
//!    and produce expected output messages.
//!
//! The tests use [`MockVmOrchestrator`] for in-memory VM simulation without
//! requiring any real hypervisor backend.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use std::fs;
use std::path::PathBuf;

use ah_cli::vm::{run_vm_delete, run_vm_list, run_vm_start, run_vm_stop};
use ah_vm::mock::MockVmOrchestrator;
use ah_vm::{VmCreateOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Create a [`VmCreateOptions`] with a given name and image.
fn create_opts<'a>(name: &'a str, image: &'a str) -> VmCreateOptions<'a> {
    VmCreateOptions {
        name: Some(name),
        image,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }
}

/// Helper to create a mock orchestrator with pre-populated VMs.
///
/// Returns the orchestrator and a vector of (vm_name, vm_id) pairs.
fn setup_mock_with_vms(names: &[&str]) -> (MockVmOrchestrator, Vec<(String, String)>) {
    let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");
    let mut vm_entries = Vec::new();

    for name in names {
        let opts = create_opts(name, "ubuntu:22.04");
        let vm_id = mock.create_vm(&opts).expect("should create VM");
        vm_entries.push((name.to_string(), vm_id));
    }

    (mock, vm_entries)
}

// ---------------------------------------------------------------------------
// Test 1: test_cli_vm_list
// ---------------------------------------------------------------------------

/// Verify that `ah vm list` correctly lists VMs across orchestrators in both
/// table and JSON output formats, and handles the empty case.
///
/// Sub-tests:
/// 1a. Empty list produces the "No VMs found." message.
/// 1b. Empty list JSON output has an empty array and count=0.
/// 1c. Table output with VMs includes VM IDs, names, states, and orchestrator.
/// 1d. JSON output with VMs is valid JSON with the correct structure.
/// 1e. Multiple orchestrators are aggregated correctly.
/// 1f. VM state is correctly reported (running vs stopped).
#[test]
fn test_cli_vm_list() {
    let log_path = PathBuf::from("/tmp/test_cli_vm_list.log");
    let mut log_lines: Vec<String> = Vec::new();

    // Sub-test 1a: Empty list produces the expected message.
    {
        let mock = MockVmOrchestrator::new();
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_list(&orchestrators, false).expect("list should succeed");
        assert_eq!(
            output, "No VMs found.\n",
            "empty list should produce 'No VMs found.' message"
        );
        log_lines.push("PASS: 1a - empty list table output".to_string());
    }

    // Sub-test 1b: Empty list JSON output.
    {
        let mock = MockVmOrchestrator::new();
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_list(&orchestrators, true).expect("list should succeed");
        let parsed: serde_json::Value =
            serde_json::from_str(&output).expect("should be valid JSON");

        assert_eq!(parsed["count"], 0, "empty list JSON count should be 0");
        assert!(
            parsed["vms"].as_array().unwrap().is_empty(),
            "empty list JSON vms array should be empty"
        );
        log_lines.push("PASS: 1b - empty list JSON output".to_string());
    }

    // Sub-test 1c: Table output with VMs.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["web-server", "db-server"]);

        // Start one VM to have mixed states.
        mock.start_vm(&vm_entries[0].1).expect("should start VM");

        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];
        let output = run_vm_list(&orchestrators, false).expect("list should succeed");

        // The table should contain VM names.
        assert!(
            output.contains("web-server"),
            "table should contain VM name 'web-server'"
        );
        assert!(
            output.contains("db-server"),
            "table should contain VM name 'db-server'"
        );

        // Should contain the orchestrator identifier.
        assert!(
            output.contains("mock"),
            "table should contain orchestrator 'mock'"
        );

        // Should contain VM states.
        assert!(
            output.contains("running"),
            "table should contain 'running' state"
        );
        assert!(
            output.contains("stopped"),
            "table should contain 'stopped' state"
        );

        // Should contain the VM count summary.
        assert!(
            output.contains("Total: 2 VM(s)"),
            "table should contain VM count summary"
        );

        log_lines.push("PASS: 1c - table output with VMs".to_string());
    }

    // Sub-test 1d: JSON output with VMs.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["api-vm", "worker-vm"]);
        mock.start_vm(&vm_entries[0].1).expect("should start VM");

        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];
        let output = run_vm_list(&orchestrators, true).expect("list should succeed");
        let parsed: serde_json::Value =
            serde_json::from_str(&output).expect("should be valid JSON");

        assert_eq!(parsed["count"], 2, "JSON count should be 2");

        let vms = parsed["vms"].as_array().expect("vms should be an array");
        assert_eq!(vms.len(), 2, "should have 2 VMs in JSON output");

        // Verify structure of each VM entry.
        for vm in vms {
            assert!(vm.get("id").is_some(), "each VM should have an 'id' field");
            assert!(
                vm.get("name").is_some(),
                "each VM should have a 'name' field"
            );
            assert!(
                vm.get("state").is_some(),
                "each VM should have a 'state' field"
            );
            assert!(
                vm.get("orchestrator").is_some(),
                "each VM should have an 'orchestrator' field"
            );
            assert_eq!(vm["orchestrator"], "mock", "orchestrator should be 'mock'");
        }

        // Verify we can find the running VM.
        let running_vm = vms.iter().find(|v| v["name"] == "api-vm").expect("should find api-vm");
        assert_eq!(running_vm["state"], "running", "api-vm should be running");

        // Verify we can find the stopped VM.
        let stopped_vm =
            vms.iter().find(|v| v["name"] == "worker-vm").expect("should find worker-vm");
        assert_eq!(
            stopped_vm["state"], "stopped",
            "worker-vm should be stopped"
        );

        log_lines.push("PASS: 1d - JSON output with VMs".to_string());
    }

    // Sub-test 1e: Multiple orchestrators are aggregated.
    {
        let mock1 = MockVmOrchestrator::new().with_image("ubuntu:22.04");
        let mock2 = MockVmOrchestrator::new().with_image("fedora:39");

        // Create VMs in each orchestrator.
        mock1
            .create_vm(&create_opts("vm-alpha", "ubuntu:22.04"))
            .expect("should create VM");
        mock2.create_vm(&create_opts("vm-beta", "fedora:39")).expect("should create VM");

        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock1, &mock2];
        let output = run_vm_list(&orchestrators, true).expect("list should succeed");
        let parsed: serde_json::Value =
            serde_json::from_str(&output).expect("should be valid JSON");

        assert_eq!(
            parsed["count"], 2,
            "aggregated count should be 2 across orchestrators"
        );

        let vms = parsed["vms"].as_array().unwrap();
        let names: Vec<&str> = vms.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"vm-alpha"), "should contain vm-alpha");
        assert!(names.contains(&"vm-beta"), "should contain vm-beta");

        log_lines.push("PASS: 1e - multiple orchestrators aggregated".to_string());
    }

    // Sub-test 1f: Various VM states are correctly reported.
    {
        let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");

        // Create VMs in different states.
        let running_id = mock
            .create_vm(&create_opts("running-vm", "ubuntu:22.04"))
            .expect("should create VM");
        mock.start_vm(&running_id).expect("should start VM");

        let _stopped_id = mock
            .create_vm(&create_opts("stopped-vm", "ubuntu:22.04"))
            .expect("should create VM");

        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];
        let output = run_vm_list(&orchestrators, true).expect("list should succeed");
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        let vms = parsed["vms"].as_array().unwrap();

        let running = vms.iter().find(|v| v["name"] == "running-vm").unwrap();
        assert_eq!(running["state"], "running");

        let stopped = vms.iter().find(|v| v["name"] == "stopped-vm").unwrap();
        assert_eq!(stopped["state"], "stopped");

        log_lines.push("PASS: 1f - VM states correctly reported".to_string());
    }

    // Write log file on success.
    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 2: test_cli_vm_lifecycle
// ---------------------------------------------------------------------------

/// Verify that VM lifecycle commands (start, stop, delete) correctly
/// interact with the orchestrator, produce expected output messages,
/// and handle error cases.
///
/// Sub-tests:
/// 2a. Start a stopped VM succeeds and changes state to running.
/// 2b. Stop a running VM succeeds and changes state to stopped.
/// 2c. Force-stop a running VM includes "force-stopped" in the message.
/// 2d. Delete a stopped VM succeeds and removes it.
/// 2e. Delete a running VM without --force fails.
/// 2f. Delete a running VM with --force succeeds.
/// 2g. Start/stop/delete a non-existent VM fails with a descriptive error.
/// 2h. VM lookup by name works (not just by ID).
/// 2i. Lifecycle commands record correct method calls on the orchestrator.
/// 2j. Multiple orchestrators: VM is found in the correct one.
#[test]
fn test_cli_vm_lifecycle() {
    let log_path = PathBuf::from("/tmp/test_cli_vm_lifecycle.log");
    let mut log_lines: Vec<String> = Vec::new();

    // Sub-test 2a: Start a stopped VM.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["start-test-vm"]);
        let vm_id = &vm_entries[0].1;
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        // Verify VM starts in stopped state.
        assert_eq!(mock.get_vm(vm_id).unwrap().state, VmState::Stopped);

        let output = run_vm_start(&orchestrators, "start-test-vm").expect("start should succeed");

        // Verify state changed to running.
        assert_eq!(mock.get_vm(vm_id).unwrap().state, VmState::Running);

        // Verify output message.
        assert!(
            output.contains("started successfully"),
            "start output should indicate success: {}",
            output
        );
        assert!(
            output.contains("Mock VM Orchestrator"),
            "start output should mention orchestrator name: {}",
            output
        );

        log_lines.push("PASS: 2a - start stopped VM".to_string());
    }

    // Sub-test 2b: Stop a running VM (graceful).
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["stop-test-vm"]);
        let vm_id = &vm_entries[0].1;
        mock.start_vm(vm_id).expect("should start VM");
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output =
            run_vm_stop(&orchestrators, "stop-test-vm", false).expect("stop should succeed");

        // Verify state changed to stopped.
        assert_eq!(mock.get_vm(vm_id).unwrap().state, VmState::Stopped);

        // Verify output message says "stopped" (not "force-stopped").
        assert!(
            output.contains("stopped successfully"),
            "stop output should indicate success: {}",
            output
        );
        assert!(
            !output.contains("force-stopped"),
            "graceful stop should not say 'force-stopped': {}",
            output
        );

        log_lines.push("PASS: 2b - stop running VM".to_string());
    }

    // Sub-test 2c: Force-stop a running VM.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["force-stop-vm"]);
        let vm_id = &vm_entries[0].1;
        mock.start_vm(vm_id).expect("should start VM");
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output =
            run_vm_stop(&orchestrators, "force-stop-vm", true).expect("force-stop should succeed");

        assert_eq!(mock.get_vm(vm_id).unwrap().state, VmState::Stopped);
        assert!(
            output.contains("force-stopped"),
            "force-stop output should say 'force-stopped': {}",
            output
        );

        log_lines.push("PASS: 2c - force-stop running VM".to_string());
    }

    // Sub-test 2d: Delete a stopped VM.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["delete-test-vm"]);
        let vm_id = &vm_entries[0].1;
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output =
            run_vm_delete(&orchestrators, "delete-test-vm", false).expect("delete should succeed");

        // Verify VM is removed.
        assert!(
            mock.get_vm(vm_id).is_err(),
            "deleted VM should not be found"
        );

        assert!(
            output.contains("deleted successfully"),
            "delete output should indicate success: {}",
            output
        );

        log_lines.push("PASS: 2d - delete stopped VM".to_string());
    }

    // Sub-test 2e: Delete a running VM without --force fails.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["nodelete-vm"]);
        let vm_id = &vm_entries[0].1;
        mock.start_vm(vm_id).expect("should start VM");
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let result = run_vm_delete(&orchestrators, "nodelete-vm", false);
        assert!(
            result.is_err(),
            "deleting a running VM without force should fail"
        );

        // VM should still exist and be running.
        assert_eq!(mock.get_vm(vm_id).unwrap().state, VmState::Running);

        log_lines.push("PASS: 2e - delete running VM without force fails".to_string());
    }

    // Sub-test 2f: Delete a running VM with --force succeeds.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["force-delete-vm"]);
        let vm_id = &vm_entries[0].1;
        mock.start_vm(vm_id).expect("should start VM");
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_delete(&orchestrators, "force-delete-vm", true)
            .expect("force-delete should succeed");

        assert!(
            mock.get_vm(vm_id).is_err(),
            "force-deleted VM should not be found"
        );
        assert!(
            output.contains("deleted successfully"),
            "force-delete output should indicate success: {}",
            output
        );

        log_lines.push("PASS: 2f - delete running VM with force".to_string());
    }

    // Sub-test 2g: Operations on non-existent VM fail with descriptive errors.
    {
        let mock = MockVmOrchestrator::new();
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        let start_err = run_vm_start(&orchestrators, "ghost-vm");
        assert!(start_err.is_err(), "start of non-existent VM should fail");
        let err_msg = format!("{}", start_err.unwrap_err());
        assert!(
            err_msg.contains("not found"),
            "error should mention 'not found': {}",
            err_msg
        );

        let stop_err = run_vm_stop(&orchestrators, "ghost-vm", false);
        assert!(stop_err.is_err(), "stop of non-existent VM should fail");

        let delete_err = run_vm_delete(&orchestrators, "ghost-vm", false);
        assert!(delete_err.is_err(), "delete of non-existent VM should fail");

        log_lines.push("PASS: 2g - operations on non-existent VM fail".to_string());
    }

    // Sub-test 2h: VM lookup by name works.
    {
        let (mock, _vm_entries) = setup_mock_with_vms(&["named-vm"]);
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        // Start by name (not by ID).
        let output =
            run_vm_start(&orchestrators, "named-vm").expect("start by name should succeed");
        assert!(
            output.contains("started successfully"),
            "start by name should succeed: {}",
            output
        );

        // Verify the VM is now running.
        let vms = mock.list_vms().unwrap();
        let vm = vms.iter().find(|v| v.name == "named-vm").unwrap();
        assert_eq!(vm.state, VmState::Running);

        log_lines.push("PASS: 2h - VM lookup by name".to_string());
    }

    // Sub-test 2i: Method calls are recorded correctly.
    {
        let (mock, vm_entries) = setup_mock_with_vms(&["record-vm"]);
        let vm_id = &vm_entries[0].1;
        mock.clear_calls(); // Clear the create_vm calls.
        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock];

        // Perform lifecycle operations.
        run_vm_start(&orchestrators, "record-vm").expect("start should succeed");
        run_vm_stop(&orchestrators, "record-vm", false).expect("stop should succeed");
        run_vm_delete(&orchestrators, "record-vm", false).expect("delete should succeed");

        // Verify method calls were recorded.
        let calls = mock.calls();
        let method_names: Vec<&str> = calls.iter().map(|c| c.method.as_str()).collect();

        // The find_vm logic calls get_vm or list_vms first, then the actual
        // operation. We verify the operation methods were called.
        assert!(
            method_names.contains(&"start_vm"),
            "should have start_vm call, got: {:?}",
            method_names
        );
        assert!(
            method_names.contains(&"stop_vm"),
            "should have stop_vm call, got: {:?}",
            method_names
        );
        assert!(
            method_names.contains(&"delete_vm"),
            "should have delete_vm call, got: {:?}",
            method_names
        );

        // Verify the start_vm call used the correct VM ID.
        let start_calls = mock.calls_for("start_vm");
        assert!(
            !start_calls.is_empty(),
            "should have at least one start_vm call"
        );
        assert_eq!(
            start_calls[0].args[0], *vm_id,
            "start_vm should target the correct VM ID"
        );

        log_lines.push("PASS: 2i - method calls recorded correctly".to_string());
    }

    // Sub-test 2j: Multiple orchestrators — VM is found in the correct one.
    {
        let mock1 = MockVmOrchestrator::new().with_image("ubuntu:22.04");
        let mock2 = MockVmOrchestrator::new().with_image("fedora:39");

        // Only create the VM in mock2.
        mock2
            .create_vm(&create_opts("multi-orch-vm", "fedora:39"))
            .expect("should create VM");

        let orchestrators: Vec<&dyn VmOrchestrator> = vec![&mock1, &mock2];

        // Start the VM — it should be found in mock2.
        let output = run_vm_start(&orchestrators, "multi-orch-vm")
            .expect("start should find VM in second orchestrator");
        assert!(
            output.contains("started successfully"),
            "should start successfully from second orchestrator: {}",
            output
        );

        // Verify mock2 has the running VM.
        let vms2 = mock2.list_vms().unwrap();
        let vm = vms2.iter().find(|v| v.name == "multi-orch-vm").unwrap();
        assert_eq!(vm.state, VmState::Running, "VM in mock2 should be running");

        // Verify mock1 was searched but has no VMs.
        let vms1 = mock1.list_vms().unwrap();
        assert!(vms1.is_empty(), "mock1 should have no VMs");

        log_lines.push("PASS: 2j - multiple orchestrators, correct lookup".to_string());
    }

    // Write log file on success.
    fs::write(&log_path, log_lines.join("\n")).ok();
}
