// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1: `ah server guest-runner`, the guest half of a guest session
//! (`specs/Executor-Enrollment.md` §3.1.1, D2/D3). The runner is driven here
//! exactly as the host drives it over SSH: one frame on standard input, one
//! frame on standard output, a fixed argv. The "guest" is a private directory
//! the runner's processes are confined to by their environment.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use ah_executor_control_proto::guest::{
    GUEST_PROTOCOL_VERSION, GUEST_SESSION_MISMATCH_CODE, GuestReply, GuestRequest, SessionBundle,
};
use ah_executor_control_proto::{
    AgentCredentialEnv, PullRpcRequest, PullRpcResponse, read_message, write_message,
};
use failure_log::FailureLog;
use tokio::io::AsyncWriteExt as _;

const SESSION: &str = "guest-runner-session";

/// One fake guest: every directory its processes may write.
struct FakeGuest {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl FakeGuest {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("guest dir");
        let base = dunce::canonicalize(dir.path()).expect("canonical guest dir");
        for sub in [
            "run",
            "state",
            "home",
            "tmp",
            "workspace",
            "config",
            "data",
            "cache",
        ] {
            std::fs::create_dir_all(base.join(sub)).expect("guest subdir");
        }
        Self { _dir: dir, base }
    }

    fn root(&self) -> PathBuf {
        self.base.join("run")
    }

    fn workspace(&self) -> PathBuf {
        self.base.join("workspace")
    }

    fn command(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["server", "guest-runner"])
            .args(args)
            .env("HOME", self.base.join("home"))
            .env("TMPDIR", self.base.join("tmp"))
            .env("XDG_CONFIG_HOME", self.base.join("config"))
            .env("XDG_DATA_HOME", self.base.join("data"))
            .env("XDG_STATE_HOME", self.base.join("state"))
            .env("XDG_CACHE_HOME", self.base.join("cache"))
            .env("AH_EXECUTOR_WORKSPACE_ROOTS", self.workspace())
            .env("AH_GUEST_ROOT", self.root())
            .env("AH_GUEST_STATE_DIR", self.base.join("state").join("guest"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    /// Run one runner subcommand: `frame` in, one reply frame out.
    async fn exchange<T: serde::Serialize>(
        &self,
        log: &mut FailureLog,
        args: &[&str],
        frame: &T,
    ) -> GuestReply {
        let mut child = self.command(args).spawn().expect("spawn guest-runner");
        let mut stdin = child.stdin.take().expect("stdin");
        write_message(&mut stdin, frame).await.expect("write frame");
        stdin.shutdown().await.expect("close stdin");
        drop(stdin);
        let output = child.wait_with_output().await.expect("guest-runner output");
        log.output(&format!("guest-runner {}", args.join(" ")), &output);
        read_message(&mut output.stdout.as_slice()).await.unwrap_or_else(|error| {
            panic!("no reply frame ({error}); log: {}", log.path().display())
        })
    }

    async fn stop(&self, log: &mut FailureLog) {
        let _ = self.exchange(log, &["call"], &GuestRequest::Shutdown).await;
    }
}

/// A test that fails before `stop` (a failed assertion) would leave the
/// detached runner serving: kill it by its pid file, so a failing run leaves
/// no process behind.
impl Drop for FakeGuest {
    fn drop(&mut self) {
        let pid_file = self.root().join(ah_cli::server::guest_runner::PID_FILE);
        if let Ok(pid) = std::fs::read_to_string(&pid_file) {
            let _ = std::process::Command::new("kill").args(["-KILL", pid.trim()]).status();
        }
    }
}

fn bundle(credential: &str) -> SessionBundle {
    SessionBundle {
        protocol: GUEST_PROTOCOL_VERSION,
        session_id: SESSION.to_string(),
        deadline_unix: i64::MAX,
        server_url: None,
        recording_token: None,
        credential_env: vec![AgentCredentialEnv {
            name: "GUEST_TEST_CREDENTIAL".to_string(),
            value: credential.to_string(),
        }],
        credential_files: Vec::new(),
        extras_bundle_base64: None,
    }
}

fn agent_script(dir: &Path) -> PathBuf {
    let script = dir.join("agent.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s' \"$GUEST_TEST_CREDENTIAL\" > \"$PWD/agent-ran.txt\"\nexit 0\n",
    )
    .expect("agent script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

fn execute_agent(session: &str, script: &Path, cwd: &Path) -> PullRpcRequest {
    PullRpcRequest::ExecuteAgent {
        session_id: Some(session.to_string()),
        agent: "sh".to_string(),
        prompt: Some(script.display().to_string()),
        cwd: Some(cwd.display().to_string()),
        model: None,
        acp_agent_cmd: None,
        non_interactive: true,
        fs_snapshots: None,
        credential_files: Vec::new(),
        // The host forwards an ExecuteAgent without its credentials; the
        // runner takes them from the bundle.
        credential_env: Vec::new(),
        credential_reference: None,
        credential_projection: None,
        output_files: Vec::new(),
        prompt_snapshot: None,
        session_deadline_unix: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_runner_runs_the_agent_and_answers_on_stdout() {
    let mut log = FailureLog::new("guest-sessions", "runner-runs-agent");
    let guest = FakeGuest::new();

    // The handshake is answered before any bundle exists.
    let hello = guest
        .exchange(
            &mut log,
            &["call"],
            &GuestRequest::Hello {
                protocol: GUEST_PROTOCOL_VERSION,
            },
        )
        .await;
    assert!(
        matches!(hello, GuestReply::Hello { protocol, .. } if protocol == GUEST_PROTOCOL_VERSION),
        "{hello:?}; log: {}",
        log.path().display()
    );

    let installed = guest
        .exchange(&mut log, &["install-bundle"], &bundle("bundle-credential"))
        .await;
    assert_eq!(installed, GuestReply::Ack, "log: {}", log.path().display());
    let bundle_file = guest.root().join("bundle.json");
    let mode = std::fs::metadata(&bundle_file).expect("bundle file").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "the bundle is private to the runner");

    let started = guest.exchange(&mut log, &["serve", "--detach"], &GuestRequest::Status).await;
    assert_eq!(started, GuestReply::Ack, "log: {}", log.path().display());

    let script = agent_script(&guest.base.join("tmp"));
    let reply = guest
        .exchange(
            &mut log,
            &["call"],
            &GuestRequest::Rpc(Box::new(execute_agent(
                SESSION,
                &script,
                &guest.workspace(),
            ))),
        )
        .await;
    log.note(&format!("execute_agent reply: {reply:?}"));
    let GuestReply::Rpc(PullRpcResponse::AgentExited(exit)) = &reply else {
        guest.stop(&mut log).await;
        panic!(
            "expected AgentExited, got {reply:?}; log: {}",
            log.path().display()
        );
    };
    assert_eq!(exit.exit_code, 0, "log: {}", log.path().display());
    let written = std::fs::read_to_string(guest.workspace().join("agent-ran.txt"))
        .expect("the agent ran in the guest's workspace");
    assert_eq!(
        written, "bundle-credential",
        "the bundle's credential reached the agent"
    );

    // A diff of the same session is served by the same persistent runner.
    let status = guest.exchange(&mut log, &["call"], &GuestRequest::Status).await;
    assert!(
        matches!(&status, GuestReply::Status(s) if s.serving && s.session_id.as_deref() == Some(SESSION)),
        "{status:?}"
    );
    guest.stop(&mut log).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_runner_refuses_a_request_for_another_session() {
    let mut log = FailureLog::new("guest-sessions", "runner-refuses-other-session");
    let guest = FakeGuest::new();
    assert_eq!(
        guest.exchange(&mut log, &["install-bundle"], &bundle("c")).await,
        GuestReply::Ack
    );
    assert_eq!(
        guest.exchange(&mut log, &["serve", "--detach"], &GuestRequest::Status).await,
        GuestReply::Ack,
        "log: {}",
        log.path().display()
    );
    let script = agent_script(&guest.base.join("tmp"));

    let refusals = [
        execute_agent("another-session", &script, &guest.workspace()),
        PullRpcRequest::GetSessionDiff {
            session_id: "another-session".to_string(),
        },
        PullRpcRequest::ListBranches {
            workspace_path: None,
        },
    ];
    for request in refusals {
        let name = request.method_name();
        let reply =
            guest.exchange(&mut log, &["call"], &GuestRequest::Rpc(Box::new(request))).await;
        log.note(&format!("{name}: {reply:?}"));
        assert!(
            matches!(&reply, GuestReply::Refused(e) if e.code == GUEST_SESSION_MISMATCH_CODE),
            "{name} must be refused: {reply:?}; log: {}",
            log.path().display()
        );
    }
    assert!(
        !guest.workspace().join("agent-ran.txt").exists(),
        "nothing ran for another session"
    );

    // A bundle for another session is never installed over this one.
    let mut other = bundle("c");
    other.session_id = "another-session".to_string();
    let replaced = guest.exchange(&mut log, &["install-bundle"], &other).await;
    assert!(
        matches!(&replaced, GuestReply::Refused(e) if e.code == GUEST_SESSION_MISMATCH_CODE),
        "{replaced:?}"
    );
    guest.stop(&mut log).await;
}
