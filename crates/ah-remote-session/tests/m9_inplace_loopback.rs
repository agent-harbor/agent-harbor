// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9 Layer-2 loopback integration test for the **in-place** server backend
//! (SSH-Remote-Sessions §1.1). Runs the real `RemoteSession` orchestrator in
//! its DEFAULT in-place mode over a real `ssh localhost` (the M1 local sshd
//! fixture), proving that:
//!
//!   * a forwarded `FsRequest` write from the agent side lands on the SAME real
//!     remote `--workdir` (verified by an independent SSH probe of the real
//!     disk), and is then readable by a remote command-exec child; and
//!   * a file written by a remote command is visible to the agent's forwarded
//!     `FsRequest` reads.
//!
//! Both directions confirm the in-place must-have: the agent's forwarded ops
//! and the remote command share one real remote filesystem with no overlay and
//! no FS-shim injection on the command.
//!
//! @tag ah-remote-session ssh-remote-sessions m9 inplace loopback layer2
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use agentharborfs_proto::messages::{FsRequest, FsResponse};
use agentharborfs_proto::{Request, Response};
use ah_recorder::command_exec::{SpawnAck, SpawnRequest};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
use tokio::net::UnixStream;

/// Keep ControlMaster / forward sockets under the AF_UNIX path cap.
fn use_short_socket_tmpdir() {
    // SAFETY: each test binary runs as its own process under nextest.
    unsafe {
        std::env::set_var("TMPDIR", "/tmp");
    }
}

fn require_daemon() -> PathBuf {
    if let Some(p) = std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN") {
        let p = PathBuf::from(p);
        if p.exists() {
            return p;
        }
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.ancestors().nth(3).map(|a| a.to_path_buf()))
    });
    if let Some(target_dir) = target_dir {
        for profile in &["debug", "release"] {
            let candidate = target_dir.join(profile).join("ah-remote-session-daemon");
            if candidate.exists() {
                return candidate;
            }
        }
    }
    panic!(
        "ah-remote-session-daemon binary not found; built by `just build-rust-test-binaries`; \
         set AH_REMOTE_SESSION_DAEMON_BIN to override."
    )
}

/// Connect an FD-less remote AgentHarborFS client to the forwarded FS socket.
fn fs_client(local_fs: &std::path::Path) -> AgentHarborFsClient {
    let cfg = ClientConfig::builder("m9-inplace-test-shim", "0")
        .feature("remote")
        .read_timeout(Duration::from_secs(10))
        .build()
        .expect("client config");
    AgentHarborFsClient::connect(local_fs, &cfg)
        .expect("FD-less remote handshake on in-place FS socket")
}

/// Issue a single `FsRequest` over the forwarded FS socket and return the
/// `FsResponse`.
fn fs(client: &mut AgentHarborFsClient, req: FsRequest) -> FsResponse {
    match client.send_request(Request::fs(req)).expect("send FsRequest") {
        Response::Fs(inner) => inner,
        other => panic!("expected Response::Fs, got {other:?}"),
    }
}

/// In DEFAULT in-place mode over real ssh localhost, an agent-side forwarded FS
/// write and a remote command both act on the SAME real remote `--workdir`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ah_ssh_inplace_agent_edits_real_remote_fs() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    // A real remote workdir the session operates in-place under.
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");
    let workdir = format!("/tmp/ah-m9-inplace-{}", std::process::id());
    probe
        .exec(&format!("mkdir -p '{workdir}'"), Duration::from_secs(15))
        .await
        .expect("create remote workdir");

    // Open the session in the DEFAULT in-place mode (no shim deployed).
    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        // Bound cleanup after a panic/drop without constraining active sessions.
        idle_timeout_secs: Some(30),
        mode: ServerMode::default(), // in-place (the spec default)
        workdir: Some(workdir.clone()),
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open in-place remote session");
    assert_eq!(ServerMode::default(), ServerMode::InPlace);

    let local_fs = session.local_fs_socket().to_path_buf();
    let local_cmd = session.local_command_exec_socket().to_path_buf();

    // === Direction 1: agent forwarded-FS write → real disk + readable by a command ===
    let agent_payload = b"written-by-agent-harbor-fs\n".to_vec();
    {
        let mut client = fs_client(&local_fs);
        let handle = match fs(
            &mut client,
            FsRequest::create("/from_agent.txt".to_string(), true, true),
        ) {
            FsResponse::Handle(h) => h.handle,
            other => panic!("create: expected Handle, got {other:?}"),
        };
        match fs(
            &mut client,
            FsRequest::write(handle, 0, agent_payload.clone()),
        ) {
            FsResponse::Written(w) => assert_eq!(w.len, agent_payload.len()),
            other => panic!("write: expected Written, got {other:?}"),
        }
        match fs(&mut client, FsRequest::close(handle)) {
            FsResponse::Ok(_) => {}
            other => panic!("close: expected Ok, got {other:?}"),
        }
    }

    // (a) It persists on the REAL remote disk (independent SSH probe — no overlay).
    let on_disk = probe
        .exec(
            &format!("cat '{workdir}/from_agent.txt'"),
            Duration::from_secs(15),
        )
        .await
        .expect("probe agent-written file");
    assert_eq!(
        on_disk.stdout.as_bytes(),
        agent_payload.as_slice(),
        "agent's forwarded FS write must land on the real remote disk under --workdir"
    );

    // (b) A remote command-exec child reads the agent-written file. The child
    //     runs DIRECTLY on the real FS (no FS-shim injection in in-place mode),
    //     so it sees the same bytes. It appends a line proving it ran.
    {
        let mut stream = UnixStream::connect(&local_cmd).await.expect("connect command-exec");
        let script = "cat from_agent.txt > read_by_cmd.txt; echo cmd-done >> read_by_cmd.txt";
        let req = SpawnRequest::new(
            "sh",
            &["-c".to_string(), script.to_string()],
            &[],
            None,
            80,
            24,
        );
        let (mut rd, mut wr) = stream.split();
        req.write_to(&mut wr).await.expect("send SpawnRequest");
        let ack = SpawnAck::read_from(&mut rd).await.expect("read SpawnAck");
        assert!(ack.ok, "remote spawn must succeed: {}", ack.error_str());
        // Drain until the child exits (relay ends), then drop.
        let mut buf = vec![0u8; 4096];
        use tokio::io::AsyncReadExt;
        loop {
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        drop(stream);
    }

    // The command, acting on the same real FS, produced a file containing the
    // agent's bytes + its own marker.
    let mut produced = String::new();
    for _ in 0..40 {
        let out = probe
            .exec(
                &format!("cat '{workdir}/read_by_cmd.txt' 2>/dev/null || true"),
                Duration::from_secs(15),
            )
            .await
            .unwrap();
        if out.stdout.contains("cmd-done") {
            produced = out.stdout;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        produced.contains("written-by-agent-harbor-fs") && produced.contains("cmd-done"),
        "the remote command must read the agent-written file from the SAME real FS; got: {produced:?}"
    );

    // === Direction 2: command-written file → visible to agent forwarded reads ===
    probe
        .exec(
            &format!("printf 'written-by-command' > '{workdir}/from_cmd.txt'"),
            Duration::from_secs(15),
        )
        .await
        .expect("command writes a file on the real FS");

    {
        let mut client = fs_client(&local_fs);
        let handle = match fs(
            &mut client,
            FsRequest::open("/from_cmd.txt".to_string(), true, false, false),
        ) {
            FsResponse::Handle(h) => h.handle,
            other => panic!("open from_cmd: expected Handle, got {other:?}"),
        };
        let data = match fs(&mut client, FsRequest::read(handle, 0, 64)) {
            FsResponse::Data(d) => d.data,
            other => panic!("read from_cmd: expected Data, got {other:?}"),
        };
        assert_eq!(
            data, b"written-by-command",
            "the agent's forwarded FS read must observe the command-written bytes"
        );
        let _ = fs(&mut client, FsRequest::close(handle));
    }

    session.close().await.expect("close in-place session");
}
