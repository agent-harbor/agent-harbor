// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Replays Unspent Limits Loss over the recorded proxy series and prints the
//! backtest report as Markdown (milestone LSM5, LOSS-X1 of
//! `specs/Loss-Metrics.md`): the counts with and without the windows of
//! accounts unreachable at the rollover, and the per-account, per-week table.
//!
//! ```sh
//! cargo run -p ah-credentials --features test-support --example ull_backtest [-- <fixture>]
//! ```
//!
//! Without an argument the fixture is `ah_credentials::replay::recorded_fixture_path()`.
//! The computation is `ah_credentials::loss_backtest::replay_ull`, the one the
//! backtest test asserts.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_credentials::loss_backtest::{BacktestDefinition, FaultEvidence, replay_ull};
use ah_credentials::replay::{Recording, recorded_fixture_path};

fn main() -> ExitCode {
    let path = std::env::args_os().nth(1).map_or_else(recorded_fixture_path, PathBuf::from);
    let result = Recording::open(&path).map_err(|e| e.to_string()).and_then(|recording| {
        let definition = BacktestDefinition::default();
        let mut out = String::new();
        let unhealthy = ah_credentials::loss_backtest::unhealthy_accounts(&recording);
        out.push_str(&format!(
            "Accounts with a recorded healthy=0 sample: {} {:?}\n\n",
            unhealthy.len(),
            unhealthy
        ));
        for (title, evidence) in [
            (
                "No fault evidence (every window reachable)",
                FaultEvidence::None,
            ),
            ("Health gauge as fault evidence", FaultEvidence::HealthGauge),
        ] {
            let report =
                replay_ull(&recording, &definition, evidence).map_err(|e| e.to_string())?;
            out.push_str(&format!("### {title}\n\n{}\n", report.to_markdown()));
        }
        Ok(out)
    });
    match result {
        Ok(text) => match write!(std::io::stdout().lock(), "{text}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "error: {error}");
            ExitCode::FAILURE
        }
    }
}
