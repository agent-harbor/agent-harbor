// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-update-helper.exe`: see `ah_windows_updater::cli` for the commands.

use ah_windows_updater::cli::{Command, USAGE, WINDOWS_ONLY, emit_error, parse_args, run_portable};
use ah_windows_updater::status::HelperStatus;

fn run(cmd: &Command) -> HelperStatus {
    if let Some(status) = run_portable(cmd) {
        return status;
    }
    #[cfg(windows)]
    {
        ah_windows_updater::win::app::run(cmd)
    }
    #[cfg(not(windows))]
    {
        emit_error(WINDOWS_ONLY);
        HelperStatus::Usage
    }
}

fn main() {
    let args: Vec<String> =
        std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let status = match parse_args(&args) {
        Ok(cmd) if cmd.runs_here() => run(&cmd),
        Ok(_) => {
            emit_error(WINDOWS_ONLY);
            HelperStatus::Usage
        }
        Err(e) => {
            emit_error(&format!("ah-update-helper: {e}"));
            emit_error(USAGE.trim_end());
            HelperStatus::Usage
        }
    };
    std::process::exit(status.code());
}
