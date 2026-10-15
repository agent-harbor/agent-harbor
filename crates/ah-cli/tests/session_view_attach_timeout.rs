// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session view` answers when the server it falls back to does not.
//!
//! Its last route to a session's terminal is the REST server's terminal
//! WebSocket. That step had no bound, so a server that accepted the connection
//! and then said nothing left `ah session view` hung, with no viewer and no
//! error — the opposite of what resolving the stream before opening the viewer
//! is for (`specs/CLI/session.md` § "ah session view").
//!
//! An integration test (`crates/ah-cli/tests`), which PR CI's `--lib` shard
//! does not run.
//!
//! @tag ah-cli
//! @tag cli

use std::time::{Duration, Instant};

#[tokio::test]
async fn session_view_resolution_is_bounded_by_an_unresponsive_server() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    // Accept and hold every connection without ever answering.
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let started = Instant::now();
    let resolved = tokio::time::timeout(
        Duration::from_secs(20),
        ah_cli::session_cmd::resolve_session_view_stream_within(
            Duration::from_millis(500),
            &format!("no-such-session-{}", std::process::id()),
            None,
            None,
            false,
            None,
            Some(format!("http://{address}")),
        ),
    )
    .await
    .expect("resolving must not hang on a server that never answers");
    silent.abort();
    let error = match resolved {
        Ok(_) => panic!("a silent server must not resolve"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains("did not answer"),
        "the error must say the server did not answer: {error:#}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}
