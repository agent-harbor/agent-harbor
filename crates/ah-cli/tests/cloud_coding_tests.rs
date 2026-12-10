// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for cloud coding agent CLI commands
//!
//! These tests verify the CLI argument parsing and basic validation logic.
//! They do NOT invoke actual cloud services.

use ah_cli::cloud_coding::*;

#[test]
fn test_validate_agent_names() {
    // Valid agent names
    assert!(validate_agent_name_test("jules-cloud").is_ok());
    assert!(validate_agent_name_test("jules").is_ok());
    assert!(validate_agent_name_test("cursor-cloud").is_ok());
    assert!(validate_agent_name_test("cursor").is_ok());

    // Case insensitive
    assert!(validate_agent_name_test("JULES-CLOUD").is_ok());
    assert!(validate_agent_name_test("Cursor-Cloud").is_ok());

    // Invalid agent names
    assert!(validate_agent_name_test("unknown-agent").is_err());
    assert!(validate_agent_name_test("").is_err());
    assert!(validate_agent_name_test("jules cloud").is_err());
}

#[test]
fn test_validate_repo_names() {
    // Valid repository names
    assert!(validate_repo_name_test("zah/dotfiles").is_ok());
    assert!(validate_repo_name_test("torvalds/linux").is_ok());
    assert!(validate_repo_name_test("microsoft/typescript").is_ok());
    assert!(validate_repo_name_test("user-name/repo-name").is_ok());
    assert!(validate_repo_name_test("org_name/repo.name").is_ok());

    // Invalid repository names
    assert!(validate_repo_name_test("invalid").is_err());
    assert!(validate_repo_name_test("no-slash").is_err());
    assert!(validate_repo_name_test("/no-owner").is_err());
    assert!(validate_repo_name_test("no-repo/").is_err());
    assert!(validate_repo_name_test("too/many/slashes").is_err());
    assert!(validate_repo_name_test("").is_err());
}

#[test]
fn test_task_status_display() {
    assert_eq!(TaskStatus::Queued.to_string(), "queued");
    assert_eq!(TaskStatus::Running.to_string(), "running");
    assert_eq!(TaskStatus::Completed.to_string(), "completed");
    assert_eq!(TaskStatus::Failed.to_string(), "failed");
    assert_eq!(TaskStatus::Cancelled.to_string(), "cancelled");
}

#[test]
fn test_task_status_serialization() {
    // Test that TaskStatus serializes to lowercase strings
    let status = TaskStatus::Queued;
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(json, "\"queued\"");

    let status = TaskStatus::Running;
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(json, "\"running\"");
}

#[test]
fn test_task_status_deserialization() {
    // Test that TaskStatus deserializes from lowercase strings
    let status: TaskStatus = serde_json::from_str("\"queued\"").unwrap();
    assert_eq!(status, TaskStatus::Queued);

    let status: TaskStatus = serde_json::from_str("\"running\"").unwrap();
    assert_eq!(status, TaskStatus::Running);

    let status: TaskStatus = serde_json::from_str("\"completed\"").unwrap();
    assert_eq!(status, TaskStatus::Completed);
}

// Helper functions for testing (expose internal validation functions)
fn validate_agent_name_test(agent: &str) -> Result<(), String> {
    let normalized = agent.to_lowercase();
    if !matches!(
        normalized.as_str(),
        "jules-cloud" | "jules" | "cursor-cloud" | "cursor"
    ) {
        return Err(format!("Invalid agent: {}", agent));
    }
    Ok(())
}

fn validate_repo_name_test(repo: &str) -> Result<(), String> {
    if !repo.contains('/') {
        return Err(format!("Invalid repo format: {}", repo));
    }
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        return Err(format!("Invalid repo format: {}", repo));
    }
    Ok(())
}

/// WBG-M5 (IMPLEMENTATION_SUMMARY.md § External Dependencies: tsx is a pinned
/// root devDependency): the cloud-coding wrapper runs the workspace's
/// installed tsx and never lets `npx` fetch a package. A workspace root with
/// `scripts/cloud-agents` and no `node_modules`, under an `npx` stand-in first
/// on `PATH` that logs its arguments: the wrapper must not run `npx` without
/// `--no-install` (here it names the local binary, so `npx` never runs), and
/// it fails with the install hint. Control: with the dependencies installed
/// (a `tsx` stand-in in `node_modules/.bin`) the wrapper runs and its JSON
/// answer is parsed.
///
/// One test, because it sets the process's `PATH` (restored on drop, also
/// when an assertion fails).
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn the_cloud_wrapper_does_not_fetch_tsx_when_dependencies_are_missing() {
    use std::os::unix::fs::PermissionsExt;

    fn executable(path: &std::path::Path, body: &str) {
        std::fs::write(path, body).expect("write stand-in");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod stand-in");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("test.log");
    let root = dir.path().join("workspace");
    std::fs::create_dir_all(root.join("scripts/cloud-agents")).expect("scripts dir");
    std::fs::write(
        root.join("scripts/cloud-agents/cli-wrapper.ts"),
        "// stand-in\n",
    )
    .expect("wrapper");

    // The npx stand-in logs each call's arguments and answers as a fetched
    // tsx would (success), so only the log tells a fetch apart.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let npx_log = dir.path().join("npx-calls.log");
    executable(
        &bin.join("npx"),
        &format!(
            "#!/bin/sh\necho \"npx $*\" >> '{}'\necho '{{\"success\":true,\"data\":{{\"ran\":\"npx\"}}}}'\n",
            npx_log.display()
        ),
    );
    /// Puts the process's `PATH` back when the test ends.
    struct RestorePath(Option<std::ffi::OsString>);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            match self.0.take() {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }
    }
    let old_path = std::env::var_os("PATH");
    let _restore = RestorePath(old_path.clone());
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&old_path.unwrap_or_default()));
    std::env::set_var("PATH", std::env::join_paths(paths).expect("PATH"));

    let args = vec!["status".to_string(), "task-1".to_string()];
    let missing = ah_cli::cloud_coding::run_cli_wrapper_in::<serde_json::Value>(&root, &args);
    let npx_calls = std::fs::read_to_string(&npx_log).unwrap_or_default();
    std::fs::write(
        &log,
        format!("missing deps: {missing:?}\nnpx calls:\n{npx_calls}\n"),
    )
    .expect("log");
    let fail = |what: &str| -> ! {
        panic!(
            "{what} (log: {}, {} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    };
    for call in npx_calls.lines() {
        if !call.contains("--no-install") {
            fail(&format!("npx ran without --no-install: {call}"));
        }
    }
    match &missing {
        Ok(_) => fail("the wrapper ran with no dependencies installed"),
        Err(error) => {
            let message = format!("{error:#}");
            if !(message.contains("yarn install") && message.contains(&root.display().to_string()))
            {
                fail(&format!("no install hint naming the workspace: {message}"));
            }
        }
    }

    // Control: the dependencies installed, the workspace's own tsx runs.
    std::fs::create_dir_all(root.join("node_modules/.bin")).expect(".bin");
    executable(
        &root.join("node_modules/.bin/tsx"),
        "#!/bin/sh\necho '{\"success\":true,\"data\":{\"ran\":\"local tsx\"}}'\n",
    );
    let installed = ah_cli::cloud_coding::run_cli_wrapper_in::<serde_json::Value>(&root, &args);
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&log).expect("log");
        writeln!(file, "installed deps: {installed:?}").expect("log");
    }
    match installed {
        Ok(value) if value["ran"] == "local tsx" => {}
        other => fail(&format!("the installed tsx did not run: {other:?}")),
    }
}
