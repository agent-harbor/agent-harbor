// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Offline capture command for agent-request fixtures.
//!
//! This is the deterministic, network-free capture entrypoint behind the
//! `just capture-agent-request-fixtures` target. It replays a corpus of
//! *recorded* agent requests (the scripted exchanges captured previously from
//! real agents) through the same canonicalization the runtime capture path
//! uses ([`llm_api_proxy::scenario::capture_agent_request`]) and refreshes the
//! canonical fixtures under `agent-requests/{agent}/{version}/tools.json`.
//!
//! Because it consumes recorded request bodies, it performs **no provider
//! calls** and is safe to run in CI. Capturing brand-new requests from live
//! agents remains a manual, opt-in step (run a real agent against the scenario
//! mock backend with `--strict-tools-validation` and
//! `FORCE_TOOLS_VALIDATION_FAILURE=1`, which drives the identical
//! `capture_agent_request` path and drops a new file into the recorded corpus).
//!
//! Usage:
//!
//! ```text
//! capture-agent-request-fixtures --corpus <DIR> [--out <DIR>]
//! ```
//!
//! - `--corpus <DIR>` is the recorded-request corpus, laid out as
//!   `<DIR>/{agent}/{version}/request.json`.
//! - `--out <DIR>` is the fixture root to refresh. When omitted it resolves via
//!   [`llm_api_proxy::scenario::agent_requests_base_dir`] (the
//!   `LLM_API_PROXY_AGENT_REQUESTS_DIR` override, else the repo's canonical
//!   `agent-requests/`).
//!
//! Exit code is `0` on success. The command is a no-op (writes nothing) when the
//! recorded tool definitions are unchanged.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use llm_api_proxy::scenario::{agent_requests_base_dir, capture_agent_request};
use serde_json::Value as JsonValue;

fn usage() -> String {
    "usage: capture-agent-request-fixtures --corpus <DIR> [--out <DIR>]".to_string()
}

fn main() -> ExitCode {
    // Legitimate CLI status output on a developer command, not application
    // logging (see specs/Public/Logging-Guidelines.md).
    #[allow(clippy::disallowed_methods)]
    match run() {
        Ok(summary) => {
            eprintln!(
                "capture-agent-request-fixtures: {} fixture(s) refreshed, {} unchanged",
                summary.written, summary.unchanged
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("capture-agent-request-fixtures: error: {err}");
            ExitCode::FAILURE
        }
    }
}

struct Summary {
    written: usize,
    unchanged: usize,
}

fn run() -> Result<Summary, String> {
    let mut corpus: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--corpus" => {
                corpus =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        format!("--corpus requires a value\n{}", usage())
                    })?));
            }
            "--out" => {
                out =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        format!("--out requires a value\n{}", usage())
                    })?));
            }
            "-h" | "--help" => {
                #[allow(clippy::disallowed_methods)] // CLI help output.
                {
                    println!("{}", usage());
                }
                return Ok(Summary {
                    written: 0,
                    unchanged: 0,
                });
            }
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

    let out = match out {
        Some(dir) => dir,
        None => agent_requests_base_dir().map_err(|e| e.to_string())?,
    };

    capture_from_corpus(&corpus, &out)
}

/// Replay every `{agent}/{version}/request.json` under `corpus` through the
/// canonical capture path, refreshing fixtures under `out`.
fn capture_from_corpus(corpus: &Path, out: &Path) -> Result<Summary, String> {
    let mut written = 0usize;
    let mut unchanged = 0usize;

    let mut agents: Vec<PathBuf> = std::fs::read_dir(corpus)
        .map_err(|e| format!("failed to read corpus {}: {e}", corpus.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    agents.sort();

    for agent_dir in agents {
        let agent = agent_dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("invalid agent dir name: {}", agent_dir.display()))?
            .to_string();

        let mut versions: Vec<PathBuf> = std::fs::read_dir(&agent_dir)
            .map_err(|e| format!("failed to read {}: {e}", agent_dir.display()))?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();

        for version_dir in versions {
            let version = version_dir
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| format!("invalid version dir name: {}", version_dir.display()))?
                .to_string();

            let request_file = version_dir.join("request.json");
            if !request_file.exists() {
                continue;
            }

            let raw = std::fs::read_to_string(&request_file)
                .map_err(|e| format!("failed to read {}: {e}", request_file.display()))?;
            let request_body: JsonValue = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid JSON in {}: {e}", request_file.display()))?;

            let did_write = capture_agent_request(out, &agent, &version, &request_body)
                .map_err(|e| format!("capture failed for {agent}/{version}: {e}"))?;

            if did_write {
                written += 1;
            } else {
                unchanged += 1;
            }
        }
    }

    Ok(Summary { written, unchanged })
}
