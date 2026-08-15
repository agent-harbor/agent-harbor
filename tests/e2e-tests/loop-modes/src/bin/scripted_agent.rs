// This binary impersonates a third-party agent CLI, whose interface IS stdout —
// the harness reads what it prints. The disallowed-print lint targets library
// and production paths, not a stand-in whose whole contract is its output.
#![allow(clippy::disallowed_methods)]
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A scripted stand-in for a third-party agent CLI.
//!
//! `ah ask --only-agents` shells out to an agent binary and reads its stdout
//! (`parallel_query::agent_cli_invocation`). Every supported agent has its own
//! argv shape, so this one binary is installed under each agent's name and
//! extracts the prompt from whichever form it was invoked with.
//!
//! It is a compiled executable rather than a shell script on purpose: the
//! existing `spec_writing_from_scratch_e2e` shim is an extensionless bash file,
//! which Windows will not resolve through `PATHEXT`, so the real agent answers
//! instead — the one thing a hermetic test must never allow. A real binary
//! works identically on every platform.
//!
//! Environment:
//!   `AH_SCENARIO_FILE`   the scenario to answer from (required)
//!   `AH_SCENARIO_STATE`  a directory for per-rule turn counters (required)
//!   `AH_SCENARIO_TRACE`  optional: append every prompt seen, for diagnosis

use loop_modes_e2e::prompt_from_agent_argv;
use loop_modes_e2e::scenario::{Scenario, line_after_marker, parse_file_blocks};
use std::io::Read;
use std::path::{Path, PathBuf};

fn bump(state_dir: &Path, id: &str) -> usize {
    let safe: String =
        id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let counter = state_dir.join(format!("{safe}.turn"));
    let previous = std::fs::read_to_string(&counter)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let next = previous + 1;
    let _ = std::fs::write(&counter, next.to_string());
    next
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Provider discovery probes `--version` before it will use an agent.
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("0.0.0-scripted");
        return;
    }

    // The apply step supplies its prompt on stdin; query dispatch nulls stdin.
    let mut stdin_prompt = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_prompt);
    let prompt = if stdin_prompt.trim().is_empty() {
        prompt_from_agent_argv(&args).unwrap_or_default()
    } else {
        stdin_prompt
    };

    let scenario_path =
        PathBuf::from(std::env::var("AH_SCENARIO_FILE").expect("AH_SCENARIO_FILE must be set"));
    let state_dir =
        PathBuf::from(std::env::var("AH_SCENARIO_STATE").expect("AH_SCENARIO_STATE must be set"));
    std::fs::create_dir_all(&state_dir).expect("create scenario state dir");

    if let Ok(trace) = std::env::var("AH_SCENARIO_TRACE") {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(trace) {
            let _ = writeln!(f, "=== prompt ===\n{prompt}\n=== end ===");
        }
    }

    let scenario = Scenario::load(&scenario_path).expect("load scenario");

    let Some(rule) = scenario.match_rule(&prompt) else {
        // Failing loudly beats answering something plausible: an unmatched
        // prompt means the loop changed and the scenario no longer describes
        // it, which is exactly what this test exists to catch.
        eprintln!(
            "scripted agent: no rule in {} matches this prompt:\n{}",
            scenario_path.display(),
            prompt.chars().take(2000).collect::<String>()
        );
        std::process::exit(2);
    };

    let turn = bump(&state_dir, &rule.id);
    let response = rule.resolved_response(turn, &prompt).unwrap_or_else(|e| {
        eprintln!("scripted agent: {e}");
        std::process::exit(2);
    });

    if rule.write_files {
        let blocks = parse_file_blocks(&response).unwrap_or_else(|e| {
            eprintln!(
                "scripted agent: rule `{}` is not a set of file blocks: {e}",
                rule.id
            );
            std::process::exit(2);
        });
        for block in &blocks {
            // Relative paths resolve against the working directory, which is the
            // session's workspace — the same place a real editing agent's tools
            // would resolve them.
            let path = PathBuf::from(&block.path);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, &block.content).unwrap_or_else(|e| {
                eprintln!("scripted agent: cannot write {}: {e}", block.path);
                std::process::exit(2);
            });
        }
        // An editing agent still reports what it did; the loops that read an
        // apply session's transcript get a sentence rather than silence.
        println!(
            "Applied the requested edits to {}.",
            blocks.iter().map(|b| b.path.as_str()).collect::<Vec<_>>().join(", ")
        );
        return;
    }

    if let Some(marker) = &rule.write_to_target_after {
        let Some(target) = line_after_marker(&prompt, marker) else {
            eprintln!("scripted agent: prompt has no target file after {marker:?}");
            std::process::exit(2);
        };
        let path = PathBuf::from(&target);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, response).unwrap_or_else(|e| {
            eprintln!("scripted agent: cannot write {target}: {e}");
            std::process::exit(2);
        });
        return;
    }

    print!("{response}");
}
