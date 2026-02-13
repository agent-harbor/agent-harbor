// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for DS-139: QA script auth environment variable propagation.
//!
//! The `start_dashboard()` function in `scripts/qa-dashboard-live.sh` must forward
//! all required authentication and environment variables to the tmux session it
//! creates. Without these, agents launched inside the QA session have no API
//! credentials and fail with login prompts (Codex: "Sign in with ChatGPT") or
//! auth errors (Claude: expired token).
//!
//! **Root cause (BUG-001)**: The original implementation forwarded only `AH_HOME`,
//! `TMUX_TEST_SESSION`, `TMUX_TEST_SOCKET`, `AH_SOCKET_DIR`. This caused
//! progressive failure: new agent instances failed immediately (no credentials),
//! and the QA agent exhausted its context window retrying auth timeouts (~2 hours).
//!
//! These tests parse the QA script source to verify that the required env vars
//! are listed in the forwarding logic. This is a structural test — it catches
//! regressions where someone removes or renames a variable from the forwarding list.

mod common;

use std::io::Write;

/// Path to the QA script relative to the workspace root.
const QA_SCRIPT_RELATIVE: &str = "scripts/qa-dashboard-live.sh";

/// Read the QA script source, searching upward from the test binary's location
/// to find the workspace root (identified by `Cargo.toml` at the root).
fn read_qa_script() -> String {
    // Start from CARGO_MANIFEST_DIR (crates/ah-tui/) and go up to workspace root.
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .find(|p| {
            let cargo_toml = p.join("Cargo.toml");
            if !cargo_toml.exists() {
                return false;
            }

            // Avoid matching the crate root (crates/ah-tui) which also has a
            // Cargo.toml and a scripts/ directory. We want the workspace root.
            let is_workspace_root = std::fs::read_to_string(&cargo_toml)
                .map(|content| content.contains("[workspace]"))
                .unwrap_or(false);

            is_workspace_root && p.join(QA_SCRIPT_RELATIVE).exists()
        })
        .expect("could not find workspace root with scripts/qa-dashboard-live.sh");

    let script_path = workspace_root.join(QA_SCRIPT_RELATIVE);
    std::fs::read_to_string(&script_path).unwrap_or_else(|e| {
        panic!(
            "Failed to read QA script at {}: {}",
            script_path.display(),
            e
        )
    })
}

/// DS-139: The `forward_vars` array in `start_dashboard()` must include
/// the critical auth variables that agents need to authenticate.
#[test]
fn qa_script_forwards_critical_auth_vars() {
    let log_path = "/tmp/ah-test-qa-env-auth-vars.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let source = read_qa_script();

    // Extract the forward_vars block from the script. It spans from
    // "local forward_vars=(" to the closing ")".
    let vars_start = source
        .find("local forward_vars=(")
        .expect("forward_vars array not found in QA script — was start_dashboard() refactored?");
    let vars_section = &source[vars_start..];
    let vars_end = vars_section.find(')').expect("closing paren for forward_vars not found");
    let vars_block = &vars_section[..vars_end];

    writeln!(log, "forward_vars block:\n{}", vars_block).unwrap();

    // These variables MUST be in the forwarding list. If any is missing,
    // agents inside the QA tmux session will fail to authenticate.
    let required_vars = ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "SSH_AUTH_SOCK"];

    for var in &required_vars {
        assert!(
            vars_block.contains(var),
            "Required variable '{}' missing from forward_vars in start_dashboard(). \
             Without it, agents in the QA tmux session cannot authenticate. \
             See DS-139 / BUG-001.",
            var
        );
        writeln!(log, "  FOUND: {}", var).unwrap();
    }

    writeln!(log, "PASS: all critical auth vars present in forward_vars").unwrap();
}

/// Regression test: the QA script must not abort under `set -euo pipefail` when
/// task launches fail to create any agent tmux windows.
///
/// This matters because the QA campaign is meant to produce a complete summary
/// (PASS/FAIL/SKIP) across sections even when agent launch is broken due to
/// missing credentials or other environment issues.
#[test]
fn qa_script_does_not_exit_on_missing_agent_windows() {
    use std::io::Write;

    let (mut log, log_path) = common::create_test_log("qa_script_missing_agent_windows");
    writeln!(
        log,
        "=== qa_script_does_not_exit_on_missing_agent_windows ==="
    )
    .unwrap();

    let source = read_qa_script();

    // Patterns we rely on for robustness: these `grep` pipelines can return exit=1
    // when no matches exist. Under `set -euo pipefail`, that can abort the entire
    // QA run unless the pipeline is guarded with `|| true` when used in command
    // substitutions.
    let brittle_markers = [
        "list_agent_windows | head -1 | cut -d: -f1 || true",
        "grep \"paste-test\" | head -1 | cut -d: -f1",
        "grep -F \"F1\" || true",
    ];

    for marker in &brittle_markers {
        if !source.contains(marker) {
            panic!(
                "Expected QA script to contain marker '{marker}', but it was not found. \
                 If the script was refactored, update this structural test. \
                 Log: {}",
                common::format_log_hint(&log_path, &mut log)
            );
        }
    }

    // Ensure every window-index extraction pipeline that uses grep is guarded.
    let mut unguarded: Vec<(usize, String)> = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if line.contains("grep \"paste-test\" | head -1 | cut -d: -f1") && !line.contains("|| true")
        {
            unguarded.push((line_no, line.to_string()));
        }

        // grep can return exit=1 when the binding isn't installed yet.
        // This is used inside a command substitution, so it must be guarded.
        if line.contains("grep -F \"F1\"") && line.contains("$(") && !line.contains("|| true") {
            unguarded.push((line_no, line.to_string()));
        }
    }

    if !unguarded.is_empty() {
        writeln!(
            log,
            "Unguarded grep pipelines (will abort under set -euo pipefail):"
        )
        .unwrap();
        for (line_no, line) in &unguarded {
            writeln!(log, "  L{line_no}: {line}").unwrap();
        }
        panic!(
            "Found unguarded grep pipelines in QA script. Log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    writeln!(log, "PASS").unwrap();
}

/// DS-139: The `start_dashboard()` function must forward `HOME` from the real
/// user (via `getent passwd`), not from any sandboxed agent environment.
/// Agents need `$HOME` to find auth files like `~/.codex/auth.json`.
#[test]
fn qa_script_forwards_real_home() {
    let log_path = "/tmp/ah-test-qa-env-home.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let source = read_qa_script();

    // The script must use `getent passwd` to resolve the real home directory,
    // rather than just forwarding `$HOME` (which might be sandboxed).
    assert!(
        source.contains("getent passwd"),
        "start_dashboard() must resolve real HOME via `getent passwd`. \
         Without this, agents may use a sandboxed HOME that lacks auth files. \
         See DS-139 / BUG-001."
    );
    writeln!(log, "FOUND: getent passwd for real HOME resolution").unwrap();

    // Verify the resolved home is actually added to dashboard_env.
    assert!(
        source.contains("dashboard_env+=\"HOME="),
        "start_dashboard() must add HOME to dashboard_env. \
         The resolved real_home must be forwarded to the tmux session."
    );
    writeln!(log, "FOUND: HOME added to dashboard_env").unwrap();

    writeln!(log, "PASS: real HOME forwarded correctly").unwrap();
}

/// DS-139: The `start_dashboard()` function must forward all `AH_*`, `CLAUDE_*`,
/// and `CODEX_*` prefixed environment variables. These carry agent-specific
/// configuration that may be needed inside the QA session.
#[test]
fn qa_script_forwards_prefixed_vars() {
    let log_path = "/tmp/ah-test-qa-env-prefixed.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let source = read_qa_script();

    // The script must iterate over env vars and forward those matching the
    // AH_*, CLAUDE_*, CODEX_* patterns.
    let required_patterns = ["AH_*", "CLAUDE_*", "CODEX_*"];

    for pattern in &required_patterns {
        assert!(
            source.contains(pattern),
            "start_dashboard() must forward env vars matching '{}'. \
             These carry agent-specific configuration. See DS-139.",
            pattern
        );
        writeln!(log, "  FOUND pattern: {}", pattern).unwrap();
    }

    writeln!(log, "PASS: prefixed env var forwarding present").unwrap();
}

/// DS-139: Verify the forwarding list includes optional but important
/// variables for multi-provider setups (Azure, GitHub tokens).
#[test]
fn qa_script_forwards_optional_provider_vars() {
    let log_path = "/tmp/ah-test-qa-env-optional.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let source = read_qa_script();

    let vars_start = source.find("local forward_vars=(").expect("forward_vars not found");
    let vars_section = &source[vars_start..];
    let vars_end = vars_section.find(')').expect("closing paren not found");
    let vars_block = &vars_section[..vars_end];

    // These are optional but should be forwarded when present.
    let optional_vars = [
        "AZURE_OPENAI_API_KEY",
        "AZURE_OPENAI_ENDPOINT",
        "GH_TOKEN",
        "GITHUB_TOKEN",
    ];

    for var in &optional_vars {
        assert!(
            vars_block.contains(var),
            "Optional variable '{}' missing from forward_vars. \
             While not critical for basic QA, it should be forwarded for \
             multi-provider test coverage.",
            var
        );
        writeln!(log, "  FOUND: {}", var).unwrap();
    }

    writeln!(log, "PASS: optional provider vars present in forward_vars").unwrap();
}
