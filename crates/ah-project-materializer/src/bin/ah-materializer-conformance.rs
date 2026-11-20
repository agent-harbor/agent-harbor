// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-materializer-conformance` — run the project materializer conformance
//! suite against any materializer executable.
//!
//! ```text
//! ah-materializer-conformance --source <REPO@REV> --project <NAME>... \
//!     [--repo <ID>...] [--unknown-project <NAME>] [--expect <ID>=<COMMIT>...] \
//!     [--watch <DIR>...] [--work-dir <DIR>] [--config <JSON>] \
//!     [--capability <NAME>...] [--isolation sandbox|unconfined] \
//!     [--path <ID>:<PREFIX>] \
//!     -- <materializer argv...>
//! ```
//!
//! Prints one line per check and exits 0 when every check passed, 1 when one
//! did not, and 2 on a usage error.

#![allow(clippy::disallowed_methods)] // a command-line tool prints its report

use ah_project_materializer::Isolation;
use ah_project_materializer::conformance::{
    ConformanceFixture, ConformanceOptions, run_conformance,
};
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use clap::Parser;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Run the project materializer conformance suite against an executable")]
struct Args {
    /// Workspace source: repository (URL or path) and revision, `REPO@REV`.
    #[arg(long)]
    source: String,
    /// A project to select; repeatable.
    #[arg(long = "project", required = true)]
    projects: Vec<String>,
    /// A repository subset; repeatable.
    #[arg(long = "repo")]
    repos: Vec<String>,
    /// A project the source does not define (refusal check).
    #[arg(long, default_value = "ah-conformance-no-such-project")]
    unknown_project: String,
    /// Expected closure entry `ID=COMMIT`; repeatable.
    #[arg(long = "expect")]
    expect: Vec<String>,
    /// A directory resolve must not change; repeatable.
    #[arg(long = "watch")]
    watch: Vec<PathBuf>,
    /// Directory for preparer state and destinations (default: a temporary one).
    #[arg(long)]
    work_dir: Option<PathBuf>,
    /// The descriptor's configuration, as a JSON object.
    #[arg(long)]
    config: Option<String>,
    /// A capability the descriptor declares; repeatable.
    #[arg(long = "capability")]
    capabilities: Vec<String>,
    /// A directory of a closure repository for the path-prefix check,
    /// `ID:PREFIX` (default: the first directory of the materialized layout).
    #[arg(long = "path")]
    path: Option<String>,
    /// Isolation of describe and plan. `unconfined` runs the other checks
    /// where no sandbox exists; `plan-is-pure` then fails.
    #[arg(long, default_value = "sandbox")]
    isolation: String,
    /// The materializer's argv.
    #[arg(last = true, required = true)]
    argv: Vec<String>,
}

fn main() {
    let args = Args::parse();
    match run(args) {
        Ok(true) => std::process::exit(0),
        Ok(false) => std::process::exit(1),
        Err(error) => {
            eprintln!("ah-materializer-conformance: {error}");
            std::process::exit(2);
        }
    }
}

fn run(args: Args) -> Result<bool, String> {
    let (repository, revision) = args
        .source
        .rsplit_once('@')
        .ok_or_else(|| format!("--source {} is not REPO@REV", args.source))?;
    let mut expected = BTreeMap::new();
    for entry in &args.expect {
        let (id, commit) = entry
            .split_once('=')
            .ok_or_else(|| format!("--expect {entry} is not ID=COMMIT"))?;
        expected.insert(id.to_string(), commit.to_string());
    }
    let isolation = match args.isolation.as_str() {
        "sandbox" => Isolation::Sandbox,
        "unconfined" => Isolation::Unconfined,
        other => return Err(format!("unknown isolation {other}")),
    };
    let config = args
        .config
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| format!("--config is not JSON: {e}"))?;
    let temporary = tempfile::tempdir().map_err(|e| e.to_string())?;
    let work_dir = args.work_dir.unwrap_or_else(|| temporary.path().to_path_buf());
    std::fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;

    let descriptor = ProjectMaterializerDescriptor {
        id: "under-test".to_string(),
        argv: args.argv,
        protocol_version: PROTOCOL_VERSION,
        config,
        required_capabilities: args.capabilities,
        origin: DescriptorOrigin::Configuration {
            scope: "command-line".to_string(),
        },
    };
    let fixture = ConformanceFixture {
        source: SourceSpec {
            repository: repository.to_string(),
            revision: revision.to_string(),
        },
        projects: args.projects,
        repositories: (!args.repos.is_empty()).then_some(args.repos),
        unknown_project: args.unknown_project,
        expected_closure: expected,
        watched_roots: args.watch,
        work_dir,
        path_prefix: match args.path {
            None => None,
            Some(path) => match path.split_once(':') {
                Some((id, prefix)) if !id.is_empty() && !prefix.is_empty() => {
                    Some((id.to_string(), prefix.to_string()))
                }
                _ => return Err(format!("--path {path:?} is not ID:PREFIX")),
            },
        },
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let report = runtime.block_on(run_conformance(
        &descriptor,
        &fixture,
        ConformanceOptions { isolation },
    ));
    println!("{report}");
    Ok(report.passed())
}
