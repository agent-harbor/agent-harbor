// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-cache-conformance` — run the cache backend conformance suite against
//! any backend process.
//!
//! ```text
//! ah-cache-conformance [--fixture <FIXTURE.json>] [--work-dir <DIR>] [--json] \
//!     -- <backend argv, with {store} where its store directory goes>
//! ```
//!
//! Without `--fixture` the synthetic fixture is generated in the work
//! directory. A fixture file is a `ConformanceFixture` as JSON
//! (`ah_cache_algebra::conformance`). Prints one line per check (or the
//! report as JSON) and exits 0 when every check of the backend's mode passed,
//! 1 when one did not, and 2 on a usage error.

#![allow(clippy::disallowed_methods)] // a command-line tool prints its report

use ah_cache_algebra::conformance::{CheckOutcome, ConformanceFixture, ProcessFactory, run};
use clap::Parser;
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Run the cache backend conformance suite against a backend process")]
struct Args {
    /// A fixture file (JSON); default: a generated synthetic fixture.
    #[arg(long)]
    fixture: Option<PathBuf>,
    /// Directory for stores, bundles and records (default: a temporary one).
    #[arg(long)]
    work_dir: Option<PathBuf>,
    /// Print the report as JSON.
    #[arg(long)]
    json: bool,
    /// The backend's argv; `{store}` is replaced by its store directory.
    #[arg(last = true, required = true)]
    argv: Vec<String>,
}

fn fail(message: String) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

fn main() {
    let args = Args::parse();
    let temporary;
    let work_dir = match &args.work_dir {
        Some(dir) => dir.clone(),
        None => {
            temporary = tempfile::tempdir()
                .unwrap_or_else(|error| fail(format!("cannot create a work directory: {error}")));
            temporary.path().to_path_buf()
        }
    };
    let fixture = match &args.fixture {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| fail(format!("{}: {error}", path.display())));
            serde_json::from_str(&text)
                .unwrap_or_else(|error| fail(format!("{}: {error}", path.display())))
        }
        None => ConformanceFixture::synthetic(&work_dir.join("fixture"))
            .unwrap_or_else(|error| fail(format!("cannot write the fixture: {error}"))),
    };
    let report = run(
        &ProcessFactory { argv: args.argv },
        &fixture,
        &work_dir.join("suite"),
    );
    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(error) => fail(format!("cannot print the report: {error}")),
        }
    } else {
        if let Some(backend) = &report.backend {
            println!(
                "backend {} {} ({})",
                backend.name, backend.version, backend.mode
            );
        }
        for check in &report.checks {
            match &check.outcome {
                CheckOutcome::Passed => println!("PASS {}", check.name),
                CheckOutcome::Failed(reason) => println!("FAIL {}: {reason}", check.name),
                CheckOutcome::NotRun(reason) => println!("NOT RUN {}: {reason}", check.name),
            }
        }
    }
    std::process::exit(if report.passed() { 0 } else { 1 });
}
