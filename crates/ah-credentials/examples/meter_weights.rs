// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fits the window meter's weight per token kind from a recorded-series
//! fixture of the remote proxy's Prometheus series and prints each pool's
//! result (`specs/Credentials-Management.md` § Plan cost, "Mix rescale";
//! milestone M6c).
//!
//! ```sh
//! python3 -I scripts/ews-proxy-series-fixture.py export --prometheus <URL> --start <T> --end <T> --out <RAW>
//! python3 -I scripts/ews-proxy-series-fixture.py sanitize --map <PRIVATE> --out <FIXTURE> <RAW>
//! cargo run -p ah-credentials --features test-support --example meter_weights -- \
//!     <FIXTURE> [--stride-seconds 3600] [--effective-from YYYY-MM-DD]
//! ```
//!
//! For each pool (one provider's accounts, one window kind) it prints either
//! a `[[meter_weights]]` entry of `crates/ah-llm-cost/data/plan-capacity-priors.toml`,
//! preceded by comment lines with what the fit rests on, or a comment saying
//! why the pool was refused. Nothing is written: an entry is recorded by a
//! reviewed change to the priors file. The increments are
//! `ah_credentials::meter_fit::pool_increments`, the fit
//! `ah_account_limits::meter_weights::fit`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_account_limits::meter_weights;
use ah_credentials::meter_fit::{DEFAULT_STRIDE_SECONDS, pool_increments, pools};
use ah_credentials::replay::Recording;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut fixture = None;
    let mut stride = DEFAULT_STRIDE_SECONDS;
    let mut effective_from = chrono::Utc::now().date_naive().to_string();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stride-seconds" => match args.next().and_then(|value| value.parse().ok()) {
                Some(value) => stride = value,
                None => return usage("--stride-seconds needs a number"),
            },
            "--effective-from" => match args.next() {
                Some(value) => effective_from = value,
                None => return usage("--effective-from needs a date"),
            },
            path if fixture.is_none() && !path.starts_with("--") => {
                fixture = Some(PathBuf::from(path));
            }
            other => return usage(&format!("unexpected argument {other:?}")),
        }
    }
    let Some(path) = fixture else {
        return usage("no fixture named");
    };
    let recording = match Recording::open(&path) {
        Ok(recording) => recording,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let range = recording
        .time_range()
        .map_or_else(String::new, |(start, end)| format!(" {start}..{end}"));
    let fitted_from = format!("{name}{range}");
    let mut out = std::io::stdout().lock();
    for (provider, window) in pools(&recording) {
        let pool = pool_increments(&recording, provider, &window, stride);
        let _ = writeln!(
            out,
            "# {provider} {window}: {} increments; excluded {:?}",
            pool.increments.len(),
            pool.exclusions
        );
        match meter_weights::fit(&pool.increments) {
            Ok(fit) => {
                let _ = writeln!(
                    out,
                    "# separation {:.3}, rms residual {:.4} pp, {} bootstrap refits, {:?}",
                    fit.separation, fit.rms_residual_pct, fit.replicas, fit.exclusions
                );
                let _ = writeln!(
                    out,
                    "{}",
                    fit.to_toml_entry(provider, &window, &effective_from, &fitted_from)
                );
            }
            Err(refusal) => {
                let _ = writeln!(out, "# {provider} {window}: refused: {refusal}\n");
            }
        }
    }
    ExitCode::SUCCESS
}

fn usage(problem: &str) -> ExitCode {
    let _ = writeln!(
        std::io::stderr(),
        "error: {problem}\nusage: meter_weights <fixture> [--stride-seconds N] [--effective-from YYYY-MM-DD]"
    );
    ExitCode::FAILURE
}
