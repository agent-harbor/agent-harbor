// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-cred-test-server` initialises logging through `ah_logging`, so a
//! credential in a record it logs is scrubbed on its way to the log file
//! (FOBS-AREQ4, specs/Fleet-Observability.md), and it takes the standard
//! `--log-*` flags (specs/Logging-Guidelines.md § "Implementation
//! Requirements").
//!
//! The planted secret is sent where `/api/config` expects a boolean. Axum
//! rejects the body and logs the rejection, with the offending value, as a
//! TRACE event (`axum::rejection`), so the server runs at `--log-level trace`.

use std::net::SocketAddr;
use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_log_level, free_local_port,
    run_until_logged_with, send_when_listening, unique_log_path,
};

/// The record that carries the planted secret.
const RECORD: &str = "rejecting request";

#[test]
fn logging_scrubs_a_planted_secret_from_ah_cred_test_server() {
    let log_file = unique_log_path(
        Path::new(env!("CARGO_TARGET_TMPDIR")),
        "ah-cred-test-server-logging-scrubs-secrets",
    );
    let addr = SocketAddr::from(([127, 0, 0, 1], free_local_port()));
    let mut command = command_with_log_level(
        env!("CARGO_BIN_EXE_ah-cred-test-server"),
        &log_file,
        "trace",
    );
    command
        .arg("--port")
        .arg(addr.port().to_string())
        .env_remove("AH_CRED_TEST_SERVER_PORT");
    let body = format!("{{\"expired\":\"{PLANTED_SECRET}\"}}");
    let request = format!(
        "POST /api/config HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let run = run_until_logged_with(
        command,
        &log_file,
        RECORD,
        DEFAULT_TIMEOUT,
        send_when_listening(addr, request.into_bytes()),
    );
    run.assert_scrubbed(RECORD);
}
