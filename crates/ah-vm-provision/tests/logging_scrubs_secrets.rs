// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-vm-provision` initialises logging through `ah_logging`, so a credential in a
//! record it logs is scrubbed on its way to the log file (FOBS-AREQ4,
//! specs/Fleet-Observability.md), and it takes the standard `--log-*` flags
//! (specs/Logging-Guidelines.md § "Implementation Requirements").
//!
//! The planted secret is the VM host. The ControlMaster record is
//! logged before `ssh` runs, and `ssh` is a missing file, so nothing
//! connects anywhere. The scratch directory is the short system temp
//! directory because the ControlMaster socket lives in `TMPDIR`.

use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_debug_log, run_until_logged, unique_log_path,
    unique_scratch_dir,
};

/// The record that carries the planted secret.
const RECORD: &str = "Starting ControlMaster for";

#[test]
fn logging_scrubs_a_planted_secret_from_ah_vm_provision() {
    let target_tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let log_file = unique_log_path(target_tmp, "ah-vm-provision-logging-scrubs-secrets");
    let scratch = unique_scratch_dir(&std::env::temp_dir(), "avp");
    let mut command = command_with_debug_log(env!("CARGO_BIN_EXE_ah-vm-provision"), &log_file);
    command
        .arg("--host")
        .arg(PLANTED_SECRET)
        .arg("--user")
        .arg("user")
        .arg("--public-key")
        .arg("ssh-ed25519 AAAAC3Nz test")
        .arg("verify")
        .env("AH_REMOTE_EXEC_SSH_BINARY", scratch.join("no-such-ssh"))
        .env("TMPDIR", &scratch)
        .env_remove("AH_PROVISION_HOST")
        .env_remove("AH_PROVISION_USER")
        .env_remove("AH_PROVISION_PASSWORD")
        .env_remove("AH_PROVISION_PUBLIC_KEY");
    let run = run_until_logged(command, &log_file, RECORD, DEFAULT_TIMEOUT);
    run.assert_scrubbed(RECORD);
    let _ = std::fs::remove_dir_all(&scratch);
}
