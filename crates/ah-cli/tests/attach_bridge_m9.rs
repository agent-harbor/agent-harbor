// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: the executor's bridge between an attach stream and the
//! recorder socket, driven over a real pipe.
//!
//! The QUIC handshake is not what this asserts — the bridge is. Bytes from the
//! recorder must reach the attached client unaltered, and bytes from a
//! read-only client must never reach the recorder, both of which are true or
//! false independently of the transport carrying them.

use ah_cli::agent::enroll::pump_attach_generic;
use ah_passthrough_protocol::attach::AttachMode;
use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A read-write attachment: output flows down, keystrokes flow up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_bridge_carries_output_down_and_keystrokes_up() -> Result<()> {
    // `client` stands in for the QUIC stream, `recorder` for the session
    // socket. Duplex pipes because the bridge only needs AsyncRead/AsyncWrite.
    let (client_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (recorder_side, bridge_socket) = tokio::io::duplex(64 * 1024);
    let (bridge_recv, bridge_send) = tokio::io::split(bridge_side);

    let pump = tokio::spawn(pump_attach_generic(
        bridge_send,
        bridge_recv,
        bridge_socket,
        AttachMode::ReadWrite,
    ));

    let (mut client_read, mut client_write) = tokio::io::split(client_side);
    let (mut recorder_read, mut recorder_write) = tokio::io::split(recorder_side);

    // PTY output reaches the client byte for byte, including the escape codes
    // and invalid UTF-8 that any stringifying path would mangle.
    let output = [0x1b, b'[', b'2', b'J', 0x00, 0xff, b'h', b'i'];
    recorder_write.write_all(&output).await?;
    recorder_write.flush().await?;

    let mut seen = vec![0u8; output.len()];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client_read.read_exact(&mut seen),
    )
    .await??;
    assert_eq!(seen, output, "PTY output must cross unaltered");

    // And a keystroke reaches the recorder.
    client_write.write_all(b"ls -la\r").await?;
    client_write.flush().await?;
    let mut typed = vec![0u8; 7];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        recorder_read.read_exact(&mut typed),
    )
    .await??;
    assert_eq!(&typed, b"ls -la\r");

    pump.abort();
    Ok(())
}

/// A read-only attachment still sees output, and its keystrokes go nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_attachment_sees_output_but_cannot_type() -> Result<()> {
    let (client_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (recorder_side, bridge_socket) = tokio::io::duplex(64 * 1024);
    let (bridge_recv, bridge_send) = tokio::io::split(bridge_side);

    let pump = tokio::spawn(pump_attach_generic(
        bridge_send,
        bridge_recv,
        bridge_socket,
        AttachMode::ReadOnly,
    ));

    let (mut client_read, mut client_write) = tokio::io::split(client_side);
    let (mut recorder_read, mut recorder_write) = tokio::io::split(recorder_side);

    // Watching works: a viewer is a viewer, not a blocked client.
    recorder_write.write_all(b"agent output").await?;
    recorder_write.flush().await?;
    let mut seen = vec![0u8; 12];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client_read.read_exact(&mut seen),
    )
    .await??;
    assert_eq!(&seen, b"agent output");

    // Typing does not. The bytes are dropped HERE, on the executor — this is
    // the check that holds even if the edge filter is bypassed or buggy.
    client_write.write_all(b"rm -rf /\r").await?;
    client_write.flush().await?;

    // Nothing arrives. A read with a deadline is the only honest way to assert
    // an absence: waiting forever would hang, and not waiting at all would
    // pass before the bytes could have arrived anyway.
    let mut leaked = vec![0u8; 1];
    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(750),
        recorder_read.read_exact(&mut leaked),
    )
    .await;
    assert!(
        outcome.is_err(),
        "a read-only client's keystrokes must never reach the recorder; got {leaked:?}"
    );

    // And the viewer is still connected afterwards: dropping input must not
    // tear down the attachment.
    recorder_write.write_all(b"more").await?;
    recorder_write.flush().await?;
    let mut still = vec![0u8; 4];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client_read.read_exact(&mut still),
    )
    .await??;
    assert_eq!(
        &still, b"more",
        "a dropped keystroke must not end the stream"
    );

    pump.abort();
    Ok(())
}

/// The recorder closing ends the attachment rather than hanging it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_session_ending_closes_the_attachment() -> Result<()> {
    let (client_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (recorder_side, bridge_socket) = tokio::io::duplex(64 * 1024);
    let (bridge_recv, bridge_send) = tokio::io::split(bridge_side);

    let pump = tokio::spawn(pump_attach_generic(
        bridge_send,
        bridge_recv,
        bridge_socket,
        AttachMode::ReadWrite,
    ));

    // The session ends.
    drop(recorder_side);

    // The bridge returns rather than leaving a client waiting on a stream that
    // will never produce another byte.
    let finished = tokio::time::timeout(std::time::Duration::from_secs(5), pump).await;
    assert!(
        finished.is_ok(),
        "the bridge must finish when the recorder closes"
    );

    drop(client_side);
    Ok(())
}
