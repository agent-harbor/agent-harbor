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
//! - `FAKE_CLAUDE_BEHAVIOR=success|reviewer-failure|missing-commit|hallucination|invalid-report|commit-fix|commit-fix-detached|conflicting-fix|no-fix`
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
//!
//! The four outcomes below exist for the `ah review` conformance suite
//! (`tests/e2e-tests/review-conformance/`), which fans out to several
//! reviewers in one run and therefore needs each reviewer's work to be
//! distinguishable from its siblings'. They name the reviewer, which the shim
//! recovers from its report path (`ah-review-<reviewer>.json`):
//!
//! - `commit-fix`: create `src/review_fix_<reviewer>.rs`, stage exactly that
//!   file, commit it as `review(<reviewer>): conformance fix`, and report it.
//!   Sibling reviewers touch disjoint paths, so their fixes merge cleanly.
//! - `commit-fix-detached`: the same fix, committed after detaching HEAD from
//!   the task branch the workspace was prepared with, so the reviewer's work
//!   is its HEAD and NOT that branch — what an agent leaves behind after
//!   checking out a commit by id, or abandoning a rebase. The branch still
//!   names the base commit; only collecting the reviewer's HEAD (which both
//!   `ah review` implementations do) brings the fix to the caller. This is
//!   the one way to make a `worktree` run — which needs no copy-on-write
//!   filesystem — fail when collection is missing, because a worktree shares
//!   the caller's refs and an attached commit is "collected" by itself.
//! - `conflicting-fix`: rewrite the fixture's existing `src/lib.rs` with
//!   content naming the reviewer, commit, and report it. Two reviewers doing
//!   this produce a genuine merge conflict.
//! - `no-fix`: report `pass` with no fixes and commit nothing.
//!
//! ## Per-reviewer scripting and observation
//!
//! - `FAKE_CLAUDE_BEHAVIOR_MAP=<reviewer>=<outcome>;...` overrides
//!   `FAKE_CLAUDE_BEHAVIOR` for the reviewers it names. One environment reaches
//!   every reviewer of a run, so this is the only way to script them apart.
//! - `FAKE_CLAUDE_TRACE_DIR=<dir>` makes the shim record what it observed — its
//!   working directory, that checkout's git directories, the HEAD it started
//!   from, the commit it made, and when it started and finished — as
//!   `<dir>/<reviewer>.<pid>.json`. This is how a test learns where the command
//!   under test actually ran a reviewer without reading that command's
//!   internal bookkeeping.
//! - `FAKE_CLAUDE_RENDEZVOUS=<n>` (requires the trace dir) makes the shim wait,
//!   after announcing its own start, until `n` reviewers have started, for at
//!   most `FAKE_CLAUDE_RENDEZVOUS_TIMEOUT_MS` (default 30000). Reviewers that
//!   really run concurrently all pass the rendezvous at once and their
//!   recorded intervals overlap; reviewers that are serialised do not, however
//!   fast the host is.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

const SUCCESS: &str = "success";
const REVIEWER_FAILURE: &str = "reviewer-failure";
const MISSING_COMMIT: &str = "missing-commit";
const HALLUCINATION: &str = "hallucination";
const INVALID_REPORT: &str = "invalid-report";
const COMMIT_FIX: &str = "commit-fix";
const CONFLICTING_FIX: &str = "conflicting-fix";
const NO_FIX: &str = "no-fix";
const COMMIT_FIX_DETACHED: &str = "commit-fix-detached";

/// How long a rendezvous waits for its peers before giving up, by default.
const DEFAULT_RENDEZVOUS_TIMEOUT_MS: u64 = 30_000;

fn main() {
    let args: Vec<String> = env::args().collect();
    // Agent launch preparation probes `claude --version` before the actual
    // non-interactive turn. Behave like the real CLI here so the probe cannot
    // consume a scripted review outcome or mutate the test repository.
    if args.iter().any(|arg| arg == "--version") {
        println!("2.1.152 (Claude Code)");
        return;
    }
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
    let reviewer = reviewer_from_report_path(&report_path);
    let behavior = behavior_for(reviewer.as_deref());

    let cwd = env::current_dir().expect("read cwd");
    let mut trace = Trace::start(reviewer.as_deref(), &behavior, &cwd);
    if let Err(err) = trace.rendezvous() {
        eprintln!("fake-claude-reviewer: {err}");
        std::process::exit(1);
    }

    let result = match behavior.as_str() {
        SUCCESS => run_success(&cwd, &report_path),
        REVIEWER_FAILURE => Err("scripted reviewer failure".to_string()),
        MISSING_COMMIT => run_missing_commit(&cwd, &report_path),
        HALLUCINATION => run_hallucination(&cwd, &report_path),
        INVALID_REPORT => run_invalid_report(&report_path),
        COMMIT_FIX | COMMIT_FIX_DETACHED | CONFLICTING_FIX | NO_FIX => match reviewer.as_deref() {
            Some(reviewer) => run_named_fix(&cwd, &report_path, reviewer, &behavior),
            None => Err(format!(
                "{behavior} needs the reviewer's name, and the report path {} does not \
                 have the ah-review-<reviewer>.json shape it is recovered from",
                report_path.display()
            )),
        },
        other => {
            eprintln!("fake-claude-reviewer: unknown FAKE_CLAUDE_BEHAVIOR={other:?}");
            std::process::exit(2);
        }
    };

    // Recorded on failure too: a reviewer that failed still ran somewhere, and
    // a test asserting where reviewers ran must see every one of them.
    trace.finish(&cwd, result.as_ref().err());

    if let Err(err) = result {
        eprintln!("fake-claude-reviewer: {err}");
        std::process::exit(1);
    }
}

/// The reviewer this invocation is, from its report file's name
/// (`ah-review-<reviewer>.json`), or `None` when the path has another shape.
fn reviewer_from_report_path(report_path: &Path) -> Option<String> {
    let name = report_path.file_name()?.to_str()?;
    let reviewer = name.strip_prefix("ah-review-")?.strip_suffix(".json")?;
    (!reviewer.is_empty()).then(|| reviewer.to_string())
}

/// The scripted outcome for `reviewer`: its `FAKE_CLAUDE_BEHAVIOR_MAP` entry
/// when there is one, `FAKE_CLAUDE_BEHAVIOR` otherwise, `success` by default.
fn behavior_for(reviewer: Option<&str>) -> String {
    let mapped = reviewer.and_then(|reviewer| {
        let map = env::var("FAKE_CLAUDE_BEHAVIOR_MAP").ok()?;
        map.split(';').find_map(|entry| {
            let (name, behavior) = entry.split_once('=')?;
            (name.trim() == reviewer).then(|| behavior.trim().to_string())
        })
    });
    mapped
        .unwrap_or_else(|| env::var("FAKE_CLAUDE_BEHAVIOR").unwrap_or_else(|_| SUCCESS.to_string()))
}

/// Milliseconds since the Unix epoch, the unit every trace timestamp uses so
/// that traces written by different processes compare directly.
fn unix_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// `git rev-parse <args>` in `cwd`, trimmed, or `None` when git refuses.
fn git_rev_parse(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .arg("rev-parse")
        .args(args)
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// What this invocation observed, written to `FAKE_CLAUDE_TRACE_DIR` when it
/// is set and a no-op otherwise.
struct Trace {
    dir: Option<PathBuf>,
    record: serde_json::Value,
}

impl Trace {
    /// Announce this reviewer's start and capture the checkout it starts in.
    ///
    /// The `.started` marker is written first and on its own, because it is
    /// what a rendezvous counts: it must exist before this process waits.
    fn start(reviewer: Option<&str>, behavior: &str, cwd: &Path) -> Self {
        let dir = env::var_os("FAKE_CLAUDE_TRACE_DIR").map(PathBuf::from);
        let reviewer = reviewer.unwrap_or("unknown");
        let started = unix_millis();
        let record = serde_json::json!({
            "reviewer": reviewer,
            "behavior": behavior,
            "pid": std::process::id(),
            "cwd": cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf()),
            "git_toplevel": git_rev_parse(cwd, &["--show-toplevel"]),
            "git_common_dir": git_rev_parse(cwd, &["--path-format=absolute", "--git-common-dir"]),
            "head_at_start": git_rev_parse(cwd, &["HEAD"]),
            "head_ref_at_start": git_rev_parse(cwd, &["--symbolic-full-name", "HEAD"])
                .filter(|name| name != "HEAD"),
            "started_unix_ms": started,
        });
        if let Some(dir) = dir.as_deref() {
            let _ = std::fs::create_dir_all(dir);
            let marker = dir.join(format!("{reviewer}.{}.started", std::process::id()));
            let _ = std::fs::write(marker, started.to_string());
        }
        Self { dir, record }
    }

    /// Wait for `FAKE_CLAUDE_RENDEZVOUS` reviewers to have started.
    ///
    /// Giving up is not an error: a serialised run can never reach the
    /// rendezvous, and the point is for the *recorded intervals* to say so,
    /// not for the reviewer to fail for a reason the run did not cause.
    fn rendezvous(&mut self) -> Result<(), String> {
        let Some(wanted) = env::var("FAKE_CLAUDE_RENDEZVOUS").ok() else {
            return Ok(());
        };
        let wanted: usize = wanted
            .trim()
            .parse()
            .map_err(|_| format!("FAKE_CLAUDE_RENDEZVOUS={wanted:?} is not a count"))?;
        let Some(dir) = self.dir.clone() else {
            return Err("FAKE_CLAUDE_RENDEZVOUS needs FAKE_CLAUDE_TRACE_DIR".to_string());
        };
        let timeout_ms = env::var("FAKE_CLAUDE_RENDEZVOUS_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_RENDEZVOUS_TIMEOUT_MS);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let started = || {
            std::fs::read_dir(&dir)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry.path().extension().is_some_and(|ext| ext == "started")
                        })
                        .count()
                })
                .unwrap_or(0)
        };
        let met = loop {
            if started() >= wanted {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        self.record["rendezvous_met"] = serde_json::Value::Bool(met);
        Ok(())
    }

    /// Record how this invocation ended and write the trace.
    fn finish(&mut self, cwd: &Path, error: Option<&String>) {
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        self.record["head_at_finish"] = serde_json::json!(git_rev_parse(cwd, &["HEAD"]));
        // The branch HEAD is attached to, or null when it is detached.
        self.record["head_ref_at_finish"] = serde_json::json!(
            git_rev_parse(cwd, &["--symbolic-full-name", "HEAD"]).filter(|name| name != "HEAD")
        );
        self.record["finished_unix_ms"] = serde_json::json!(unix_millis());
        self.record["error"] = serde_json::json!(error);
        let reviewer = self.record["reviewer"].as_str().unwrap_or("unknown").to_string();
        let path = dir.join(format!("{reviewer}.{}.json", std::process::id()));
        let encoded = serde_json::to_string_pretty(&self.record).unwrap_or_default();
        // Written through a rename so a reader polling the directory never
        // parses half a document.
        let partial = path.with_extension("json.partial");
        if std::fs::write(&partial, encoded).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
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
    // and includes it verbatim in the prompt body: relative to the reviewer's
    // workspace on the prepared-workspace path, absolute on the in-place path.
    let is_delimiter = |c: char| c.is_whitespace() || c == '`';
    let under_target = prompt.lines().find_map(|line| {
        let needle = "target/ah-review/";
        let idx = line.find(needle)?;
        // The path is the whole delimited token the needle sits in, so an
        // absolute path keeps its prefix. This used to re-attach only a single
        // leading `/`, which turned `/tmp/x/target/ah-review/...` into
        // `/target/ah-review/...` and is why in-place runs had to pin the
        // path with FAKE_CLAUDE_REPORT_PATH.
        let start = line[..idx].rfind(is_delimiter).map(|pos| pos + 1).unwrap_or(0);
        let tail = &line[start..];
        let end = tail.find(is_delimiter).unwrap_or(tail.len());
        Some(PathBuf::from(&tail[..end]))
    });
    // An in-place run given `--output-dir` elsewhere names an absolute report
    // path with no `target/ah-review/` in it; the report's own file name is
    // the only fixed part of it then.
    under_target.or_else(|| {
        prompt
            .split(is_delimiter)
            .map(|token| token.trim_end_matches(['.', ',', ';', ':', ')']))
            .find(|token| {
                Path::new(token).is_absolute()
                    && Path::new(token).file_name().and_then(|name| name.to_str()).is_some_and(
                        |name| name.starts_with("ah-review-") && name.ends_with(".json"),
                    )
            })
            .map(PathBuf::from)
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

/// `commit-fix`, `conflicting-fix` and `no-fix`: the outcomes that name the
/// reviewer, so sibling reviewers in one run leave distinguishable work.
///
/// Only the edited path is staged — never `git add .` — because a prepared
/// reviewer workspace also holds the run's own `target/ah-review/` prompts and
/// report, and committing those would make every pair of reviewers conflict
/// over files no reviewer wrote.
fn run_named_fix(
    cwd: &Path,
    report_path: &Path,
    reviewer: &str,
    behavior: &str,
) -> Result<(), String> {
    let (relative, content) = match behavior {
        COMMIT_FIX | COMMIT_FIX_DETACHED => (
            format!("src/review_fix_{}.rs", reviewer.replace('-', "_")),
            format!("// Conformance fix committed by the {reviewer} reviewer.\n"),
        ),
        CONFLICTING_FIX => (
            "src/lib.rs".to_string(),
            format!("// src/lib.rs as rewritten by the {reviewer} reviewer.\n"),
        ),
        _ => return write_report(report_path, "pass", &[]),
    };
    if behavior == COMMIT_FIX_DETACHED {
        git_detach_head(cwd)?;
    }
    write_file_with_parent(&cwd.join(&relative), &content)?;
    git_add_path_and_commit(
        cwd,
        &relative,
        &format!("review({reviewer}): conformance fix"),
    )?;
    write_report(
        report_path,
        "pass",
        &[(relative.as_str(), "Scripted conformance fix")],
    )
}

/// Detach HEAD at the commit it names, leaving the branch it was on behind.
fn git_detach_head(cwd: &Path) -> Result<(), String> {
    let detach = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["checkout", "-q", "--detach"])
        .status()
        .map_err(|e| format!("git checkout --detach: {e}"))?;
    if !detach.success() {
        return Err(format!("git checkout --detach exited {detach}"));
    }
    Ok(())
}

fn git_add_path_and_commit(cwd: &Path, relative: &str, message: &str) -> Result<(), String> {
    let add = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["add", "--", relative])
        .status()
        .map_err(|e| format!("git add {relative}: {e}"))?;
    if !add.success() {
        return Err(format!("git add {relative} exited {add}"));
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
