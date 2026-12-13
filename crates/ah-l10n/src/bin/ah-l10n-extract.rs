// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-l10n-extract [--check] <crate-dir>...`: the Rust half of
//! `just l10n-extract` (specs/Localization.md § Message API, "Extraction").
//! Writes each crate's `l10n/en/<namespace>.literals.ftl`; with `--check`,
//! writes nothing and exits 1 when a file is not what extraction would write.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

// The tool's whole interface is its stdout and stderr; a failed write to
// either has nowhere better to be reported.
macro_rules! out {
    ($($arg:tt)*) => {{ let _ = writeln!(std::io::stdout().lock(), $($arg)*); }};
}
macro_rules! err {
    ($($arg:tt)*) => {{ let _ = writeln!(std::io::stderr().lock(), $($arg)*); }};
}

fn main() -> ExitCode {
    let mut check = false;
    let mut crates: Vec<PathBuf> = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--check" => check = true,
            "-h" | "--help" => {
                out!("usage: ah-l10n-extract [--check] <crate-dir>...");
                return ExitCode::SUCCESS;
            }
            _ => crates.push(PathBuf::from(arg)),
        }
    }
    if crates.is_empty() {
        err!("usage: ah-l10n-extract [--check] <crate-dir>...");
        return ExitCode::from(2);
    }
    let mut failed = false;
    for dir in crates {
        match ah_l10n::extract::extract_crate(&dir, check) {
            Ok(report) => {
                if check && report.changed {
                    err!(
                        "stale: {} (run `just l10n-extract`)",
                        report.literals_file.display()
                    );
                    failed = true;
                } else if report.changed {
                    out!("wrote {}", report.literals_file.display());
                }
                for path in report.carried {
                    out!("carried reworded translations in {}", path.display());
                }
            }
            Err(error) => {
                err!("{}: {error}", dir.display());
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
