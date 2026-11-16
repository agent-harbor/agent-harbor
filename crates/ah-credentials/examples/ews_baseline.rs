// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recomputes the `MAS-AREQ7` baseline (`specs/Credentials-Management.md#mas-areq7`)
//! from the recorded proxy series (milestone EWS2) and prints it as JSON.
//!
//! ```sh
//! cargo run -p ah-credentials --features test-support --example ews_baseline [-- <fixture>]
//! ```
//!
//! Without an argument the fixture is `ah_credentials::replay::recorded_fixture_path()`:
//! `$AH_EWS_RECORDED_FIXTURE`, else the committed default path. The computation is
//! `ah_credentials::replay::compute_baseline`, the one the baseline test asserts.
//! Two definitions are printed: every weekly window whose reset passed inside the
//! recording (`all_completed`), and those observed for at least a day
//! (`observed_at_least_a_day`).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_credentials::replay::{
    BaselineDefinition, Recording, compute_baseline, recorded_fixture_path,
};

fn main() -> ExitCode {
    let path = std::env::args_os().nth(1).map_or_else(recorded_fixture_path, PathBuf::from);
    let recording = match Recording::open(&path) {
        Ok(recording) => recording,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let all = compute_baseline(&recording, &BaselineDefinition::default());
    let a_day = compute_baseline(
        &recording,
        &BaselineDefinition {
            min_observed_seconds: 86_400,
            ..BaselineDefinition::default()
        },
    );
    let summary = |baseline: &ah_credentials::replay::Baseline| {
        serde_json::json!({
            "completed_windows": baseline.completed.len(),
            "full_and_limited": baseline.full_and_limited,
            "full_never_limited": baseline.full_never_limited,
            "below_never_limited": baseline.below_never_limited,
            "below_and_limited": baseline.below_and_limited,
            "below_end_utilization_range": baseline.below_end_utilization_range,
            "unspent_account_weeks": baseline.unspent_account_weeks,
            "near_reset_sessions_per_account_hour": baseline.near_reset_load.sessions_per_account_hour(),
            "near_reset_account_hours": baseline.near_reset_load.account_hours(baseline.step_seconds),
            "far_from_reset_sessions_per_account_hour": baseline.far_from_reset_load.sessions_per_account_hour(),
            "far_from_reset_account_hours": baseline.far_from_reset_load.account_hours(baseline.step_seconds),
            "load_ratio": baseline.load_ratio(),
            "definition": baseline.definition,
        })
    };
    let report = serde_json::json!({
        "fixture": path,
        "time_range": recording.time_range(),
        "all_completed": summary(&all),
        "observed_at_least_a_day": summary(&a_day),
        "completed_windows": all.completed,
    });
    match serde_json::to_string_pretty(&report) {
        Ok(text) => {
            // The report is the program's output, so it goes to stdout as a
            // write that can fail (a closed pipe), not through a log.
            match writeln!(std::io::stdout().lock(), "{text}") {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "error: {error}");
            ExitCode::FAILURE
        }
    }
}
