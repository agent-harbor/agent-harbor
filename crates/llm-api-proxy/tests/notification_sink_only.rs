// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! A capture launch handed only `--notification-sink` binds no notification
//! socket and delivers its notifications by connecting to the sink
//! (`specs/LLM-Request-Capture.md`, LRC-AREQ6: the capture wrapper the macOS
//! default sandbox runs uses the socket-free notification sink).
//!
//! The real `llm-api-proxy raw-tls-mitm-launch` runs, with a shell child that
//! exits at once. The test binds the sink as the recorder does and reads what
//! arrives. On macOS the launch runs under a Seatbelt profile
//! (`sandbox-exec`) that refuses every AF_UNIX `bind(2)` — the refusal that
//! used to fail the default sandboxed, captured `ah <agent>` launch with a
//! bare `EPERM` — so the launch succeeding there is the proof that it bound
//! nothing; elsewhere the test checks that no socket file appeared.
//!
//! # Mocks
//!
//! None. The child is `/bin/sh -c 'exit 0'`: what is under test is the
//! wrapper's notification channel, not an agent.

use ah_process_output::ReliableOutput as _;
use std::io::Read as _;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use llm_api_proxy::notification_socket::ExpectedEventRequest;
use ssz::Decode as _;

/// Every frame the sink receives on its one connection, until the launch
/// closes it.
fn read_frames(mut stream: std::os::unix::net::UnixStream) -> Vec<ExpectedEventRequest> {
    stream.set_read_timeout(Some(Duration::from_secs(60))).expect("read timeout");
    let mut frames = Vec::new();
    loop {
        let mut len = [0u8; 4];
        if stream.read_exact(&mut len).is_err() {
            break;
        }
        let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
        stream.read_exact(&mut body).expect("read a frame");
        frames.push(ExpectedEventRequest::from_ssz_bytes(&body).expect("decode a frame"));
    }
    frames
}

/// Every socket file under `dir`.
fn sockets_under(dir: &Path) -> Vec<std::path::PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_socket() {
            found.push(entry.path());
        } else if kind.is_dir() {
            found.extend(sockets_under(&entry.path()));
        }
    }
    found
}

#[test]
fn a_sink_only_launch_binds_no_socket_and_delivers_to_the_sink() {
    let root = tempfile::tempdir().expect("tempdir");
    let root_path = root.path().canonicalize().expect("canonical tempdir");
    let sink_dir = root_path.join("sink");
    let out_dir = root_path.join("capture");
    std::fs::create_dir_all(&sink_dir).expect("mkdir sink");
    let sink_path = sink_dir.join("sink.sock");
    let sink = UnixListener::bind(&sink_path).expect("bind the sink as the recorder does");
    // Polled with a deadline rather than a blocking `accept`, so a launch that
    // never connects fails the assertions below instead of hanging the test.
    sink.set_nonblocking(true).expect("nonblocking sink");
    let reader = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            match sink.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).expect("blocking stream");
                    return read_frames(stream);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Vec::new();
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => panic!("accept on the sink: {error}"),
            }
        }
    });

    let proxy = env!("CARGO_BIN_EXE_llm-api-proxy");
    let launch_args: Vec<String> = vec![
        "raw-tls-mitm-launch".into(),
        // A connect-redirect origin is required; a TEST-NET address nothing
        // dials.
        "--origin".into(),
        "192.0.2.1:443".into(),
        "--route".into(),
        "api.anthropic.com=http://127.0.0.1:9".into(),
        "--child-env-template".into(),
        "HTTPS_PROXY=http://{mitm_addr}".into(),
        "--out-dir".into(),
        out_dir.to_string_lossy().into_owned(),
        "--notification-sink".into(),
        sink_path.to_string_lossy().into_owned(),
        "--".into(),
        "/bin/sh".into(),
        "-c".into(),
        "exit 0".into(),
    ];
    let mut command = if cfg!(target_os = "macos") {
        // Everything allowed but an AF_UNIX bind, which is what the macOS
        // default sandbox refuses the wrapper (its `(deny network*)`).
        let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
        command
            .arg("-p")
            .arg("(version 1)(allow default)(deny network-bind (local unix-socket))")
            .arg(proxy);
        command
    } else {
        std::process::Command::new(proxy)
    };
    let output = command
        .args(&launch_args)
        .env("HOME", &root_path)
        .env("RUST_LOG", "info")
        .reliable_output()
        .expect("run raw-tls-mitm-launch");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a sink-only launch must start its child and succeed, binding nothing: {:?}\n{stderr}",
        output.status
    );
    assert!(
        !stderr.contains("Starting raw MITM launch notification socket"),
        "no notification socket is started: {stderr}"
    );

    let frames = reader.join().expect("the sink reader");
    assert!(
        matches!(
            frames.first(),
            Some(ExpectedEventRequest::TrafficSourceRecords(_))
        ),
        "the sink receives the launch's stream, its sources declaration first: {frames:?}\n{stderr}"
    );
    assert_eq!(
        sockets_under(&root_path),
        vec![sink_path],
        "the only socket is the recorder's sink: the launch bound none of its own"
    );
}
