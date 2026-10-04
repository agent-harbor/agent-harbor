// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the review-harness end-to-end tests.
//!
//! The crate ships a [`fake-claude-reviewer`](../bin/fake_claude_reviewer.rs)
//! binary that mimics the on-disk behaviour Issue C and Issue G locked in:
//! the reviewer must commit its workspace edits AND write a schema-conformant
//! JSON report whose `fixes_applied[].path` list is a subset of the actual
//! `git diff <base>..HEAD` paths. The tests in
//! [`tests/review_gate_cells.rs`](../tests/review_gate_cells.rs) drive the
//! shim through the three documented outcomes:
//!
//! 1. **success** — edit, commit, write a passing report. `ah review` should
//!    archive the report, merge the temp branch into `ah-review/<run-id>`, and
//!    clean the workspace.
//! 2. **missing-commit** — edit but don't commit, write a report that claims
//!    the change anyway. `validate_workspace_has_commit_for_fixes` should
//!    reject the report and trigger a nudge via the gate.
//! 3. **hallucination** — write a report that claims a path the workspace
//!    diff doesn't touch. `validate_workspace_changed_paths_for_fixes` should
//!    reject the report and trigger a nudge via the gate.
//!
//! The tests pick up the shim path from `CARGO_BIN_EXE_fake-claude-reviewer`
//! and the workspace `ah` binary path from `AH_BIN` or the workspace's
//! `target/debug/ah`.

use std::path::PathBuf;

/// Driving a REAL `ah review` against a mocked LLM provider.
///
/// Shared by every test here that needs a real run rather than only the
/// scripted file-system effects `review_gate_cells.rs` drives directly.
pub mod review_run;

/// Locate the workspace's `ah` binary. Honours `AH_BIN` if set, falls back to
/// `<workspace>/target/debug/ah`.
pub fn ah_binary_path() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_BIN") {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }
    // `tests/e2e-tests/review-harness` → walk up 3 levels to the workspace root.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .nth(3)
        .expect("manifest dir should have at least 3 ancestors");
    // Honor CARGO_TARGET_DIR (relative values resolve against the workspace
    // root) so a relocated build directory is still found.
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        None => workspace_root.join("target"),
    };
    target_dir.join("debug").join("ah")
}

/// Behaviour the shim should adopt for a single invocation. Encoded into the
/// `FAKE_CLAUDE_BEHAVIOR` env var and parsed by the shim's `main`. The strings
/// are kept short and stable so writing a `.env`-style test fixture stays
/// trivial.
pub const BEHAVIOR_ENV: &str = "FAKE_CLAUDE_BEHAVIOR";

/// File the shim should read for the JSON report's `output_file` path. The
/// shim parses `--prompt-file`'s contents and locates the report path the
/// real reviewer harness already encodes there.
pub const REPORT_PATH_HINT_ENV: &str = "FAKE_CLAUDE_REPORT_PATH";

/// Constants identifying the three scripted outcomes.
pub mod behavior {
    /// Edit a file, `git add` + `git commit`, write a passing report whose
    /// `fixes_applied[].path` matches the edited file. End-to-end happy path.
    pub const SUCCESS: &str = "success";
    /// Edit a file but DO NOT commit; write a report that claims the change.
    /// `validate_workspace_has_commit_for_fixes` should reject this.
    pub const MISSING_COMMIT: &str = "missing-commit";
    /// Commit a real edit BUT write a report whose `fixes_applied[].path`
    /// claims a path the workspace diff doesn't touch.
    /// `validate_workspace_changed_paths_for_fixes` should reject this.
    pub const HALLUCINATION: &str = "hallucination";
    /// Exit 0 having written something that is not JSON. The only scripted
    /// outcome the schema gate rejects on EVERY execution shape, including the
    /// in-place single-reviewer run that is `ah review`'s default — where there
    /// is no isolated workspace and no `baseCommit`, so the commit and
    /// hallucination guards do not apply.
    pub const INVALID_REPORT: &str = "invalid-report";
}
