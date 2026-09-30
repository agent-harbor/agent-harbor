// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Argument parsing for the `active-proxy-cost-bench` report CLI.
//!
//! Parsing lives in the library, apart from the binary's measurement run, so
//! that the exact plan an argument vector selects is asserted directly and
//! in-process. A parser that silently dropped arguments would otherwise be
//! visible only as a CLI that runs the full baseline plan for too long.

use std::{ffi::OsString, path::PathBuf};

use thiserror::Error;

use crate::BenchmarkPlan;

/// One-line usage printed by `--help`.
pub const COST_BENCH_USAGE: &str =
    "Usage: active-proxy-cost-bench [--quick] [--samples N] [--fixture PATH] [--output PATH]";

/// What one `active-proxy-cost-bench` argument vector asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CostBenchCommand {
    /// Print [`COST_BENCH_USAGE`] and exit successfully.
    Help,
    /// Measure `plan` and write a create-only report.
    Run {
        plan: BenchmarkPlan,
        /// Explicit fixture executable; `None` selects the sibling binary.
        fixture: Option<PathBuf>,
        /// Explicit report path; `None` selects a unique default path.
        output: Option<PathBuf>,
    },
}

/// A rejected `active-proxy-cost-bench` argument vector.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CostBenchArgumentError {
    #[error("{0} requires a value")]
    MissingValue(&'static str),
    #[error("--samples must be a positive integer")]
    InvalidSamples,
    #[error("unknown argument: {0}")]
    Unknown(String),
    #[error("argument index overflow")]
    IndexOverflow,
}

/// Parses the arguments that follow the program name.
///
/// Arguments apply in order: `--quick` replaces the plan with
/// [`BenchmarkPlan::smoke`], so a `--samples` that precedes it is discarded.
/// `--help` wins as soon as it is reached. The plan is returned unvalidated;
/// [`crate::CostHarness::new`] validates it before any fixture is spawned.
pub fn parse_cost_bench_arguments(
    arguments: &[OsString],
) -> Result<CostBenchCommand, CostBenchArgumentError> {
    let mut plan = BenchmarkPlan::baseline();
    let mut fixture = None;
    let mut output = None;
    let mut index = 0;

    while index < arguments.len() {
        match arguments[index].to_string_lossy().as_ref() {
            "--quick" => plan = BenchmarkPlan::smoke(),
            "--samples" => {
                let value = take_value(arguments, &mut index, "--samples")?;
                plan.samples = value
                    .to_string_lossy()
                    .parse()
                    .map_err(|_| CostBenchArgumentError::InvalidSamples)?;
            }
            "--fixture" => {
                fixture = Some(PathBuf::from(take_value(
                    arguments,
                    &mut index,
                    "--fixture",
                )?));
            }
            "--output" => {
                output = Some(PathBuf::from(take_value(
                    arguments, &mut index, "--output",
                )?));
            }
            "--help" | "-h" => return Ok(CostBenchCommand::Help),
            unknown => return Err(CostBenchArgumentError::Unknown(unknown.to_owned())),
        }
        index = index.checked_add(1).ok_or(CostBenchArgumentError::IndexOverflow)?;
    }

    Ok(CostBenchCommand::Run {
        plan,
        fixture,
        output,
    })
}

fn take_value(
    arguments: &[OsString],
    index: &mut usize,
    option: &'static str,
) -> Result<OsString, CostBenchArgumentError> {
    *index = index.checked_add(1).ok_or(CostBenchArgumentError::IndexOverflow)?;
    arguments
        .get(*index)
        .cloned()
        .ok_or(CostBenchArgumentError::MissingValue(option))
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        fs::File,
        io::Write,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{
        COST_BENCH_USAGE, CostBenchArgumentError, CostBenchCommand, parse_cost_bench_arguments,
    };
    use crate::BenchmarkPlan;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn parse(arguments: &[&str]) -> Result<CostBenchCommand, CostBenchArgumentError> {
        parse_cost_bench_arguments(&arguments.iter().map(OsString::from).collect::<Vec<_>>())
    }

    fn run_command(
        plan: BenchmarkPlan,
        fixture: Option<&str>,
        output: Option<&str>,
    ) -> CostBenchCommand {
        CostBenchCommand::Run {
            plan,
            fixture: fixture.map(PathBuf::from),
            output: output.map(PathBuf::from),
        }
    }

    /// Every accepted argument vector maps to exactly the requested plan,
    /// fixture and output. No assertion here depends on elapsed time.
    #[test]
    fn cost_cli_arguments_select_exactly_the_requested_plan() {
        run_logged("cost-cli-arguments", |log| {
            let mut quick_one = BenchmarkPlan::smoke();
            quick_one.samples = 1;
            let mut baseline_three = BenchmarkPlan::baseline();
            baseline_three.samples = 3;
            let mut quick_seven = BenchmarkPlan::smoke();
            quick_seven.samples = 7;

            // The explicit small plan comes first: a parser that ignores its
            // arguments fails this equality before any other case runs.
            let accepted: [(&[&str], CostBenchCommand); 10] = [
                (
                    &[
                        "--quick",
                        "--samples",
                        "1",
                        "--fixture",
                        "fixture-bin",
                        "--output",
                        "report.json",
                    ],
                    run_command(quick_one.clone(), Some("fixture-bin"), Some("report.json")),
                ),
                (&[], run_command(BenchmarkPlan::baseline(), None, None)),
                (
                    &["--quick"],
                    run_command(BenchmarkPlan::smoke(), None, None),
                ),
                (
                    &["--output", "o.json", "--quick", "--samples", "1"],
                    run_command(quick_one, None, Some("o.json")),
                ),
                (&["--samples", "3"], run_command(baseline_three, None, None)),
                (
                    &["--samples", "3", "--quick", "--samples", "7"],
                    run_command(quick_seven, None, None),
                ),
                (
                    &["--samples", "3", "--quick"],
                    run_command(BenchmarkPlan::smoke(), None, None),
                ),
                (&["--help"], CostBenchCommand::Help),
                (&["-h", "--no-such-option"], CostBenchCommand::Help),
                (&["--quick", "--help"], CostBenchCommand::Help),
            ];
            for (arguments, expected) in accepted {
                let actual = parse(arguments)?;
                writeln!(log, "arguments={arguments:?} parsed={actual:?}")?;
                ensure(
                    actual == expected,
                    "argument vector did not select the requested command",
                )?;
            }

            let rejected: [(&[&str], CostBenchArgumentError); 7] = [
                (
                    &["--samples"],
                    CostBenchArgumentError::MissingValue("--samples"),
                ),
                (
                    &["--quick", "--fixture"],
                    CostBenchArgumentError::MissingValue("--fixture"),
                ),
                (
                    &["--output"],
                    CostBenchArgumentError::MissingValue("--output"),
                ),
                (
                    &["--samples", "many"],
                    CostBenchArgumentError::InvalidSamples,
                ),
                (&["--samples", "-1"], CostBenchArgumentError::InvalidSamples),
                (
                    &["--bogus"],
                    CostBenchArgumentError::Unknown("--bogus".to_owned()),
                ),
                (
                    &["--quick", "--bogus", "--help"],
                    CostBenchArgumentError::Unknown("--bogus".to_owned()),
                ),
            ];
            for (arguments, expected) in rejected {
                let actual = parse(arguments);
                writeln!(log, "arguments={arguments:?} rejected={actual:?}")?;
                ensure(
                    actual.as_ref() == Err(&expected),
                    "argument vector was not rejected with the exact error",
                )?;
            }

            ensure(
                CostBenchArgumentError::MissingValue("--samples").to_string()
                    == "--samples requires a value"
                    && CostBenchArgumentError::InvalidSamples.to_string()
                        == "--samples must be a positive integer"
                    && CostBenchArgumentError::Unknown("x".to_owned()).to_string()
                        == "unknown argument: x",
                "argument diagnostics changed",
            )?;
            ensure(
                COST_BENCH_USAGE.starts_with("Usage: active-proxy-cost-bench ")
                    && ["--quick", "--samples N", "--fixture PATH", "--output PATH"]
                        .iter()
                        .all(|option| COST_BENCH_USAGE.contains(option)),
                "usage omits a supported option",
            )?;
            Ok(())
        });
    }

    fn run_logged(name: &str, test: impl FnOnce(&mut File) -> TestResult) {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-active-proxy-bench");
        std::fs::create_dir_all(&directory).expect("create cost CLI unit-test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = directory.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        let mut log = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique cost CLI unit-test log");
        if let Err(error) = test(&mut log) {
            let _ = writeln!(log, "FAILURE: {error:#}");
            let _ = log.flush();
            let bytes = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
            panic!(
                "Active Proxy cost CLI unit test failed; full output: {} ({bytes} bytes)",
                path.display()
            );
        }
    }

    fn ensure(condition: bool, message: &'static str) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }
}
