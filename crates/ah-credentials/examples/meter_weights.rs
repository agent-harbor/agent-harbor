// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fits the window meter's weight per token kind under every hypothesis from
//! a recorded-series fixture of the remote proxy's Prometheus series, and
//! prints each pool's comparison (`specs/Credentials-Management.md` § Plan
//! cost, "Mix rescale"; milestone M6c).
//!
//! ```sh
//! python3 -I scripts/ews-proxy-series-fixture.py export --prometheus <URL> --start <T> --end <T> --out <RAW>
//! python3 -I scripts/ews-proxy-series-fixture.py sanitize --map <PRIVATE> --out <FIXTURE> <RAW>
//! cargo run -p ah-credentials --features test-support --example meter_weights -- \
//!     <FIXTURE> [--stride-seconds 3600] [--effective-from YYYY-MM-DD]
//! ```
//!
//! For each pool (one provider's accounts, one window kind) it prints, as
//! comment lines, every hypothesis' fit (its weights with their spread, its
//! separation, its residual, BIC and held-out error, its bootstrap refits)
//! or why it has none, which hypotheses the data reject and by what rule, and
//! the verdict. Only when the verdict supports a hypothesis whose weights the
//! provider's accounts share does it also print a draft `[[meter_weights]]`
//! entry of `crates/ah-llm-cost/data/plan-capacity-priors.toml` naming that
//! hypothesis and the evidence. Nothing is written: weights are recorded only
//! by a reviewed change to the priors file. The increments are
//! `ah_credentials::meter_fit::pool_increments`, the comparison
//! `ah_account_limits::meter_weights::report`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_account_limits::meter_weights::{
    self, BIC_REJECTION, FitOptions, HELD_OUT_Z, HypothesisFit, HypothesisResult, Standing,
    TokenKind, Verdict,
};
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
    let _ = writeln!(
        out,
        "# Rule: a hypothesis whose BIC exceeds the lowest by more than {BIC_REJECTION} is \
         rejected; one is supported only when every hypothesis was compared, every other is \
         rejected, and no other's held-out error is lower by more than {HELD_OUT_Z} standard \
         errors. Nothing is recorded."
    );
    for (provider, window) in pools(&recording) {
        let pool = pool_increments(&recording, provider, &window, stride);
        let _ = writeln!(
            out,
            "\n# {provider} {window}: {} increments; excluded {:?}",
            pool.increments.len(),
            pool.exclusions
        );
        let report = match meter_weights::report(&pool.increments, FitOptions::default()) {
            Ok(report) => report,
            Err(refusal) => {
                let _ = writeln!(out, "# {provider} {window}: refused: {refusal}");
                continue;
            }
        };
        let _ = writeln!(
            out,
            "# {} accounts, {} increments, whole-percent readings: {}, excluded {:?}",
            report.accounts, report.increments, report.whole_percent, report.exclusions
        );
        for result in &report.results {
            print_result(&mut out, result);
        }
        let verdict = match &report.verdict {
            Verdict::Supported(hypothesis) => {
                format!(
                    "supported: {} ({})",
                    hypothesis.id(),
                    hypothesis.statement()
                )
            }
            Verdict::CannotDistinguish { hypotheses, reason } => format!(
                "cannot distinguish {} ({reason:?})",
                hypotheses
                    .iter()
                    .map(|hypothesis| hypothesis.id())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let _ = writeln!(out, "# verdict: {verdict}");
        match report.draft_entry(provider, &window, &effective_from, &fitted_from) {
            Some(entry) => {
                let _ = writeln!(
                    out,
                    "# draft entry, to be recorded only by a reviewed change:\n{entry}"
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "# no entry: no hypothesis whose weights the provider's accounts share is supported"
                );
            }
        }
    }
    ExitCode::SUCCESS
}

fn print_result(out: &mut impl Write, result: &HypothesisResult) {
    let id = result.hypothesis.id();
    let standing = match &result.standing {
        Standing::Rejected { delta_bic } => format!("rejected, dBIC {delta_bic:.1}"),
        Standing::NotRejected { delta_bic } => format!("not rejected, dBIC {delta_bic:.1}"),
        Standing::NotFitted => "not compared".to_string(),
    };
    let held_out_z = result.held_out_z.map_or_else(String::new, |z| format!(", held-out z {z:.2}"));
    let _ = writeln!(
        out,
        "# {id} ({}): {standing}{held_out_z}",
        result.hypothesis.statement()
    );
    match &result.fit {
        Ok(fit) => print_fit(out, fit),
        Err(refusal) => {
            let _ = writeln!(out, "#   no weights: {refusal}");
        }
    }
}

fn print_fit(out: &mut impl Write, fit: &HypothesisFit) {
    let held_out = fit.held_out.map_or_else(
        || "none".to_string(),
        |held| format!("{:.4} pp over {}", held.rmse_pct, held.increments),
    );
    let _ = writeln!(
        out,
        "#   {} parameters, separation {:.4}, rms residual {:.4} pp, BIC {:.1}, held-out RMSE {held_out}, {} iterations, bootstrap {:?}",
        fit.parameters,
        fit.separation,
        fit.rms_residual_pct,
        fit.bic,
        fit.iterations,
        fit.bootstrap
    );
    for group in &fit.weights {
        let weights: Vec<String> = TokenKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let weight = group.weights[kind.index()]?;
                Some(format!(
                    "{} {:.4} ± {:.4}",
                    kind.as_str(),
                    weight.weight,
                    weight.spread
                ))
            })
            .collect();
        let _ = writeln!(
            out,
            "#   weights of {}: {}",
            group.group,
            weights.join(", ")
        );
    }
    let _ = writeln!(
        out,
        "#   {} capacity scales, {} drains",
        fit.scales.len(),
        fit.drains.len()
    );
}

fn usage(problem: &str) -> ExitCode {
    let _ = writeln!(
        std::io::stderr(),
        "error: {problem}\nusage: meter_weights <fixture> [--stride-seconds N] [--effective-from YYYY-MM-DD]"
    );
    ExitCode::FAILURE
}
