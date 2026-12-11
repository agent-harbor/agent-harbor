// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `loop-driver-poc` initialises logging through `ah_logging`, so a credential in a
//! record it logs is scrubbed on its way to the log file (FOBS-AREQ4,
//! specs/Fleet-Observability.md), and it takes the standard `--log-*` flags
//! (specs/Logging-Guidelines.md § "Implementation Requirements").
//!
//! The planted secret is in the workspace path, which does not exist,
//! so the safety check stops the driver before it starts an agent.

use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_debug_log, run_until_logged, unique_log_path,
    unique_scratch_dir,
};

/// The record that carries the planted secret.
const RECORD: &str = "Configuration";

#[test]
fn logging_scrubs_a_planted_secret_from_loop_driver_poc() {
    let target_tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let log_file = unique_log_path(target_tmp, "loop-driver-poc-logging-scrubs-secrets");
    let scratch = unique_scratch_dir(target_tmp, "ldp");
    let mut command = command_with_debug_log(env!("CARGO_BIN_EXE_loop-driver-poc"), &log_file);
    command
        .arg("--workspace")
        .arg(scratch.join(PLANTED_SECRET).join("missing"))
        .arg("--task")
        .arg("noop");
    let run = run_until_logged(command, &log_file, RECORD, DEFAULT_TIMEOUT);
    run.assert_scrubbed(RECORD);
    let _ = std::fs::remove_dir_all(&scratch);
}
