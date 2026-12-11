// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `amp-poc-backend` initialises logging through `ah_logging`, so a credential
//! in a record it logs is scrubbed on its way to the log file (FOBS-AREQ4,
//! specs/Fleet-Observability.md), and it takes the standard `--log-*` flags
//! (specs/Logging-Guidelines.md § "Implementation Requirements").
//!
//! The planted secret is in the path of a request no route serves, which the
//! server logs with its URI.

use std::net::SocketAddr;
use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_debug_log, free_local_port,
    run_until_logged_with, send_when_listening, unique_log_path,
};

/// The record that carries the planted secret.
const RECORD: &str = "unhandled request";

#[test]
fn logging_scrubs_a_planted_secret_from_amp_poc_backend() {
    let log_file = unique_log_path(
        Path::new(env!("CARGO_TARGET_TMPDIR")),
        "amp-poc-backend-logging-scrubs-secrets",
    );
    let addr = SocketAddr::from(([127, 0, 0, 1], free_local_port()));
    let mut command = command_with_debug_log(env!("CARGO_BIN_EXE_amp-poc-backend"), &log_file);
    command
        .arg("--addr")
        .arg(addr.to_string())
        .env_remove("AMP_POC_ADDR")
        .env_remove("AMP_POC_MARKER")
        .env_remove("AMP_POC_FRAMELOG")
        .env_remove("AMP_POC_SCENARIO_TOOLS");
    let request =
        format!("GET /{PLANTED_SECRET} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let run = run_until_logged_with(
        command,
        &log_file,
        RECORD,
        DEFAULT_TIMEOUT,
        send_when_listening(addr, request.into_bytes()),
    );
    run.assert_scrubbed(RECORD);
}
