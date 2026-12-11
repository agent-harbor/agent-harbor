// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `agentharborfs-fuse-stress` initialises logging through `ah_logging`, so a credential in a
//! record it logs is scrubbed on its way to the log file (FOBS-AREQ4,
//! specs/Fleet-Observability.md), and it takes the standard `--log-*` flags
//! (specs/Logging-Guidelines.md § "Implementation Requirements").
//!
//! The planted secret is in the path of the (empty) tree `fingerprint` reads.

use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_debug_log, run_until_logged, unique_log_path,
    unique_scratch_dir,
};

/// The record that carries the planted secret.
const RECORD: &str = "fingerprinting tree";

#[test]
fn logging_scrubs_a_planted_secret_from_agentharborfs_fuse_stress() {
    let target_tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let log_file = unique_log_path(
        target_tmp,
        "agentharborfs-fuse-stress-logging-scrubs-secrets",
    );
    let scratch = unique_scratch_dir(target_tmp, "ahfss");
    let tree = scratch.join(PLANTED_SECRET);
    std::fs::create_dir(&tree).expect("create the tree");
    let mut command =
        command_with_debug_log(env!("CARGO_BIN_EXE_agentharborfs-fuse-stress"), &log_file);
    command.arg("fingerprint").arg("--path").arg(&tree);
    let run = run_until_logged(command, &log_file, RECORD, DEFAULT_TIMEOUT);
    run.assert_scrubbed(RECORD);
    let _ = std::fs::remove_dir_all(&scratch);
}
