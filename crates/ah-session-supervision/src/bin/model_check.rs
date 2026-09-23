// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ah_session_supervision::run_model_suite;
use anyhow::{Context, Result, bail};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let repository_root = match args.next() {
        Some(path) => PathBuf::from(path),
        None => find_repository_root(&std::env::current_dir().context("read current directory")?)?,
    };
    if args.next().is_some() {
        bail!("usage: ah-session-supervision-model-check [repository-root]");
    }
    let report = run_model_suite(&repository_root, None)?;
    let generated: u64 = report.cases.iter().filter_map(|case| case.generated_states).sum();
    let distinct: u64 = report.cases.iter().filter_map(|case| case.distinct_states).sum();
    writeln!(
        io::stdout().lock(),
        "models={} generated_states={} distinct_states={} evidence={}",
        report.cases.len(),
        generated,
        distinct,
        report.evidence_root.display()
    )
    .context("write compact model-check summary to stdout")?;
    Ok(())
}

fn find_repository_root(start: &Path) -> Result<PathBuf> {
    for candidate in start.ancestors() {
        if candidate.join("Cargo.toml").is_file()
            && candidate.join("specs/Public/Agent-Session-Supervision.md").is_file()
        {
            return Ok(candidate.to_path_buf());
        }
    }
    bail!(
        "could not find Agent Harbor repository root from {}",
        start.display()
    )
}
