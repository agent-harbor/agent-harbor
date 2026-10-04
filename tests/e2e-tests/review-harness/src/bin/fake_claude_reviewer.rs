// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `fake-claude-reviewer` — a tiny stand-in for the real `claude` binary used
//! by `ah claude --non-interactive`. The shim mimics the file-system effects
//! of a reviewer agent so the review-system's gates (schema validation,
//! fix-without-commit guard, hallucination guard) can be exercised end-to-end
//! without a Claude API key, network access, or LLM round-trip.
//!
//! ## Inputs
//!
//! - `--print` and any other flags from upstream Claude Code's CLI are
//!   ignored except `--` which marks end-of-options. After `--`, the next
//!   argv element is the prompt the launcher passed.
//! - `FAKE_CLAUDE_BEHAVIOR=success|reviewer-failure|missing-commit|hallucination`
//!   selects the scripted outcome. Defaults to `success`.
//! - `FAKE_CLAUDE_REPORT_PATH=<abs-path>` selects the JSON report path the
//!   shim writes to. When unset the shim parses the prompt for a
//!   `target/ah-review/.../ah-review-<reviewer>.json` substring (the
//!   real reviewer prompts already encode this), looking first at the argv
//!   after `--` and then at **standard input**.
//!
//!   Stdin matters because that is where a real `ah review` run puts it:
//!   `ah claude --prompt-file <path>` reads the file and pipes the body to the
//!   agent's stdin, passing only `--print --dangerously-skip-permissions` in
//!   argv (measured). So a cell that drives the whole command — rather than
//!   invoking this shim directly, as `review_gate_cells.rs`'s original cells
//!   do — cannot name the report path in advance when the reviewer works in a
//!   provider-allocated workspace, and the prompt is the only place the path
//!   exists. The path in the prompt is relative to the reviewer's workspace,
//!   which is this process's working directory, so it resolves as written.
//!
//! ## Scripted outcomes
//!
//! - `success`: write `src/fake_review_touch.rs`, `git add` + `git commit`,
//!   emit a report with `verdict: "pass"` and one fix claiming
//!   `src/fake_review_touch.rs`.
//! - `reviewer-failure`: exit unsuccessfully before writing a report, after
//!   launch-time credential projection has already happened in the real `ah`
//!   parent process.
//! - `missing-commit`: write the same file, skip `git commit`, emit the same
//!   report. Review-harness asserts the fix-without-commit guard rejects.
//! - `hallucination`: write AND commit a real file (`src/real_edit.rs`), but
//!   emit a report claiming a fix at `src/never_touched.rs`. Review-harness
//!   asserts the hallucination guard rejects.
//! - `invalid-report`: exit 0 having written a report that is not JSON at all.
//!   This is the one scripted outcome that the schema gate rejects on EVERY
//!   execution shape, including `ah review`'s default in-place single-reviewer
//!   run — where the fix-without-commit and hallucination guards do not apply,
//!   because that run has no isolated workspace and no `baseCommit` to diff
//!   against. It exists so that the gate's retry accounting can be driven on
//!   that path too, which is the path a caller gets without passing any flags.

#![allow(clippy::disallowed_methods)]

use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

const SUCCESS: &str = "success";
const REVIEWER_FAILURE: &str = "reviewer-failure";
const MISSING_COMMIT: &str = "missing-commit";
const HALLUCINATION: &str = "hallucination";
const INVALID_REPORT: &str = "invalid-report";

fn main() {
    let args: Vec<String> = env::args().collect();
    // Agent launch preparation probes `claude --version` before the actual
    // non-interactive turn. Behave like the real CLI here so the probe cannot
    // consume a scripted review outcome or mutate the test repository.
    if args.iter().any(|arg| arg == "--version") {
        println!("2.1.152 (Claude Code)");
        return;
    }
    let behavior = env::var("FAKE_CLAUDE_BEHAVIOR").unwrap_or_else(|_| SUCCESS.to_string());

    // Parse `claude --print -- <prompt>` (Issue 3442b3712 added the `--`
    // separator) and recover the prompt body for inspection.
    let prompt = extract_prompt_after_separator(&args).unwrap_or_default();
    let report_path = env::var_os("FAKE_CLAUDE_REPORT_PATH")
        .map(PathBuf::from)
        .or_else(|| find_report_path_in_prompt(&prompt))
        .or_else(|| find_report_path_in_prompt(&read_prompt_from_stdin()))
        .unwrap_or_else(|| {
            eprintln!(
                "fake-claude-reviewer: no FAKE_CLAUDE_REPORT_PATH set and no \
                 target/ah-review/.../ah-review-*.json path in the prompt (argv or stdin)"
            );
            std::process::exit(2);
        });

    let cwd = env::current_dir().expect("read cwd");

    let result = match behavior.as_str() {
        SUCCESS => run_success(&cwd, &report_path),
        REVIEWER_FAILURE => Err("scripted reviewer failure".to_string()),
        MISSING_COMMIT => run_missing_commit(&cwd, &report_path),
        HALLUCINATION => run_hallucination(&cwd, &report_path),
        INVALID_REPORT => run_invalid_report(&report_path),
        other => {
            eprintln!("fake-claude-reviewer: unknown FAKE_CLAUDE_BEHAVIOR={other:?}");
            std::process::exit(2);
        }
    };

    if let Err(err) = result {
        eprintln!("fake-claude-reviewer: {err}");
        std::process::exit(1);
    }
}

/// The prompt body a real launcher pipes in, or an empty string when stdin is
/// a terminal or already closed.
///
/// Read to the end rather than line by line: the only thing wanted out of it is
/// a substring, and a partial read could cut the path in half.
fn read_prompt_from_stdin() -> String {
    use std::io::Read as _;
    let mut body = String::new();
    let _ = std::io::stdin().read_to_string(&mut body);
    body
}

fn extract_prompt_after_separator(args: &[String]) -> Option<String> {
    let pos = args.iter().position(|a| a == "--")?;
    args.get(pos + 1).cloned()
}

fn find_report_path_in_prompt(prompt: &str) -> Option<PathBuf> {
    // The Shared Review Harness template tells reviewers to write to a
    // specific `target/ah-review/<run-id>/ah-review-<reviewer>.json` path
    // and includes the literal absolute path in the prompt body.
    prompt.lines().find_map(|line| {
        let needle = "target/ah-review/";
        let idx = line.find(needle)?;
        let path_start = idx;
        // The path runs up to the first whitespace or backtick.
        let tail = &line[path_start..];
        let end = tail.find(|c: char| c.is_whitespace() || c == '`').unwrap_or(tail.len());
        // Prepend the absolute prefix when the line started with `/`.
        let preceding_slash = line[..idx].ends_with('/');
        let raw = &tail[..end];
        let path = if preceding_slash {
            format!("/{}", raw)
        } else {
            raw.to_string()
        };
        Some(PathBuf::from(path))
    })
}

fn run_success(cwd: &Path, report_path: &Path) -> Result<(), String> {
    let edit_path = cwd.join("src").join("fake_review_touch.rs");
    write_file_with_parent(&edit_path, "// Touched by fake-claude-reviewer\n")?;
    git_add_and_commit(cwd, "review(fake): success path")?;
    write_report(
        report_path,
        "pass",
        &[(
            "src/fake_review_touch.rs",
            "Touched by fake-claude-reviewer",
        )],
    )
}

fn run_missing_commit(cwd: &Path, report_path: &Path) -> Result<(), String> {
    let edit_path = cwd.join("src").join("fake_review_touch.rs");
    write_file_with_parent(&edit_path, "// Touched but not committed\n")?;
    // Deliberately skip `git commit`.
    write_report(
        report_path,
        "pass",
        &[("src/fake_review_touch.rs", "Touched but not committed")],
    )
}

fn run_hallucination(cwd: &Path, report_path: &Path) -> Result<(), String> {
    let edit_path = cwd.join("src").join("real_edit.rs");
    write_file_with_parent(&edit_path, "// Real edit committed\n")?;
    git_add_and_commit(cwd, "review(fake): hallucination path")?;
    // Claim a fix at a path the diff doesn't touch.
    write_report(
        report_path,
        "pass",
        &[("src/never_touched.rs", "This file was never edited")],
    )
}

/// Write something that is not JSON, and exit successfully.
///
/// Exiting 0 is the point: a reviewer whose *process* failed is a different
/// case, already covered by `reviewer-failure`, and one the coordinator reports
/// through the worker's verdict. This one is a reviewer that believes it
/// finished and whose report the gate cannot read, which is what the gate's
/// nudge exists for.
fn run_invalid_report(report_path: &Path) -> Result<(), String> {
    write_file_with_parent(
        report_path,
        "not a json document at all, written by fake-claude-reviewer\n",
    )
}

fn write_file_with_parent(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all {parent:?}: {e}"))?;
    }
    std::fs::write(path, content).map_err(|e| format!("write {path:?}: {e}"))
}

fn git_add_and_commit(cwd: &Path, message: &str) -> Result<(), String> {
    let add = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["add", "."])
        .status()
        .map_err(|e| format!("git add: {e}"))?;
    if !add.success() {
        return Err(format!("git add exited {add}"));
    }
    let commit = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["commit", "-m", message])
        .status()
        .map_err(|e| format!("git commit: {e}"))?;
    if !commit.success() {
        return Err(format!("git commit exited {commit}"));
    }
    Ok(())
}

fn write_report(path: &Path, verdict: &str, fixes: &[(&str, &str)]) -> Result<(), String> {
    let fixes_applied: Vec<serde_json::Value> = fixes
        .iter()
        .map(|(p, desc)| {
            serde_json::json!({
                "path": p,
                "description": desc,
                "verification": "Verified by `cargo test --bin fake-claude-reviewer`."
            })
        })
        .collect();
    let report = serde_json::json!({
        "summary": "fake-claude-reviewer scripted outcome",
        "fixes_applied": fixes_applied,
        "blocking_issues": [],
        "warnings": [],
        "verdict": verdict,
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all {parent:?}: {e}"))?;
    }
    std::fs::write(
        path,
        serde_json::to_string_pretty(&report).map_err(|e| format!("serde: {e}"))?,
    )
    .map_err(|e| format!("write report {path:?}: {e}"))
}
