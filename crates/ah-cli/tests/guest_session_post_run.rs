// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Review of Batch K2c-1, owner decision D8 (`specs/Executor-Enrollment.md`
//! §3.1.1; §6.3 `EndSession`): a guest lives exactly as long as its session.
//!
//! A session's agent run ending does not end the session. Its post-run
//! surfaces (the task diff and the file reads the server sends as the
//! `Workspace` verb, §6.9, and the recording) are still served from its guest
//! after the run completed, and the guest is torn down only when the server
//! says the session ended (`EndSession`, sent when the session is deleted) or
//! when its deadline passes. Tearing it down at the end of the run would be
//! the option the owner rejected ("breaks post-run diff, review, file reads
//! and forks of that session").
//!
//! The session runs through the dispatcher, the result-retention wrapper and
//! the router into a fake guest whose runner is a real `ah server
//! guest-runner`, confined to the guest's own directory.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_cli::server::agent_result_retention::{
    AgentResultRetention, RetainingLocalServices, RetentionPolicy,
};
use ah_cli::server::guest_sessions::provisioner::FakeGuestProvisioner;
use ah_cli::server::guest_sessions::{
    GuestSessionOptions, GuestSessionServices, config::GuestRuntimeConfig,
};
use ah_cli::server::pull_rpc_dispatcher::dispatch;
use ah_executor_control_proto::guest::GUEST_SESSION_NOT_FOUND_CODE;
use ah_executor_control_proto::{
    PullRpcRequest, PullRpcResponse, WorkspaceInspection, WorkspaceOp, WorkspaceResult,
    WorkspaceScope,
};
use base64::Engine as _;
use failure_log::FailureLog;

const SESSION: &str = "guest-post-run-session";

/// A fresh directory with a short path: a fake guest's runner socket lives
/// below it, and a Unix socket path is at most 108 bytes.
fn scratch(name: &str) -> PathBuf {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", &unique[..8]));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Kills the fake guest's runner if the test ends before tearing it down (a
/// failed assertion), so a failing run leaves no process behind.
struct RunnerGuard(PathBuf);

impl Drop for RunnerGuard {
    fn drop(&mut self) {
        if let Ok(pid) = std::fs::read_to_string(&self.0) {
            let _ = std::process::Command::new("kill").args(["-KILL", pid.trim()]).status();
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn task_diff(root: &str) -> PullRpcRequest {
    PullRpcRequest::Workspace {
        session_id: SESSION.to_string(),
        root: root.to_string(),
        op: WorkspaceOp::Inspect {
            inspection: WorkspaceInspection::TaskDiff {
                task_id: "task-post-run".to_string(),
            },
        },
    }
}

fn read_readme(root: &str) -> PullRpcRequest {
    PullRpcRequest::Workspace {
        session_id: SESSION.to_string(),
        root: root.to_string(),
        op: WorkspaceOp::Read {
            scope: WorkspaceScope::Workspace,
            path: "README.md".to_string(),
            max_bytes: 64 * 1024,
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_guest_sessions_diff_and_files_are_served_until_it_ends() {
    let mut log = FailureLog::new("guest-sessions", "post-run-until-end-session");
    // The starting point's image: a repository with one commit.
    let image = scratch("image");
    std::fs::write(image.join("README.md"), "hello\n").unwrap();
    git(&image, &["init", "-q", "-b", "main"]);
    git(&image, &["add", "README.md"]);
    git(&image, &["commit", "-q", "-m", "init"]);

    let guests = scratch("g");
    let provisioner = FakeGuestProvisioner::local(&guests, env!("CARGO_BIN_EXE_ah"));
    let guest_dir = provisioner.guest_dir(SESSION);
    let layout = provisioner.layout(SESSION);
    let workspace = layout.workspaces().join("repo");
    let _runner = RunnerGuard(layout.root().join(ah_cli::server::guest_runner::PID_FILE));
    let agent = guests.join("agent.sh");
    std::fs::write(
        &agent,
        "#!/bin/sh\nprintf 'changed by the agent\\n' >> README.md\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig {
        image: Some(image.display().to_string()),
        ..GuestRuntimeConfig::default()
    });
    options.provisioner = Some(Arc::new(provisioner));
    let router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    let root = workspace.display().to_string();

    // The run, to completion.
    let ran = dispatch(
        &services,
        PullRpcRequest::ExecuteAgent {
            session_id: Some(SESSION.to_string()),
            agent: "sh".to_string(),
            prompt: Some(agent.display().to_string()),
            cwd: Some(root.clone()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        },
    )
    .await;
    log.note(&format!("run: {ran:?}"));
    assert!(
        matches!(&ran, PullRpcResponse::AgentExited(exit) if exit.exit_code == 0),
        "log: {}",
        log.path().display()
    );

    // After the run: the guest is still there, and so is everything the
    // server reads after a run. The deadline is a day away, so the backstop
    // sweep leaves it alone.
    assert_eq!(router.sweep_deadlines_once().await, 0);
    assert_eq!(router.live_sessions().await, vec![SESSION.to_string()]);
    assert!(guest_dir.exists(), "the guest outlives its agent run");
    for round in ["right after the run", "again, later"] {
        let diff = dispatch(&services, task_diff(&root)).await;
        let file = dispatch(&services, read_readme(&root)).await;
        log.note(&format!("{round}: diff {diff:?}\n  file {file:?}"));
        assert!(
            matches!(&diff, PullRpcResponse::Workspace { result } if format!("{result:?}").contains("changed by the agent")),
            "{round}: the task diff is served from the guest; log: {}",
            log.path().display()
        );
        let content = match &file {
            PullRpcResponse::Workspace {
                result: WorkspaceResult::File { bytes_b64, .. },
            } => base64::engine::general_purpose::STANDARD.decode(bytes_b64).expect("base64"),
            other => panic!(
                "{round}: the file read is served from the guest: {other:?}; log: {}",
                log.path().display()
            ),
        };
        assert_eq!(
            String::from_utf8_lossy(&content),
            "hello
changed by the agent
",
            "{round}: the file as the agent left it"
        );
    }
    // The run's result is still retained for a server that reconnects.
    assert!(matches!(
        dispatch(
            &services,
            PullRpcRequest::AwaitAgentResult {
                session_id: SESSION.to_string()
            }
        )
        .await,
        PullRpcResponse::AgentExited(_)
    ));

    // The session ends (the server deleted it): only now is the guest gone.
    let ended = dispatch(
        &services,
        PullRpcRequest::EndSession {
            session_id: SESSION.to_string(),
        },
    )
    .await;
    log.note(&format!("end: {ended:?}"));
    assert_eq!(ended, PullRpcResponse::Ack, "log: {}", log.path().display());
    assert!(!guest_dir.exists(), "EndSession destroyed the guest");
    assert!(router.live_sessions().await.is_empty());
    let after = dispatch(&services, read_readme(&root)).await;
    assert!(
        matches!(&after, PullRpcResponse::Error(e) if e.code == GUEST_SESSION_NOT_FOUND_CODE),
        "an ended session is not served, on the guest or the host: {after:?}"
    );
    for dir in [image, guests] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
