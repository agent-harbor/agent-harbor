// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-mutagen-sync` initialises logging through `ah_logging`, so a credential in a
//! record it logs is scrubbed on its way to the log file (FOBS-AREQ4,
//! specs/Fleet-Observability.md), and it takes the standard `--log-*` flags
//! (specs/Logging-Guidelines.md § "Implementation Requirements").
//!
//! The planted secret is in the project directory, which `check` logs
//! when it writes the default `mutagen.yml` there.

use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_debug_log, run_until_logged, unique_log_path,
    unique_scratch_dir,
};

/// The record that carries the planted secret.
const RECORD: &str = "Wrote mutagen.yml to";

#[test]
fn logging_scrubs_a_planted_secret_from_ah_mutagen_sync() {
    let target_tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let log_file = unique_log_path(target_tmp, "ah-mutagen-sync-logging-scrubs-secrets");
    let scratch = unique_scratch_dir(target_tmp, "ams");
    let project = scratch.join(PLANTED_SECRET);
    std::fs::create_dir(&project).expect("create the project directory");
    let mut command = command_with_debug_log(env!("CARGO_BIN_EXE_ah-mutagen-sync"), &log_file);
    command.arg("--project-dir").arg(&project).arg("check");
    let run = run_until_logged(command, &log_file, RECORD, DEFAULT_TIMEOUT);
    run.assert_scrubbed(RECORD);
    let _ = std::fs::remove_dir_all(&scratch);
}
