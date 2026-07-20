// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The single corpus-refresh tool for agent-request fixtures.
//!
//! This is the ONE Rust entry point behind `just capture-agent-request-fixtures`
//! and `just record-agent-archive`. It absorbs what used to be split across the
//! standalone `ah-agent-archive-recorder` crate, `scripts/extract-agent-request.py`,
//! and the `canon_tools()` change-point walk in `scripts/capture-agent-archives.sh`.
//! All of its work funnels through the single canonicalization function
//! ([`llm_api_proxy::scenario::canonical_tool_definitions`]) and the single
//! request-capture library ([`llm_api_proxy::request_recorder`]).
//!
//! ## Modes
//!
//! - **replay** (default): replay every `{agent}/{version}/request.json` under
//!   `--corpus` through the canonical capture path, refreshing
//!   `{out}/{agent}/{version}/tools.json`. `--agent` / `--version` restrict the
//!   replay to a single fixture (this is what `just record-agent-archive` uses).
//!   No provider calls — safe in CI. A no-op when the tool definitions are
//!   unchanged.
//!
//! - **from-log**: extract the first tool-bearing request body from a
//!   consolidated recorder sink (`--log`) and write it as
//!   `{corpus}/{agent}/{version}/request.json`. Replaces
//!   `scripts/extract-agent-request.py`.
//!
//! - **change-point**: walk an agent's ordered version list (`--order`), keeping
//!   a fixture only where the canonical tool schema changes and pruning
//!   redundant version dirs from both the corpus and the archive. Replaces the
//!   `canon_tools()` change-point walk in `scripts/capture-agent-archives.sh`.
//!
//! - **canonicalize**: print the canonical serialisation of a `tools.json` /
//!   `request.json`, for out-of-band comparison.
//!
//! Capturing brand-new requests from live agents remains a manual, opt-in step
//! (run a real agent against the scenario mock backend, whose runtime capture
//! path shares the exact same [`llm_api_proxy::request_recorder`] library).

use std::path::PathBuf;
use std::process::ExitCode;

use llm_api_proxy::request_recorder::{
    ProjectionSummary, canonicalize_file, extract_from_log, project_change_points, project_corpus,
};
use llm_api_proxy::scenario::agent_requests_base_dir;

fn usage() -> String {
    concat!(
        "usage:\n",
        "  capture-agent-request-fixtures [--corpus <DIR>] [--out <DIR>] [--agent <A>] [--version <V>]\n",
        "  capture-agent-request-fixtures from-log --log <FILE> --agent <A> --version <V> [--corpus <DIR>]\n",
        "  capture-agent-request-fixtures change-point --agent <A> --order <v1,v2,...> [--corpus <DIR>] [--out <DIR>]\n",
        "  capture-agent-request-fixtures canonicalize <FILE>"
    )
    .to_string()
}

fn main() -> ExitCode {
    // Legitimate CLI status output on a developer command, not application
    // logging (see specs/Public/Logging-Guidelines.md).
    #[allow(clippy::disallowed_methods)]
    match run() {
        Ok(Some(summary)) => {
            eprintln!(
                "capture-agent-request-fixtures: {} fixture(s) refreshed, {} unchanged, {} pruned",
                summary.written, summary.unchanged, summary.pruned
            );
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("capture-agent-request-fixtures: error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<Option<ProjectionSummary>, String> {
    let mut args = std::env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("from-log") => {
            args.next();
            run_from_log(args)
        }
        Some("change-point") => {
            args.next();
            run_change_point(args)
        }
        Some("canonicalize") => {
            args.next();
            run_canonicalize(args)
        }
        Some("-h") | Some("--help") => {
            #[allow(clippy::disallowed_methods)]
            {
                println!("{}", usage());
            }
            Ok(None)
        }
        _ => run_replay(args),
    }
}

/// Default replay: refresh fixtures from the recorded corpus.
fn run_replay(
    mut args: std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<Option<ProjectionSummary>, String> {
    let mut corpus: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut agent: Option<String> = None;
    let mut version: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--corpus" => corpus = Some(PathBuf::from(need(&mut args, "--corpus")?)),
            "--out" => out = Some(PathBuf::from(need(&mut args, "--out")?)),
            "--agent" => agent = Some(need(&mut args, "--agent")?),
            "--version" => version = Some(need(&mut args, "--version")?),
            other => return Err(format!("unexpected argument '{other}'\n{}", usage())),
        }
    }

    let corpus = corpus.ok_or_else(|| format!("--corpus is required\n{}", usage()))?;
    if !corpus.is_dir() {
        return Err(format!(
            "corpus directory does not exist: {}",
            corpus.display()
        ));
    }
    let out = resolve_out(out)?;

    project_corpus(&corpus, &out, agent.as_deref(), version.as_deref())
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Extract the tool-bearing request body from a consolidated recorder sink.
fn run_from_log(
    mut args: std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<Option<ProjectionSummary>, String> {
    let mut log: Option<PathBuf> = None;
    let mut corpus: Option<PathBuf> = None;
    let mut agent: Option<String> = None;
    let mut version: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--log" => log = Some(PathBuf::from(need(&mut args, "--log")?)),
            "--corpus" => corpus = Some(PathBuf::from(need(&mut args, "--corpus")?)),
            "--agent" => agent = Some(need(&mut args, "--agent")?),
            "--version" => version = Some(need(&mut args, "--version")?),
            other => return Err(format!("unexpected argument '{other}'\n{}", usage())),
        }
    }

    let log = log.ok_or_else(|| format!("--log is required\n{}", usage()))?;
    let corpus = corpus.ok_or_else(|| format!("--corpus is required\n{}", usage()))?;
    let agent = agent.ok_or_else(|| format!("--agent is required\n{}", usage()))?;
    let version = version.ok_or_else(|| format!("--version is required\n{}", usage()))?;

    let tools = extract_from_log(&log, &agent, &version, &corpus).map_err(|e| e.to_string())?;
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "capture-agent-request-fixtures: wrote {}/{}/{}/request.json ({tools} tools)",
            corpus.display(),
            agent,
            version
        );
    }
    Ok(None)
}

/// Change-point projection over an agent's ordered version list.
fn run_change_point(
    mut args: std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<Option<ProjectionSummary>, String> {
    let mut corpus: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut agent: Option<String> = None;
    let mut order: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--corpus" => corpus = Some(PathBuf::from(need(&mut args, "--corpus")?)),
            "--out" => out = Some(PathBuf::from(need(&mut args, "--out")?)),
            "--agent" => agent = Some(need(&mut args, "--agent")?),
            "--order" => order = Some(need(&mut args, "--order")?),
            other => return Err(format!("unexpected argument '{other}'\n{}", usage())),
        }
    }

    let corpus = corpus.ok_or_else(|| format!("--corpus is required\n{}", usage()))?;
    let agent = agent.ok_or_else(|| format!("--agent is required\n{}", usage()))?;
    let order = order.ok_or_else(|| format!("--order is required\n{}", usage()))?;
    let out = resolve_out(out)?;

    let versions: Vec<String> = order
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();

    project_change_points(&corpus, &out, &agent, &versions)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Print the canonical serialisation of one fixture / request body.
fn run_canonicalize(
    mut args: std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<Option<ProjectionSummary>, String> {
    let path = args
        .next()
        .ok_or_else(|| format!("canonicalize requires a <FILE>\n{}", usage()))?;
    let canonical = canonicalize_file(&PathBuf::from(&path)).map_err(|e| e.to_string())?;
    #[allow(clippy::disallowed_methods)]
    {
        println!("{canonical}");
    }
    Ok(None)
}

fn resolve_out(out: Option<PathBuf>) -> Result<PathBuf, String> {
    match out {
        Some(dir) => Ok(dir),
        None => agent_requests_base_dir().map_err(|e| e.to_string()),
    }
}

fn need(
    args: &mut std::iter::Peekable<impl Iterator<Item = String>>,
    flag: &str,
) -> Result<String, String> {
    args.next().ok_or_else(|| format!("{flag} requires a value\n{}", usage()))
}
