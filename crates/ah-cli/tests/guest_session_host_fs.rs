// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1: nothing session-scoped runs on, or writes to, a guest-mode
//! host's filesystem (`specs/Executor-Enrollment.md` §3.1.1, D3;
//! `specs/Durable-Execution-State-and-HA.md` §2: a `session_instance` shares
//! no writable filesystem with the host).
//!
//! A session runs end to end through the router and a fake guest whose runner
//! is a real `ah server guest-runner` confined to the guest's own directory:
//! an agent run, the task diff, a `Workspace` write, a snapshot and a recording seek.
//! The host's state, recordings, snapshot store, workspace roots and
//! temporary directory are tree-hashed before and after, and must not change.
//!
//! This file holds one test: it points the process's `TMPDIR` at a fresh
//! directory, which no other test in the binary may share.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeMap;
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
use ah_executor_control_proto::guest::TERMINAL_GUEST_CODES;
use ah_executor_control_proto::{
    PullRpcRequest, PullRpcResponse, WorkspaceInspection, WorkspaceOp,
};
use base64::Engine as _;
use failure_log::FailureLog;

const SESSION: &str = "guest-host-fs-session";

/// A digest of every entry below `dir`: path, kind, size and content.
fn tree_hash(dir: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path).display().to_string();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                out.insert(relative, "dir".to_string());
                walk(root, &path, out);
            } else if meta.is_file() {
                let bytes = std::fs::read(&path).unwrap_or_default();
                out.insert(
                    relative,
                    format!("file {} {}", bytes.len(), blake3::hash(&bytes)),
                );
            } else {
                out.insert(relative, format!("other {:?}", meta.file_type()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_session_host_filesystem_is_untouched() {
    let mut log = FailureLog::new("guest-sessions", "host-fs-untouched");
    // The host: its temporary directory, its state, its workspace roots.
    let host_tmp = scratch("host-tmp");
    let host_state = scratch("host-state");
    let host_workspaces = scratch("host-workspaces");
    std::env::set_var("TMPDIR", &host_tmp);
    std::env::set_var("XDG_STATE_HOME", &host_state);
    std::env::set_var("AH_EXECUTOR_WORKSPACE_ROOTS", &host_workspaces);
    let mut watched: Vec<PathBuf> = vec![
        host_tmp.clone(),
        host_state.clone(),
        host_workspaces.clone(),
    ];
    // The places a host daemon keeps recordings, its database and snapshots.
    watched.extend(ah_cli::server::executor_workspace::default_recording_roots());
    watched.push(ah_cli::server::executor_workspace::default_snapshot_root());
    if let Some(parent) = ah_server::recorder::default_daemon_db_path().parent() {
        watched.push(parent.to_path_buf());
    }
    watched.sort();
    watched.dedup();

    // The starting point's image: a repository with one commit.
    let image = scratch("image");
    std::fs::write(image.join("README.md"), "hello\n").unwrap();
    git(&image, &["init", "-q", "-b", "main"]);
    git(&image, &["add", "README.md"]);
    git(&image, &["commit", "-q", "-m", "init"]);

    let guests = scratch("g");
    let provisioner = FakeGuestProvisioner::local(&guests, env!("CARGO_BIN_EXE_ah"));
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

    let before: Vec<_> = watched.iter().map(|dir| tree_hash(dir)).collect();
    log.note(&format!(
        "watched host directories (entries before): {:?}",
        watched
            .iter()
            .zip(&before)
            .map(|(dir, tree)| (dir.display().to_string(), tree.len()))
            .collect::<Vec<_>>()
    ));

    let config = GuestRuntimeConfig {
        image: Some(image.display().to_string()),
        ..GuestRuntimeConfig::default()
    };
    let mut options = GuestSessionOptions::without_runtime(config.clone());
    options.provisioner = Some(Arc::new(provisioner));
    let router = GuestSessionServices::start(options).await;
    let services = RetainingLocalServices::new(
        router.clone(),
        Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
    );
    let root = workspace.display().to_string();
    let requests = vec![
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
        // The task diff the server reads after a run (`GET
        // /api/v1/tasks/{id}/diff`), served in the guest.
        PullRpcRequest::Workspace {
            session_id: SESSION.to_string(),
            root: root.clone(),
            op: WorkspaceOp::Inspect {
                inspection: WorkspaceInspection::TaskDiff {
                    task_id: "task-1".to_string(),
                },
            },
        },
        PullRpcRequest::Workspace {
            session_id: SESSION.to_string(),
            root: root.clone(),
            op: WorkspaceOp::Write {
                path: ".ah/notes.md".to_string(),
                bytes_b64: base64::engine::general_purpose::STANDARD.encode("task state\n"),
                append: false,
                expect: None,
                max_bytes: 1024 * 1024,
            },
        },
        PullRpcRequest::Workspace {
            session_id: SESSION.to_string(),
            root: root.clone(),
            op: WorkspaceOp::SnapshotCreate {
                name: Some("k2c".to_string()),
            },
        },
        PullRpcRequest::RecordingSeek {
            session_id: SESSION.to_string(),
            request_json: r#"{"moment_index":0}"#.to_string(),
        },
    ];
    let mut answers = Vec::new();
    for request in requests {
        let name = request.method_name();
        let response = dispatch(&services, request).await;
        log.note(&format!("{name}: {response:?}"));
        if let PullRpcResponse::Error(error) = &response {
            assert!(
                !TERMINAL_GUEST_CODES.contains(&error.code.as_str()),
                "{name} was refused by the router instead of served in the guest: {error:?}; log: {}",
                log.path().display()
            );
        }
        answers.push((name, response));
    }
    // The agent ran in the guest, and the diff is the guest's.
    assert!(
        matches!(&answers[0].1, PullRpcResponse::AgentExited(exit) if exit.exit_code == 0),
        "log: {}",
        log.path().display()
    );
    assert!(
        matches!(&answers[1].1, PullRpcResponse::Workspace { result } if format!("{result:?}").contains("changed by the agent")),
        "log: {}",
        log.path().display()
    );
    assert!(
        matches!(&answers[2].1, PullRpcResponse::Workspace { .. }),
        "log: {}",
        log.path().display()
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join(".ah/notes.md")).ok().as_deref(),
        Some("task state\n"),
        "the task state was written in the guest"
    );

    let after: Vec<_> = watched.iter().map(|dir| tree_hash(dir)).collect();
    for ((dir, before), after) in watched.iter().zip(&before).zip(&after) {
        if before != after {
            let added: Vec<_> = after.keys().filter(|k| !before.contains_key(*k)).collect();
            let changed: Vec<_> = after
                .iter()
                .filter(|(k, v)| before.get(*k).is_some_and(|b| b != *v))
                .map(|(k, _)| k)
                .collect();
            let removed: Vec<_> = before.keys().filter(|k| !after.contains_key(*k)).collect();
            panic!(
                "the host's {} changed: added {added:?}, changed {changed:?}, removed {removed:?}; log: {}",
                dir.display(),
                log.path().display()
            );
        }
    }

    router.teardown_session(SESSION, "test end").await.expect("teardown");
    assert!(!layout.base.exists(), "the guest is gone");
    for dir in [host_tmp, host_state, host_workspaces, image, guests] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
