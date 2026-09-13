// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for AgentHarborFS snapshot-export cleanup token redaction.

use agentharborfs_daemon::AgentHarborFsDaemon;
use agentharborfs_proto::messages::Request;
use std::fs;
use std::path::PathBuf;

#[test]
fn snapshot_export_release_unknown_token_error_redacts_token() {
    let log_path = create_test_log("snapshot-export-release-unknown-token-redacts-token");
    let mut daemon = AgentHarborFsDaemon::new().expect("create daemon");
    let submitted_token = "agentharborfs-export-secret-token-should-not-appear";

    let err = daemon
        .handle_request(
            Request::snapshot_export_release(submitted_token.to_string()),
            std::process::id(),
        )
        .expect_err("unknown export cleanup token should return an error");

    fs::write(
        &log_path,
        format!("submitted_token=<redacted>\nerror={err}\n"),
    )
    .expect("write snapshot export release redaction log");
    let log_size = fs::metadata(&log_path).map(|meta| meta.len()).unwrap_or(0);

    assert_eq!(
        err,
        "unknown cleanup token",
        "unknown cleanup token errors should be stable and token-neutral; log={} ({} bytes)",
        log_path.display(),
        log_size
    );
    assert!(
        !err.contains(submitted_token),
        "snapshot_export_release must not reflect cleanup tokens into errors; log={} ({} bytes)",
        log_path.display(),
        log_size
    );
}

fn create_test_log(name: &str) -> PathBuf {
    let dir = PathBuf::from("target/test-logs/agentharborfs-daemon");
    fs::create_dir_all(&dir).expect("create agentharborfs-daemon test log dir");
    dir.join(format!(
        "{}-{}-{}.log",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ))
}
