// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real `ah agent start` launch records what it runs in the agent file its
//! runner named (`specs/Live-Upgrades.md` § Detecting a pending upgrade): the
//! claim the runner created empty is written with the executable the
//! launch's own resolution chose, and a claim already written is left alone.
//!
//! The agent is a stand-in `claude` (`AH_CLAUDE_BINARY`), a shell script that
//! answers `--version` and exits; everything else is the real `ah` binary on
//! the host, unsandboxed (an agent in a devcontainer or VM records nothing).
//! The runner is not started: the test plays its part by creating the claim
//! and naming it, which `ah_tui::record::settle_runner_files` does and its
//! own unit tests cover.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Stdio};

use ah_agents::agent_record::{AGENT_FILE_ENV, AgentRecord, create_claim};

fn stand_in_agent(path: &Path) {
    std::fs::write(
        path,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; fi\nexit 0\n",
    )
    .expect("stand-in agent");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn agent_start(scratch: &Path, agent: &Path, agent_file: &Path) -> std::process::Output {
    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("workspace");
    let status = Command::new("git").args(["init", "-q"]).current_dir(&ws).status().expect("git");
    assert!(status.success());
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("home");
    Command::new(assert_cmd::cargo::cargo_bin!("ah"))
        .current_dir(&ws)
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "claude",
            "--non-interactive",
            "--no-record",
            "--working-copy",
            "in-place",
            "--prompt",
            "hi",
            "--cwd",
        ])
        .arg(&ws)
        .env("HOME", &home)
        .env("_AH_TEST_HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_CLAUDE_BINARY", agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env(AGENT_FILE_ENV, agent_file)
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("RUST_LOG", "warn")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .env_remove("IN_AGENT_SHELL")
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ah agent start")
}

#[test]
fn an_agent_launch_claims_its_runners_record() {
    let scratch = tempfile::tempdir().expect("scratch");
    let agent = scratch.path().join("claude");
    stand_in_agent(&agent);
    let agent_file = scratch.path().join("s.agent.json");
    create_claim(&agent_file).expect("the runner's claim");

    let output = agent_start(scratch.path(), &agent, &agent_file);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let record = AgentRecord::read(&agent_file)
        .unwrap_or_else(|error| panic!("the launch recorded itself ({error}); stderr: {stderr}"));
    assert_eq!(record.software, "claude");
    assert_eq!(record.executable, agent);
    assert_eq!(
        record.canonical_executable,
        agent.canonicalize().expect("canonical")
    );
    assert_eq!(
        record.resolution.override_value.as_deref(),
        agent.to_str(),
        "{record:?}"
    );

    // A second launch under the same runner (the agent's own `ah`) finds the
    // record written and leaves it.
    let other = scratch.path().join("claude-other");
    stand_in_agent(&other);
    let again = agent_start(scratch.path(), &other, &agent_file);
    assert_eq!(
        AgentRecord::read(&agent_file).expect("still a record"),
        record,
        "stderr: {}",
        String::from_utf8_lossy(&again.stderr)
    );
}
