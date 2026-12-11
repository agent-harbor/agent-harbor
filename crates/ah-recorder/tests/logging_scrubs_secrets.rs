// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `inspect_ahr` initialises logging through `ah_logging`, so a credential in a
//! record it logs is scrubbed on its way to the log file (FOBS-AREQ4,
//! specs/Fleet-Observability.md), and it takes the standard `--log-*` flags
//! (specs/Logging-Guidelines.md § "Implementation Requirements").
//!
//! The planted secret is in the terminal output of a recording, which
//! the tool logs event by event.

use std::path::Path;

use ah_logging::test_utils::planted_secret::{
    DEFAULT_TIMEOUT, PLANTED_SECRET, command_with_debug_log, run_until_logged, unique_log_path,
    unique_scratch_dir,
};
use ah_recorder::format::{RecData, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};

/// The record that carries the planted secret.
const RECORD: &str = "ahr event json";

#[test]
fn logging_scrubs_a_planted_secret_from_inspect_ahr() {
    let target_tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let log_file = unique_log_path(target_tmp, "inspect_ahr-logging-scrubs-secrets");
    let scratch = unique_scratch_dir(target_tmp, "iahr");
    let recording = scratch.join("planted.ahr");
    let mut writer =
        AhrWriter::create(&recording, WriterConfig::default()).expect("create the recording");
    let output = format!("$ export TOKEN={PLANTED_SECRET}\r\n");
    writer
        .append_record(Record::Data(RecData::new(now_ns(), 0, output.into_bytes())))
        .expect("record the output");
    writer.finalize().expect("finish the recording");
    let mut command = command_with_debug_log(env!("CARGO_BIN_EXE_inspect_ahr"), &log_file);
    command.arg(&recording);
    let run = run_until_logged(command, &log_file, RECORD, DEFAULT_TIMEOUT);
    run.assert_scrubbed(RECORD);
    let _ = std::fs::remove_dir_all(&scratch);
}
