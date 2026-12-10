// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FHA-M4 R7, wired: the `ah` binary's `task create` on a host whose state is
//! a PostgreSQL hub's (the queue-location marker beside `daemon.sqlite`)
//! refuses a local-mode task, names the REST path, and creates no
//! `daemon.sqlite` (`specs/Auto-Daemonization.md`, the PostgreSQL-hub item).

use std::path::Path;
use std::process::Command;

use ah_process_output::ReliableOutput;

fn ah(home: &Path, workspace: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(workspace)
        .env("HOME", home)
        .env("AH_HOME", home.join("ah-home"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove(ah_domain_types::hub_mode::HUB_POSTGRES_URL_ENV)
        .env_remove("AH_REMOTE_SERVER");
    command
}

#[test]
fn a_local_task_create_on_a_postgres_hub_refuses_and_creates_no_daemon_database() {
    let home = tempfile::tempdir().expect("home");
    let state = home.path().join("ah-home");
    std::fs::create_dir_all(&state).expect("state directory");
    let database = state.join("daemon.sqlite");
    ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
        .expect("the hub's marker");
    let workspace = home.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    // A repository with one commit: `task create` reads its branch first.
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let git = Command::new("git")
            .args(args)
            .current_dir(&workspace)
            .env("HOME", home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .expect("git");
        assert!(git.success(), "git {args:?}");
    }

    let output = ah(home.path(), &workspace)
        .args([
            "task",
            "create",
            "r7-wiring",
            "--prompt",
            "nothing",
            "--execution",
            "local",
            "--non-interactive",
            "--push-to-remote",
            "false",
            "--fs-snapshots",
            "disable",
            "--working-copy",
            "in-place",
            // The guard runs before the dry run: a dry run that gets past it
            // prints a plan and succeeds.
            "--dry-run",
        ])
        .reliable_output()
        .expect("run ah task create");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a local task on a hub is refused; stderr: {stderr}"
    );
    assert!(
        stderr.contains("--execution server") && stderr.contains("--remote-server"),
        "the refusal names the REST path; stderr: {stderr}"
    );
    assert!(
        !stderr.contains("Error: Error:"),
        "one error prefix; stderr: {stderr}"
    );
    assert!(!database.exists(), "no daemon.sqlite was created");
}
