// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One session's connections must not cost another session in the same
//! process its exec checks (agent-harbor #640).
//!
//! The REST executor and the in-VM services host many sessions' servers in
//! one process. Each server capped its connections at 1024, which is the
//! whole default soft `RLIMIT_NOFILE`, so one session that opened that many
//! left the process unable to `accept` at all: every other session's
//! handshakes went unanswered, and their exec checks failed closed.
//!
//! This test is the process: it lowers its own open-file limit to 600
//! (soft and hard, so raising it cannot help), runs two sessions' servers
//! with the default limits, and has session A open connections until it is
//! refused. Session B must then still shake hands and have its exec check
//! judged by its own policy. Since each connection costs this process two
//! descriptors (the client's end and the server's), session A alone could
//! exhaust them at about 290 connections; the process pool gives A a share
//! of 43 and refuses the rest with "trace server busy".
//!
//! It uses only the API the server had before the pool (`new`,
//! `with_exec_policy`, `run`), so it also runs against those sources, where
//! it fails: B's connection is never served.
//!
//! It is the only test in this binary, because the limit it sets is the
//! process's.

#![cfg(unix)]
// cspell:ignore rlim getrlimit setrlimit

mod support;

use ah_command_trace_proto::{
    ExecCheckRequest, ExecCheckResponse, HandshakeResponse, Request, Response, command_id_for_pid,
    decode_ssz, encode_ssz,
};
use ah_command_trace_server::RemovalPolicy;
use std::time::Duration;
use support::{handshake_request, serve};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// The open-file limit this test runs under, soft and hard.
const OPEN_FILE_LIMIT: libc::rlim_t = 600;

/// How long one step of session A's filling may take before A counts as
/// refused: a connection the server cannot accept is never answered.
const FILL_STEP: Duration = Duration::from_secs(2);

/// Lower this process's `RLIMIT_NOFILE` to `limit` (or to the hard limit,
/// if that is lower already), soft and hard.
fn lower_open_file_limit(limit: libc::rlim_t) {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the struct it is given, which is valid
    // and exclusively borrowed.
    let read = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut current) };
    assert_eq!(
        read,
        0,
        "read the open-file limit: {}",
        std::io::Error::last_os_error()
    );
    let limit = limit.min(current.rlim_max);
    let lowered = libc::rlimit {
        rlim_cur: limit,
        rlim_max: limit,
    };
    // SAFETY: `setrlimit` reads the struct it is given and changes only this
    // process's limit; lowering both limits is always permitted.
    let result = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lowered) };
    assert_eq!(
        result,
        0,
        "lower the open-file limit: {}",
        std::io::Error::last_os_error()
    );
}

/// Send `request` and read one response, or `None` if either fails or the
/// response does not arrive within `limit`.
async fn ask(stream: &mut UnixStream, request: &Request, limit: Duration) -> Option<Response> {
    let exchange = async {
        let bytes = encode_ssz(request);
        let len = u32::try_from(bytes.len()).ok()?;
        stream.write_all(&len.to_le_bytes()).await.ok()?;
        stream.write_all(&bytes).await.ok()?;
        let mut prefix = [0u8; 4];
        stream.read_exact(&mut prefix).await.ok()?;
        let mut body = vec![0u8; usize::try_from(u32::from_le_bytes(prefix)).ok()?];
        stream.read_exact(&mut body).await.ok()?;
        decode_ssz::<Response>(&body).ok()
    };
    tokio::time::timeout(limit, exchange).await.ok().flatten()
}

/// Shake hands, or `None` if the connection is not answered.
async fn try_handshake(stream: &mut UnixStream, limit: Duration) -> Option<HandshakeResponse> {
    match ask(stream, &handshake_request(), limit).await? {
        Response::Handshake(answer) => Some(answer),
        other => panic!("expected a handshake response, got {other:?}"),
    }
}

/// An exec check of `rm -rf ./build` in `workspace`: a removal the
/// workspace's policy allows, so an answer of "no" is a refusal, not the
/// policy's verdict.
fn exec_check(workspace: &std::path::Path) -> Request {
    Request::ExecCheck(ExecCheckRequest {
        command_id: command_id_for_pid(4242),
        pid: 4242,
        ppid: 4241,
        cwd: workspace.as_os_str().as_encoded_bytes().to_vec(),
        executable: b"rm".to_vec(),
        args: vec![b"rm".to_vec(), b"-rf".to_vec(), b"./build".to_vec()],
        session_id: b"session-b".to_vec(),
    })
}

#[tokio::test]
async fn one_session_at_its_cap_leaves_another_its_handshakes_and_exec_checks() {
    lower_open_file_limit(OPEN_FILE_LIMIT);
    let workspace_a = tempfile::tempdir().expect("session A's workspace");
    let workspace_b = tempfile::tempdir().expect("session B's workspace");
    let policy_a = RemovalPolicy::for_workspace(workspace_a.path());
    let policy_b = RemovalPolicy::for_workspace(workspace_b.path());
    let session_a = serve(|server| server.with_exec_policy(policy_a)).await;
    let session_b = serve(|server| server.with_exec_policy(policy_b)).await;

    // Session A opens connections until one is refused, or not answered at
    // all, or cannot even be opened, and keeps every one it was served.
    let mut held = Vec::new();
    let mut refusal = None;
    for _ in 0..2048 {
        let Ok(mut stream) = UnixStream::connect(session_a.socket()).await else {
            break;
        };
        match try_handshake(&mut stream, FILL_STEP).await {
            Some(answer) if answer.success => held.push(stream),
            Some(answer) => {
                refusal = answer.error_message;
                break;
            }
            None => break,
        }
    }
    assert!(!held.is_empty(), "session A was not served at all");

    // Session B is served as if A were not there.
    let mut traced = session_b.connect().await;
    let answer = try_handshake(&mut traced, support::STEP).await;
    assert!(
        answer.as_ref().is_some_and(|answer| answer.success),
        "with session A holding {} connections, session B's handshake was answered {answer:?}",
        held.len()
    );
    let mut checker = session_b.connect().await;
    let verdict = match ask(&mut checker, &exec_check(workspace_b.path()), support::STEP).await {
        Some(Response::ExecCheck(verdict)) => verdict,
        other => panic!(
            "with session A holding {} connections, session B's exec check was answered {other:?}",
            held.len()
        ),
    };
    assert_eq!(
        verdict,
        ExecCheckResponse {
            allow: true,
            reason: Vec::new(),
            policy_version: verdict.policy_version,
        },
        "session B's exec check was not judged by its policy: {}",
        String::from_utf8_lossy(&verdict.reason)
    );

    // Session A was refused by its own limit, in words its client can show.
    let refusal = refusal.map(|reason| String::from_utf8_lossy(&reason).into_owned());
    assert!(
        refusal.as_deref().is_some_and(|reason| reason.starts_with("trace server busy")),
        "session A was not told the server is busy after {} connections: {refusal:?}",
        held.len()
    );

    drop((held, traced, checker));
    session_a.stop().await;
    session_b.stop().await;
}
