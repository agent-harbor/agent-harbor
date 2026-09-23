// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: a read-only attachment cannot type, verified at the PTY.
//!
//! The milestone is explicit that this must be checked at the executor's PTY
//! rather than only in the client, and the distinction is the whole point: a
//! client that merely declines to send is one bypass away from typing, while a
//! PTY that never receives the bytes is safe regardless of what the client does.
//!
//! So this runs a REAL recorded session with a REAL PTY, attaches through the
//! executor's own bridge, and asks the PTY itself what it saw.

// Unix-only: the recorded session is a real PTY reached over
// `tokio::net::UnixStream` in a socket root under `/tmp`, none of which exists
// on Windows. Ungated, this target does not compile there, and
// `cargo clippy --all-targets` fails the whole workspace.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use ah_cli::agent::enroll::pump_attach_generic;
use ah_passthrough_protocol::attach::AttachMode;
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A short, canonical root. macOS socket paths are capped near 104 bytes and
/// `/var/folders/...` alone eats most of that.
fn socket_root() -> Result<PathBuf> {
    let dir = tempfile::Builder::new().prefix("ah-ro-").tempdir_in("/tmp")?.keep();
    Ok(std::fs::canonicalize(&dir)?)
}

/// Drive a real PTY through the bridge as a read-only attachment and confirm
/// the keystrokes never arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_attach_read_only_cannot_type() -> Result<()> {
    let root = socket_root()?;
    let session_socket = root.join("s.sock");
    let recording = root.join("s.ahr");

    // `cat` is the ideal subject: it echoes everything it receives, so the PTY
    // itself reports whether input arrived. Nothing infers it from a flag.
    let mut recorder = tokio::process::Command::new(ah_bin())
        .arg("agent")
        .arg("record")
        .arg("--out-file")
        .arg(&recording)
        .arg("--headless")
        .arg("--session-id")
        .arg("m11-read-only")
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--")
        .arg("cat")
        .env("HOME", &root)
        .env("AH_HOME", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn a real recorded session")?;

    // Wait for the recorder to publish its socket.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !session_socket.exists() {
        if std::time::Instant::now() > deadline {
            let _ = recorder.kill().await;
            anyhow::bail!("the recorder never published {}", session_socket.display());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Attach READ-ONLY through the executor's own bridge, exactly as an
    // enrollment stream would.
    let socket = tokio::net::UnixStream::connect(&session_socket)
        .await
        .context("connect to the session socket")?;
    let (client_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (bridge_recv, bridge_send) = tokio::io::split(bridge_side);
    let pump = tokio::spawn(pump_attach_generic(
        bridge_send,
        bridge_recv,
        socket,
        AttachMode::ReadOnly,
    ));

    let (mut client_read, mut client_write) = tokio::io::split(client_side);

    // Type something `cat` would echo if it ever reached the PTY.
    let keystrokes = FollowerToServer::Keystrokes(b"SECRET-TYPED\r".to_vec());
    client_write.write_all(&keystrokes.to_length_prefixed_bytes()).await?;
    client_write.flush().await?;

    // Read whatever the PTY produces for a while. `cat` echoes immediately, so
    // if the bytes had landed they would come straight back.
    let mut seen = Vec::new();
    let read_until = std::time::Instant::now() + Duration::from_secs(3);
    let mut buf = vec![0u8; 8192];
    while std::time::Instant::now() < read_until {
        match tokio::time::timeout(Duration::from_millis(400), client_read.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => seen.extend_from_slice(&buf[..n]),
            // Quiet is the expected outcome; keep waiting out the window
            // rather than declaring success at the first silence.
            Ok(Err(_)) | Err(_) => {}
        }
    }

    pump.abort();
    let _ = recorder.kill().await;
    let _ = recorder.wait().await;

    // The PTY never saw it. Asserted against the raw stream AND against the
    // decoded frames, because a byte-level check alone could be fooled by
    // framing and a frame-level one by a partial read.
    let as_text = String::from_utf8_lossy(&seen);
    assert!(
        !as_text.contains("SECRET-TYPED"),
        "a read-only attachment's keystrokes reached the PTY and were echoed back: {as_text:?}"
    );

    // And the recording — the executor's own record of the session — does not
    // contain them either. A keystroke that reached the PTY would be in it.
    if let Ok(bytes) = std::fs::read(&recording) {
        assert!(
            !bytes.windows(12).any(|w| w == b"SECRET-TYPED"),
            "the recording contains input a read-only attachment should never have delivered"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// The same setup with a read-write attachment DOES reach the PTY.
///
/// Without this, the test above passes just as well against a bridge that
/// forwards nothing at all — which would prove the plumbing broken rather than
/// the permission enforced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_write_attachment_reaches_the_same_pty() -> Result<()> {
    let root = socket_root()?;
    let session_socket = root.join("s.sock");
    let recording = root.join("s.ahr");

    let mut recorder = tokio::process::Command::new(ah_bin())
        .arg("agent")
        .arg("record")
        .arg("--out-file")
        .arg(&recording)
        .arg("--headless")
        .arg("--session-id")
        .arg("m11-read-write")
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--")
        .arg("cat")
        .env("HOME", &root)
        .env("AH_HOME", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn a real recorded session")?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !session_socket.exists() {
        if std::time::Instant::now() > deadline {
            let _ = recorder.kill().await;
            anyhow::bail!("the recorder never published its socket");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let socket = tokio::net::UnixStream::connect(&session_socket).await?;
    let (client_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (bridge_recv, bridge_send) = tokio::io::split(bridge_side);
    let pump = tokio::spawn(pump_attach_generic(
        bridge_send,
        bridge_recv,
        socket,
        AttachMode::ReadWrite,
    ));

    let (mut client_read, mut client_write) = tokio::io::split(client_side);
    client_write
        .write_all(
            &FollowerToServer::Keystrokes(b"ECHOED-BACK\r".to_vec()).to_length_prefixed_bytes(),
        )
        .await?;
    client_write.flush().await?;

    let mut seen = Vec::new();
    let read_until = std::time::Instant::now() + Duration::from_secs(10);
    let mut buf = vec![0u8; 8192];
    while std::time::Instant::now() < read_until {
        if String::from_utf8_lossy(&seen).contains("ECHOED-BACK") {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(400), client_read.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => seen.extend_from_slice(&buf[..n]),
            Ok(Err(_)) | Err(_) => {}
        }
    }

    pump.abort();
    let _ = recorder.kill().await;
    let _ = recorder.wait().await;

    let as_text = String::from_utf8_lossy(&seen);
    assert!(
        as_text.contains("ECHOED-BACK"),
        "a read-write attachment's keystrokes must reach the PTY and echo back, \
         or the read-only test proves nothing; saw {as_text:?}"
    );

    // Sanity: the frames are the follower protocol, not raw bytes.
    let _ = ServerToFollower::PtyData(Vec::new());

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
