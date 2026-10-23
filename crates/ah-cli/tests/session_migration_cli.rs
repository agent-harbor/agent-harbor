// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Trap tests for agent-to-agent session migration
//! (`specs/Native-Session-Migration.md`, plan
//! `milestones/Native-Session-Migration.milestones.org`).
//!
//! Each `test_tN_*` reproduces trap TN from the spec's "Observed traps" table
//! against the real `ah` binary and asserts the behavior the matching
//! requirement (R1–R5) demands. They were written in M0, before the fix, so
//! each one fails on the pre-M1 code for the reason its trap documents, and
//! turns green when the milestone that implements its requirement lands:
//!
//! | Test                 | Trap | Requirement | Turns green in |
//! | -------------------- | ---- | ----------- | -------------- |
//! | `test_t1_*`          | T1   | R1, R2      | M1             |
//! | `test_t2_*`          | T2   | R1          | M1             |
//! | `test_t3_*`          | T3   | R1          | M1             |
//! | `test_t7_*`          | T7   | R1          | M1             |
//! | `test_t4_*`          | T4   | R3          | M2             |
//! | `test_t5_*`          | T5   | R4          | M2             |
//! | `test_t6_*`          | T6   | R5          | M3             |
//! | `test_t10_*`         | T10  | R5          | M3             |
//! | `test_t8_*`          | T8   | R7          | M4             |
//! | `test_t9_*`          | T9   | R6          | M4             |
//!
//! The `test_migrate_*` and `test_r5_*` tests (M3) cover the rest of R5:
//! `--dry-run` writes nothing, an ID taken anywhere in the store is refused
//! and `--session-id` escapes it, `--target-version` and a missing or failing
//! `claude`, the resume command's shell quoting, a symlinked `--cwd`, the
//! JSON result, and the help texts.
//!
//! M5 runs the real `claude`. `e2e_migrated_agy_session_resumes_in_real_claude`
//! migrates the fixture into a temporary `CLAUDE_CONFIG_DIR` and resumes it
//! with `claude -p --resume <id> --fork-session --no-session-persistence
//! <probe>` against the repository's scenario mock LLM (`llm-api-proxy
//! test-server` with `tests/scenarios/session/migrated_session_resume_probe.yaml`),
//! asserting on the request the mock logs; its negative control is a file
//! whose stem differs from its `sessionId`. The `test_r5_verify_*` tests cover
//! `--verify` (R5): success and a dry run with the real `claude`, a real
//! `claude` fed a truncated copy, and a stand-in that does not find the
//! session. The real-`claude` tests skip visibly (printed and recorded with
//! `ci-skip-tracker`) when no `claude` is on `PATH`;
//! `AH_TEST_REQUIRE_REAL_CLAUDE=1` turns that skip into a failure.
//!
//! The `test_r6_*` and `test_r7_*` tests (M4) cover the rest of R6 and R7: a
//! held presence lock warns while a stale one does not, `steps.status` beats
//! a stale transcript and the transcript is the fallback without a database,
//! `--rearm-prompt-file` (not written on `--dry-run`), the shell-quoted
//! multi-line prompt in the resume command, no prompt in the session file
//! and no `scheduled_tasks.json`, and no prompt when nothing is live.
//!
//! The `test_r1_*` and `test_r2_*` tests (M1) cover the parts of R1 and R2
//! that no trap exercises: bare-ID search and its errors, `--agy-data-dir`,
//! the `--app_data_dir` of a running `agy`, `--require-full` on `inspect` and
//! `list`, the CLI-root-only layout `agy` writes by default, the OpenCode
//! sniffing exemption, and the counted-once parse-failure summary.
//!
//! The `test_r3_*`, `test_r4_*` and `test_r8_*` tests (M2) cover the
//! identity and fidelity rules beyond T4/T5: `--session-id` and `--cwd`
//! precedence, the path rule without a database, a reported fresh UUID for a
//! non-UUID source, a missing `--cwd`, a percent-encoded workspace URI, and
//! the R8 fields in text and JSON. `test_r2_refusal_hint_honors_agy_data_dir`
//! covers the M1-review leftover: the hint of a refused input searches
//! `--agy-data-dir` too.
//!
//! `test_agy_fixture_matches_documented_layout` checks
//! the fixture itself and passes from M0 on: it is the guard that the trap
//! tests fail because of the code under test, not because of a broken fixture.
//!
//! Fixtures are synthetic (`common/agy_fixture.rs`). Every `ah` invocation
//! runs with `HOME` and `CLAUDE_CONFIG_DIR` pointing into a temp dir, and from
//! an unrelated temp working directory, so no test reads or writes the real
//! `~/.gemini` or `~/.claude`.
//!
//! Mock justification: the only stand-in is a `claude` shell script placed
//! first on `PATH` that prints a fixed version. It exists so that version
//! stamping (R5, T10) has a deterministic installed version to stamp and so
//! that no test ever runs the real `claude` binary (which would read the
//! operator's account state and could call the Anthropic API). Version
//! stamping reads only `claude --version`, so the stand-in exercises the
//! whole code path under test. `test_r5_missing_or_failing_claude_names_target_version`
//! also uses a variant that exits non-zero, and a `PATH` with no `claude` at
//! all, for the error paths. `test_r5_verify_fails_when_claude_does_not_find_the_session`
//! uses a stand-in that answers `--version` and then prints Claude Code's
//! "No conversation found" and exits 1, so the failure path of `--verify`
//! runs on hosts without `claude`. `test_r5_verify_with_real_claude_fails_on_a_truncated_session`
//! puts a wrapper first on `PATH` that deletes the first line of the
//! verification's session copy and then execs the real `claude`: the judged
//! behavior is the real binary's. The real `claude` runs only with a
//! temporary `HOME` and `CLAUDE_CONFIG_DIR`, a cleared environment, a dummy
//! API key, its model endpoint on a loopback mock (the scenario mock LLM in
//! the E2E test, ah's own loopback endpoint under `--verify`) and every proxy
//! variable at a blocking proxy that refuses any other destination, so it
//! never reads `~/.claude` or credentials and never reaches the Anthropic
//! API. Hosts whose administrator-managed Claude Code settings could route
//! it elsewhere skip these tests visibly.
//! `test_r1_running_agy_app_data_dir_names_a_root` also starts a `/bin/sh`
//! process whose `argv[0]` is `agy` and whose arguments carry
//! `--app_data_dir`: launching the real `agy` needs a signed-in account, and
//! what R1 reads from a running `agy` is only its argument vector.
//! `test_t9_live_agy_source_warns_fork` uses the same kind of stand-in with
//! `--conversation <id>` in its arguments, for the same reason: R6's process
//! check reads only the caller's processes' argument vectors, so the stand-in
//! exercises it completely (and it is never signalled by `ah`; the test
//! asserts it is still running). `test_r7_resume_command_carries_the_quoted_rearm_prompt`
//! runs the printed resume command with a stub `claude` that records its
//! arguments, so the shell quoting is checked end to end without the real
//! binary. The presence-lock test holds a real `flock` on a real lock file:
//! no mock.
//!
//! The suite is Unix-only: the fixture's `antigravity-cli/brain/<id>` symlink
//! and the stand-in `claude` script need Unix symlinks and shebang scripts.

#![cfg(unix)]

#[path = "common/agy_fixture.rs"]
mod agy_fixture;
#[path = "common/cursor_fixture.rs"]
mod cursor_fixture;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agy_fixture::{
    AgyConversation, AgyConversationSpec, AgyHome, AgyLayout, file_uri, step_status,
};
use failure_log::FailureLog;
use serde_json::Value;

const SUITE: &str = "session-migration-cli";

/// The version the stand-in `claude` reports.
const FAKE_CLAUDE_VERSION: &str = "2.1.999";

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("ah").to_path_buf()
}

/// An isolated environment: synthetic home, Claude config dir, an unrelated
/// working directory and a `PATH` whose first entry holds the stand-in
/// `claude`.
struct MigrationEnv {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    agy: AgyHome,
    claude_config_dir: PathBuf,
    unrelated_cwd: PathBuf,
    fake_bin: PathBuf,
}

impl MigrationEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("create temp dir");
        let agy = AgyHome::create(tmp.path()).expect("create synthetic agy home");
        let root = agy.home.parent().expect("home has a parent").to_path_buf();
        let claude_config_dir = root.join("claude-config");
        let unrelated_cwd = root.join("unrelated-cwd");
        let fake_bin = root.join("fake-bin");
        for dir in [&claude_config_dir, &unrelated_cwd, &fake_bin] {
            std::fs::create_dir_all(dir).expect("create env dir");
        }
        let claude = fake_bin.join("claude");
        std::fs::write(
            &claude,
            format!("#!/bin/sh\necho '{FAKE_CLAUDE_VERSION} (Claude Code)'\n"),
        )
        .expect("write stand-in claude");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
                .expect("make stand-in claude executable");
        }
        Self {
            _tmp: tmp,
            root,
            agy,
            claude_config_dir,
            unrelated_cwd,
            fake_bin,
        }
    }

    fn conversation(&self, spec: AgyConversationSpec) -> AgyConversation {
        self.agy.add_conversation(spec).expect("build synthetic agy conversation")
    }

    /// A fresh, existing output directory.
    fn out_dir(&self, name: &str) -> PathBuf {
        let dir = self.root.join("out").join(name);
        std::fs::create_dir_all(&dir).expect("create output dir");
        dir
    }

    /// Run `ah <args>` in the isolated environment and log its output.
    fn ah(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.fake_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        self.ah_with_path(log, label, args, &path)
    }

    /// [`Self::ah`] with an explicit `PATH`, for the cases where the
    /// stand-in `claude` must be absent or replaced.
    fn ah_with_path(&self, log: &mut FailureLog, label: &str, args: &[&str], path: &str) -> Output {
        let mut command = Command::new(ah_bin());
        command
            .args(args)
            .current_dir(&self.unrelated_cwd)
            .env("HOME", &self.agy.home)
            .env("CLAUDE_CONFIG_DIR", &self.claude_config_dir)
            .env("PATH", path)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            // `GEMINI_DIR` would point AntiGravity data-root discovery at the
            // operator's real Gemini home.
            .env_remove("GEMINI_DIR")
            // Only the `claude` on `PATH` is consulted for the installed
            // version; keep an operator's launcher override out regardless.
            .env_remove("AH_CLAUDE_BINARY");
        // Bounded: `--verify` runs the real `claude`, which ah itself stops
        // after `CLAUDE_VERIFY_TIMEOUT`; this backstop is above that.
        let output = output_within(command, AH_RUN_TIMEOUT, &format!("ah {}", args.join(" ")));
        log.note(&format!("ah {}", args.join(" ")));
        log.output(label, &output);
        output
    }
}

/// How long one `ah` run in these tests may take before it is killed.
/// Above ah's own `--verify` bound (`CLAUDE_VERIFY_TIMEOUT` plus the
/// `--help` probe), so that bound is what a hanging `claude` hits first.
const AH_RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// How long one run of the real `claude` against the mock may take. A resume
/// answers in seconds; Claude Code 2.1.195 hangs forever on a session with an
/// assistant record that lacks `message.model`, and that must fail the test,
/// not hang it.
const REAL_CLAUDE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// `command.output()` (stdin null, stdout and stderr captured), but killed,
/// failing the test with whatever it printed so far, when it runs longer than
/// `timeout`.
fn output_within(mut command: Command, timeout: std::time::Duration, what: &str) -> Output {
    use std::io::Read;
    use wait_timeout::ChildExt;
    // stdin null, as `output()` has it.
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("spawn {what}: {err}"));
    // Drained on threads into shared buffers, so a full pipe cannot stall the
    // child and a timed-out run still shows its partial output.
    let drain = |mut pipe: Box<dyn Read + Send>| {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = buffer.clone();
        let thread = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(read) = pipe.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                sink.lock().expect("output buffer").extend_from_slice(&chunk[..read]);
            }
        });
        (buffer, thread)
    };
    let (stdout, stdout_thread) = drain(Box::new(child.stdout.take().expect("piped stdout")));
    let (stderr, stderr_thread) = drain(Box::new(child.stderr.take().expect("piped stderr")));
    let taken = |buffer: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>| {
        std::mem::take(&mut *buffer.lock().expect("output buffer"))
    };
    match child
        .wait_timeout(timeout)
        .unwrap_or_else(|err| panic!("wait for {what}: {err}"))
    {
        Some(status) => {
            // A descendant that outlives the child could hold the pipes open;
            // the child's exit is what counts, so join without waiting on it.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !(stdout_thread.is_finished() && stderr_thread.is_finished())
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Output {
                status,
                stdout: taken(&stdout),
                stderr: taken(&stderr),
            }
        }
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{what} did not finish within {}s and was killed\nstdout: {}\nstderr: {}",
                timeout.as_secs(),
                String::from_utf8_lossy(&taken(&stdout)),
                String::from_utf8_lossy(&taken(&stderr)),
            );
        }
    }
}

fn combined(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "expected JSON on stdout ({err}); got:\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("fixture paths are UTF-8")
}

/// Every `*.jsonl` directly in `dir`.
fn jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = std::fs::read_dir(dir)
        .expect("read output dir")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// Parse a Claude Code JSONL session file into its records.
fn claude_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("read converted session")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("converted line is JSON"))
        .collect()
}

/// Claude Code's project-directory slug: every character other than ASCII
/// letters and digits becomes `-` (R5).
fn claude_project_slug(path: &Path) -> String {
    path_str(path)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// `ah --json session-file convert --from anti-gravity <input> --to claude-code --output <dir>`.
fn convert_to_claude(
    env: &MigrationEnv,
    log: &mut FailureLog,
    label: &str,
    input: &str,
    out_dir: &Path,
    extra: &[&str],
) -> Output {
    let mut args = vec![
        "--json",
        "session-file",
        "convert",
        "--from",
        "anti-gravity",
        input,
        "--to",
        "claude-code",
        "--output",
        path_str(out_dir),
    ];
    args.extend_from_slice(extra);
    env.ah(log, label, &args)
}

// ---------------------------------------------------------------------------
// Fixture self-check (passes from M0 on)
// ---------------------------------------------------------------------------

/// The fixture has the documented layout: both transcripts (only the first
/// carrying `truncated_fields`), a SQLite store whose
/// `trajectory_metadata_blob` decodes to the workspace URI, statuses in
/// `steps`, and the CLI-root symlink. Guards the trap tests against failing
/// for fixture reasons.
#[test]
fn test_agy_fixture_matches_documented_layout() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());

    let full = std::fs::read_to_string(&conv.transcript_full_path).expect("full transcript");
    let lossy = std::fs::read_to_string(&conv.transcript_path).expect("truncated transcript");
    assert_eq!(
        full.lines().count(),
        lossy.lines().count(),
        "same steps in both"
    );
    assert!(full.contains(&conv.full_only_marker));
    assert!(
        !lossy.contains(&conv.full_only_marker),
        "truncation elides the marker"
    );
    assert!(lossy.contains("\"truncated_fields\":[\"content\"]"));
    assert!(!full.contains("truncated_fields"));
    assert!(full.contains(&conv.first_user_marker) && lossy.contains(&conv.first_user_marker));
    for line in full.lines() {
        let value: Value = serde_json::from_str(line).expect("transcript line is JSON");
        for key in ["step_index", "source", "type", "status", "created_at"] {
            assert!(value.get(key).is_some(), "{key} missing in {line}");
        }
    }

    let header = std::fs::read(&conv.db_path).expect("read db");
    assert!(
        header.starts_with(b"SQLite format 3\0"),
        "a real SQLite file"
    );
    assert_eq!(
        agy_fixture::read_workspace_uris(&conv.db_path).expect("decode workspace URIs"),
        vec![file_uri(&conv.workspaces[0])]
    );
    let rows = agy_fixture::read_step_rows(&conv.db_path).expect("read steps");
    assert_eq!(rows.len(), full.lines().count());
    assert!(rows.iter().any(|(_, _, status)| *status == step_status::RUNNING));
    assert!(rows.iter().any(|(_, _, status)| *status == step_status::DONE));

    let link = std::fs::symlink_metadata(&conv.cli_brain_link).expect("CLI brain link");
    assert!(link.file_type().is_symlink());
    assert_eq!(canonical(&conv.cli_brain_link), canonical(&conv.brain_dir));

    // The live-state script: each schedule appears in the transcript.
    let ls = &conv.live_state;
    for task in [
        &ls.running_cron,
        &ls.killed_cron,
        &ls.finished_one_shot,
        &ls.running_one_shot,
        &ls.background_command,
    ] {
        assert!(
            full.contains(&task.task_id),
            "{} in transcript",
            task.task_id
        );
    }
    assert!(full.contains("manage_task") && full.contains("TimerCondition"));

    let bare =
        env.conversation(AgyConversationSpec::new().without_workspace().without_transcript_full());
    assert!(agy_fixture::read_workspace_uris(&bare.db_path).expect("decode").is_empty());
    assert!(!bare.transcript_full_path.exists() && bare.transcript_path.exists());
    let multi = env.conversation(AgyConversationSpec::new().with_workspaces(2));
    assert_eq!(
        agy_fixture::read_workspace_uris(&multi.db_path).expect("decode").len(),
        2
    );
}

// ---------------------------------------------------------------------------
// T1 — the authoritative store is accepted as a transcript (R1, R2)
// ---------------------------------------------------------------------------

/// `inspect --agent anti-gravity conversations/<id>.db` must resolve to the
/// transcript (R1) or refuse before parsing, naming it (R2); it must never
/// parse SQLite as JSONL and exit 0. A `.db` handed to a different JSONL
/// parser must be refused as SQLite before parsing.
#[test]
fn test_t1_agy_db_input_is_rejected_with_transcript_named() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t1");
    let db = path_str(&conv.db_path);
    let transcript = conv.resolved_transcript().to_path_buf();

    let output = env.ah(
        &mut log,
        "inspect-db-as-agy",
        &[
            "--json",
            "session-file",
            "inspect",
            "--agent",
            "anti-gravity",
            db,
        ],
    );
    let text = combined(&output);
    if output.status.success() {
        let summary = stdout_json(&output);
        let inspected = summary["path"].as_str().unwrap_or_default();
        assert_eq!(
            canonical(Path::new(inspected)),
            canonical(&transcript),
            "T1: inspect of conversations/<id>.db exited 0 but inspected {inspected} instead of \
             resolving to {}",
            transcript.display()
        );
        assert!(
            summary["parsed_event_count"].as_u64().unwrap_or(0) > 0,
            "T1: the resolved transcript must yield events"
        );
    } else {
        assert!(
            text.contains(path_str(&transcript)),
            "T1: refusing conversations/<id>.db must name the transcript {}",
            transcript.display()
        );
    }

    assert!(
        text.matches("JSON parse error").count() <= 1,
        "T1/R2: per-line JSON parse errors must be counted once, not logged one per line"
    );

    // R2: a SQLite file given to a JSONL parser that is not AntiGravity's.
    let output = env.ah(
        &mut log,
        "inspect-db-as-claude",
        &["session-file", "inspect", "--agent", "claude-code", db],
    );
    let text = combined(&output);
    assert!(
        !output.status.success(),
        "T1/R2: a SQLite database must be refused by a JSONL parser, but inspect exited 0"
    );
    assert!(
        text.contains("SQLite"),
        "T1/R2: the refusal must say the input is a SQLite database"
    );

    // R2: a transcript that starts as valid JSONL but where more than half of
    // the non-empty lines fail to parse is a hard error, and the failures are
    // reported once, not one warning per line. (Once R1 resolves `.db` input
    // the first case above parses nothing bad, so this is what keeps the
    // counted-once rule tested.)
    let corrupt = env.conversation(AgyConversationSpec::new());
    let good = std::fs::read_to_string(&corrupt.transcript_full_path).expect("read transcript");
    let good_lines = good.lines().filter(|line| !line.trim().is_empty()).count();
    let mut mostly_bad = good.clone();
    for n in 0..(2 * good_lines) {
        mostly_bad.push_str(&format!("not json, corrupt line {n}\n"));
    }
    std::fs::write(&corrupt.transcript_full_path, mostly_bad).expect("write corrupt transcript");
    let output = env.ah(
        &mut log,
        "inspect-mostly-unparseable",
        &[
            "--json",
            "session-file",
            "inspect",
            "--agent",
            "anti-gravity",
            path_str(&corrupt.transcript_full_path),
        ],
    );
    let text = combined(&output);
    assert!(
        !output.status.success(),
        "T1/R2: a transcript where more than half of the lines fail to parse must be a hard error"
    );
    assert!(
        text.matches("JSON parse error").count() <= 1,
        "T1/R2: per-line JSON parse errors must be counted once, not logged one per line"
    );
}

// ---------------------------------------------------------------------------
// T2 — the lossy transcript is preferred (R1)
// ---------------------------------------------------------------------------

/// Every source-reference form resolves to `transcript_full.jsonl`; without
/// it, conversion falls back with a lossy warning naming the missing file,
/// and `--require-full` turns that into an error.
#[test]
fn test_t2_full_transcript_preferred_over_truncated() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t2");
    let id = conv.id();

    let forms: Vec<(&str, String)> = vec![
        (
            "transcript.jsonl",
            path_str(&conv.transcript_path).to_string(),
        ),
        (
            "transcript_full.jsonl",
            path_str(&conv.transcript_full_path).to_string(),
        ),
        ("brain/<id>/", path_str(&conv.brain_dir).to_string()),
        (
            "antigravity-cli/brain/<id> symlink",
            path_str(&conv.cli_brain_link).to_string(),
        ),
        ("conversations/<id>.db", path_str(&conv.db_path).to_string()),
        ("bare conversation ID", id.clone()),
    ];
    for (n, (form, input)) in forms.iter().enumerate() {
        let out = env.out_dir(&format!("t2-form-{n}"));
        let output = convert_to_claude(&env, &mut log, form, input, &out, &[]);
        assert!(
            output.status.success(),
            "T2: converting the {form} reference must succeed"
        );
        let results = stdout_json(&output);
        let resolved = results[0]["input"].as_str().unwrap_or_default();
        assert_eq!(
            canonical(Path::new(resolved)),
            canonical(&conv.transcript_full_path),
            "T2: the {form} reference resolved to {resolved}, not transcript_full.jsonl"
        );
        let files = jsonl_files(&out);
        assert_eq!(
            files.len(),
            1,
            "T2: one converted file for the {form} reference"
        );
        let converted = std::fs::read_to_string(&files[0]).expect("read converted");
        assert!(
            converted.contains(&conv.full_only_marker),
            "T2: the {form} conversion lost content that only transcript_full.jsonl carries"
        );
    }

    // With only the lossy transcript and its store, the store is read: it is
    // complete, and what it lost is filled from the transcript beside it.
    let with_store = env.conversation(AgyConversationSpec::new().without_transcript_full());
    let out = env.out_dir("t2-lossy-with-store");
    let output = convert_to_claude(
        &env,
        &mut log,
        "lossy-with-store",
        path_str(&with_store.brain_dir),
        &out,
        &["--require-full"],
    );
    assert!(
        output.status.success(),
        "T2: a lossy transcript beside a store is no lossy input, even with --require-full"
    );
    let results = stdout_json(&output);
    assert_eq!(
        canonical(Path::new(results[0]["input"].as_str().unwrap_or_default())),
        canonical(&with_store.db_path),
        "T2: the store outranks the lossy transcript"
    );
    assert!(
        !combined(&output).contains("lossy input"),
        "T2: reading the store prints no lossy-input warning"
    );
    let files = jsonl_files(&out);
    assert_eq!(files.len(), 1, "T2: one converted file from the store");
    let converted = std::fs::read_to_string(&files[0]).expect("read converted");
    assert!(
        converted.contains(&with_store.first_user_marker),
        "T2: the store's prompt, which the fixture store does not hold, is filled from the \
         transcript"
    );

    // No store either: the lossy transcript is the only copy.
    let lossy =
        env.conversation(AgyConversationSpec::new().without_transcript_full().without_database());
    let out = env.out_dir("t2-lossy");
    let output = convert_to_claude(
        &env,
        &mut log,
        "lossy-fallback",
        path_str(&lossy.brain_dir),
        &out,
        // Only the store records the cwd.
        &["--cwd", path_str(&lossy.brain_dir)],
    );
    let text = combined(&output);
    assert!(
        output.status.success(),
        "T2: falling back to transcript.jsonl must succeed"
    );
    assert!(
        text.to_lowercase().contains("lossy") && text.contains("transcript_full.jsonl"),
        "T2: the fallback must warn that the input is lossy and name the missing transcript_full.jsonl"
    );

    let out = env.out_dir("t2-require-full");
    let output = convert_to_claude(
        &env,
        &mut log,
        "require-full",
        path_str(&lossy.brain_dir),
        &out,
        &["--require-full", "--cwd", path_str(&lossy.brain_dir)],
    );
    assert!(
        !output.status.success() && combined(&output).contains("transcript_full.jsonl"),
        "T2: --require-full without transcript_full.jsonl must fail naming it"
    );
    assert!(
        jsonl_files(&out).is_empty(),
        "T2: --require-full must not write output"
    );
}

// ---------------------------------------------------------------------------
// T3 — discovery misses the real layout (R1)
// ---------------------------------------------------------------------------

/// A directory scan over both data roots finds each conversation exactly once,
/// under its resolved transcript; a scan over the CLI root alone follows the
/// in-root symlinks.
#[test]
fn test_t3_symlinked_cli_brain_dir_discovered_once() {
    let env = MigrationEnv::new();
    let first = env.conversation(AgyConversationSpec::new());
    let second = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t3");
    let mut expected = vec![
        canonical(&first.transcript_full_path),
        canonical(&second.transcript_full_path),
    ];
    expected.sort();

    let scans: [(&str, &Path, &[&str]); 3] = [
        ("scan .gemini", &env.agy.gemini, &[]),
        (
            "scan .gemini --agent",
            &env.agy.gemini,
            &["--agent", "anti-gravity"],
        ),
        (
            "scan antigravity-cli",
            &env.agy.cli_root,
            &["--agent", "anti-gravity"],
        ),
    ];
    for (label, dir, extra) in scans {
        let mut args = vec!["--json", "session-file", "list"];
        args.extend_from_slice(extra);
        args.push(path_str(dir));
        let output = env.ah(&mut log, label, &args);
        assert!(output.status.success(), "T3: `{label}` must succeed");
        let listed = stdout_json(&output);
        let mut found = listed
            .as_array()
            .expect("list --json prints an array")
            .iter()
            .map(|item| canonical(Path::new(item["path"].as_str().unwrap_or_default())))
            .collect::<Vec<_>>();
        found.sort();
        assert_eq!(
            found, expected,
            "T3: `{label}` must report each AntiGravity conversation exactly once, under transcript_full.jsonl"
        );
        assert!(
            listed
                .as_array()
                .into_iter()
                .flatten()
                .all(|item| item["agent"] == "anti-gravity"),
            "T3: `{label}` must classify every transcript as AntiGravity"
        );
    }
}

// ---------------------------------------------------------------------------
// T4 — session identity comes from the file name (R3)
// ---------------------------------------------------------------------------

/// Converting `transcript_full.jsonl` yields a Claude Code session whose
/// `sessionId` and file name are the conversation UUID, never the stem
/// `transcript_full`.
#[test]
fn test_t4_session_id_from_conversation_not_file_stem() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t4");
    let out = env.out_dir("t4");

    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-full",
        path_str(&conv.transcript_full_path),
        &out,
        &[],
    );
    assert!(output.status.success(), "T4: conversion must succeed");
    let files = jsonl_files(&out);
    assert_eq!(files.len(), 1, "T4: one converted file");
    let stem = files[0].file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    assert_eq!(
        stem,
        conv.id(),
        "T4: the converted file is named after the stem `{stem}`, not the conversation UUID"
    );
    let records = claude_records(&files[0]);
    assert!(!records.is_empty(), "T4: converted session has records");
    for record in &records {
        assert_eq!(
            record["sessionId"].as_str(),
            Some(conv.id().as_str()),
            "T4: sessionId must be the conversation UUID"
        );
    }

    // R3: Claude Code's store is keyed by file stem, so an explicit output
    // file whose stem differs from the session ID is an error.
    let out = env.out_dir("t4-mismatched-stem");
    let mismatched = out.join("not-the-session-id.jsonl");
    let output = env.ah(
        &mut log,
        "convert-mismatched-stem",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
            "--to",
            "claude-code",
            "--output",
            path_str(&mismatched),
        ],
    );
    assert!(
        !output.status.success(),
        "T4/R3: a Claude Code output file whose stem differs from the session ID must be refused"
    );
    assert!(
        !mismatched.exists(),
        "T4/R3: the refused conversion wrote nothing"
    );
}

// ---------------------------------------------------------------------------
// T5 — working directory comes from the shell (R4)
// ---------------------------------------------------------------------------

/// Run from an unrelated directory, the conversion still stamps the workspace
/// recorded in the conversation database. Without a recorded workspace the
/// conversion to Claude Code fails naming `--cwd`; with several it fails
/// listing them.
#[test]
fn test_t5_cwd_from_agy_workspace_not_process_cwd() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t5");
    let workspace = path_str(&conv.workspaces[0]).to_string();

    let out = env.out_dir("t5-workspace");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-with-workspace",
        path_str(&conv.transcript_full_path),
        &out,
        &[],
    );
    assert!(output.status.success(), "T5: conversion must succeed");
    let files = jsonl_files(&out);
    assert_eq!(files.len(), 1, "T5: one converted file");
    let records = claude_records(&files[0]);
    assert!(!records.is_empty(), "T5: converted session has records");
    for record in &records {
        let cwd = record["cwd"].as_str().unwrap_or_default();
        assert_ne!(
            cwd,
            path_str(&env.unrelated_cwd),
            "T5: cwd was taken from the process working directory"
        );
        assert_eq!(cwd, workspace, "T5: cwd must be the agy workspace");
    }

    let bare = env.conversation(AgyConversationSpec::new().without_workspace());
    let out = env.out_dir("t5-no-workspace");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-without-workspace",
        path_str(&bare.transcript_full_path),
        &out,
        &[],
    );
    assert!(
        !output.status.success() && combined(&output).contains("--cwd"),
        "T5: with no recorded workspace, conversion to Claude Code must fail naming --cwd"
    );
    assert!(
        jsonl_files(&out).is_empty(),
        "T5: the failed conversion wrote nothing"
    );

    let multi = env.conversation(AgyConversationSpec::new().with_workspaces(2));
    let out = env.out_dir("t5-two-workspaces");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-two-workspaces",
        path_str(&multi.transcript_full_path),
        &out,
        &[],
    );
    let text = combined(&output);
    assert!(
        !output.status.success()
            && text.contains("--cwd")
            && multi.workspaces.iter().all(|ws| text.contains(path_str(ws))),
        "T5: with two recorded workspaces, conversion must fail listing both and naming --cwd"
    );

    // R4: the resolved directory must exist unless --allow-missing-cwd.
    let missing_ws = env.root.join("workspaces").join("deleted-since").join("project");
    let missing =
        env.conversation(AgyConversationSpec::new().with_workspace_paths(vec![missing_ws.clone()]));
    let out = env.out_dir("t5-missing-workspace");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-missing-workspace",
        path_str(&missing.transcript_full_path),
        &out,
        &[],
    );
    assert!(
        !output.status.success() && combined(&output).contains(path_str(&missing_ws)),
        "T5/R4: a recorded workspace that does not exist must be an error naming it"
    );
    assert!(
        jsonl_files(&out).is_empty(),
        "T5/R4: the failed conversion wrote nothing"
    );
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-missing-workspace-allowed",
        path_str(&missing.transcript_full_path),
        &out,
        &["--allow-missing-cwd"],
    );
    assert!(
        output.status.success(),
        "T5/R4: --allow-missing-cwd accepts a recorded workspace that does not exist"
    );
    let files = jsonl_files(&out);
    assert_eq!(files.len(), 1, "T5/R4: one converted file");
    for record in claude_records(&files[0]) {
        assert_eq!(
            record["cwd"].as_str(),
            Some(path_str(&missing_ws)),
            "T5/R4: --allow-missing-cwd keeps the recorded workspace as cwd"
        );
    }
}

// ---------------------------------------------------------------------------
// T6 — placement is left to the operator (R5)
// ---------------------------------------------------------------------------

/// `ah session migrate <id> --to claude-code` installs the session at
/// `$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`, prints the path and the
/// resume command, and refuses to overwrite it on a second run.
#[test]
fn test_t6_migrate_installs_under_claude_config_dir_slug() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t6");
    let id = conv.id();
    let installed = env
        .claude_config_dir
        .join("projects")
        .join(claude_project_slug(&conv.workspaces[0]))
        .join(format!("{id}.jsonl"));

    let output = env.ah(
        &mut log,
        "migrate",
        &["session", "migrate", &id, "--to", "claude-code"],
    );
    let text = combined(&output);
    assert!(
        output.status.success(),
        "T6: `ah session migrate <id> --to claude-code` must succeed"
    );
    assert!(
        installed.is_file(),
        "T6: expected the session at {}",
        installed.display()
    );
    assert!(
        text.contains(path_str(&installed)),
        "T6: output must print the installed path"
    );
    assert!(
        text.contains(&format!("claude --resume {id}")),
        "T6: output must print the resume command"
    );
    for record in claude_records(&installed) {
        assert_eq!(
            record["sessionId"].as_str(),
            Some(id.as_str()),
            "T6: stem == sessionId"
        );
    }
    let before = std::fs::read(&installed).expect("read installed");

    let output = env.ah(
        &mut log,
        "migrate-again",
        &["session", "migrate", &id, "--to", "claude-code"],
    );
    assert!(
        !output.status.success() && combined(&output).contains("--session-id"),
        "T6: a second migrate of the same ID must refuse and suggest --session-id"
    );
    assert_eq!(
        std::fs::read(&installed).expect("re-read installed"),
        before,
        "T6: the existing session must not be overwritten"
    );
}

// ---------------------------------------------------------------------------
// T7 — directory input fails without saying why (R1)
// ---------------------------------------------------------------------------

/// `convert --from anti-gravity <dir>` on a directory of `<uuid>.jsonl`
/// transcripts fails naming the file names AntiGravity discovery accepts.
#[test]
fn test_t7_from_dir_error_names_expected_files() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t7");
    let flat = env.root.join("flat-transcripts");
    std::fs::create_dir_all(&flat).expect("create flat dir");
    std::fs::copy(
        &conv.transcript_full_path,
        flat.join(format!("{}.jsonl", conv.id())),
    )
    .expect("copy transcript as <uuid>.jsonl");
    let out = env.out_dir("t7");

    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-flat-dir",
        path_str(&flat),
        &out,
        &[],
    );
    let text = combined(&output);
    assert!(!output.status.success(), "T7: the conversion must fail");
    assert!(
        text.contains("transcript_full.jsonl") && text.contains("transcript.jsonl"),
        "T7: the error must name the accepted file names transcript_full.jsonl and transcript.jsonl"
    );
}

// ---------------------------------------------------------------------------
// T10 — resumability is unchecked (R5 version stamping)
// ---------------------------------------------------------------------------

/// Without `--target-version`, the Claude Code writer stamps the installed
/// `claude --version`, never the fixed `1.0.0`; `--target-version` overrides
/// it.
#[test]
fn test_t10_claude_version_from_installed_claude_not_fixed_default() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t10");

    let out = env.out_dir("t10-installed");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-installed-version",
        path_str(&conv.transcript_full_path),
        &out,
        &[],
    );
    assert!(output.status.success(), "T10: conversion must succeed");
    let files = jsonl_files(&out);
    assert_eq!(files.len(), 1, "T10: one converted file");
    let records = claude_records(&files[0]);
    assert!(!records.is_empty(), "T10: converted session has records");
    for record in &records {
        let version = record["version"].as_str().unwrap_or_default();
        assert_ne!(
            version, "1.0.0",
            "T10: the writer stamped the fixed 1.0.0 default"
        );
        assert_eq!(
            version, FAKE_CLAUDE_VERSION,
            "T10: the writer must stamp the installed claude --version"
        );
    }

    let out = env.out_dir("t10-explicit");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-explicit-version",
        path_str(&conv.transcript_full_path),
        &out,
        &["--target-version", "2.1.5"],
    );
    assert!(
        output.status.success(),
        "T10: conversion with --target-version must succeed"
    );
    let files = jsonl_files(&out);
    assert_eq!(
        files.len(),
        1,
        "T10: one converted file with --target-version"
    );
    let records = claude_records(&files[0]);
    assert!(!records.is_empty(), "T10: converted session has records");
    for record in &records {
        assert_eq!(
            record["version"].as_str(),
            Some("2.1.5"),
            "T10: --target-version wins"
        );
    }
}

// ---------------------------------------------------------------------------
// R1 — source resolution beyond the traps (M1)
// ---------------------------------------------------------------------------

/// The paths `ah --json session-file list <args>` reports, resolved.
fn listed_paths(
    env: &MigrationEnv,
    log: &mut FailureLog,
    label: &str,
    args: &[&str],
) -> Vec<PathBuf> {
    let mut full = vec!["--json", "session-file", "list"];
    full.extend_from_slice(args);
    let output = env.ah(log, label, &full);
    assert!(output.status.success(), "`{label}` must succeed");
    let mut paths = stdout_json(&output)
        .as_array()
        .expect("list --json prints an array")
        .iter()
        .map(|item| canonical(Path::new(item["path"].as_str().unwrap_or_default())))
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

/// `agy` without `--app_data_dir` writes real directories under
/// `antigravity-cli/` (no symlink). That layout keeps working next to the
/// symlinked one: every reference form resolves, and each conversation of
/// both layouts is listed exactly once.
#[test]
fn test_r1_cli_root_only_layout_resolves_and_is_listed_once() {
    let env = MigrationEnv::new();
    let plain = env.conversation(AgyConversationSpec::new().with_layout(AgyLayout::CliRootOnly));
    let linked = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r1-cli-root-only");
    assert!(
        plain.brain_dir.starts_with(&env.agy.cli_root)
            && !std::fs::symlink_metadata(&plain.brain_dir)
                .expect("brain dir")
                .file_type()
                .is_symlink(),
        "fixture: the CLI-only layout has a real brain dir under antigravity-cli"
    );

    for (form, input) in [
        ("bare ID", plain.id()),
        ("brain/<id>/", path_str(&plain.brain_dir).to_string()),
        (
            "conversations/<id>.db",
            path_str(&plain.db_path).to_string(),
        ),
        (
            "transcript.jsonl",
            path_str(&plain.transcript_path).to_string(),
        ),
    ] {
        let output = env.ah(
            &mut log,
            form,
            &[
                "--json",
                "session-file",
                "inspect",
                "--agent",
                "anti-gravity",
                &input,
            ],
        );
        assert!(
            output.status.success(),
            "inspect of the {form} reference must succeed"
        );
        assert_eq!(
            canonical(Path::new(
                stdout_json(&output)["path"].as_str().unwrap_or_default()
            )),
            canonical(&plain.transcript_full_path),
            "the {form} reference must resolve to transcript_full.jsonl"
        );
    }

    let mut both = vec![
        canonical(&plain.transcript_full_path),
        canonical(&linked.transcript_full_path),
    ];
    both.sort();
    assert_eq!(
        listed_paths(&env, &mut log, "list .gemini", &[path_str(&env.agy.gemini)]),
        both
    );
    assert_eq!(
        listed_paths(
            &env,
            &mut log,
            "list antigravity-cli",
            &["--agent", "anti-gravity", path_str(&env.agy.cli_root)]
        ),
        both
    );
}

/// A bare ID that matches nothing fails listing every root it searched,
/// including `--agy-data-dir` roots; one that matches distinct transcripts in
/// two roots fails listing both.
#[test]
fn test_r1_bare_id_errors_list_roots_or_matches() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r1-bare-id-errors");
    let extra = env.root.join("extra-agy-root");
    let missing = uuid::Uuid::new_v4().to_string();
    let output = env.ah(
        &mut log,
        "not-found",
        &[
            "session-file",
            "inspect",
            "--agent",
            "anti-gravity",
            "--agy-data-dir",
            path_str(&extra),
            &missing,
        ],
    );
    let text = combined(&output);
    assert!(!output.status.success(), "an unknown ID must fail");
    for root in [&env.agy.data_root, &env.agy.cli_root, &extra] {
        assert!(
            text.contains(path_str(root)),
            "the not-found error must list the searched root {}",
            root.display()
        );
    }
    assert!(text.contains(&missing), "the error names the ID");

    let id = uuid::Uuid::new_v4();
    let first =
        env.conversation(AgyConversationSpec::new().conversation_id(id).without_cli_symlink());
    let second = env.conversation(
        AgyConversationSpec::new()
            .conversation_id(id)
            .with_layout(AgyLayout::CliRootOnly),
    );
    let output = env.ah(
        &mut log,
        "ambiguous",
        &[
            "session-file",
            "list",
            "--agent",
            "anti-gravity",
            &id.to_string(),
        ],
    );
    let text = combined(&output);
    assert!(!output.status.success(), "an ID in two roots must fail");
    for conv in [&first, &second] {
        assert!(
            text.contains(path_str(&conv.transcript_full_path)),
            "the ambiguity error must list the match {}",
            conv.transcript_full_path.display()
        );
    }
}

/// A conversation under a root that is not a default one is found by bare ID
/// only with `--agy-data-dir`, and a symlink into that root is followed during
/// discovery only when the root is known.
#[test]
fn test_r1_agy_data_dir_flag_names_a_root() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r1-agy-data-dir");
    let extra = env.root.join("extra-agy-root");
    let conv =
        env.conversation(AgyConversationSpec::new().with_layout(AgyLayout::Root(extra.clone())));
    let id = conv.id();

    let output = env.ah(&mut log, "id-without-flag", &["session-file", "list", &id]);
    assert!(
        !output.status.success(),
        "the ID is not under a default root"
    );
    assert_eq!(
        listed_paths(
            &env,
            &mut log,
            "id-with-flag",
            &["--agy-data-dir", path_str(&extra), &id]
        ),
        vec![canonical(&conv.transcript_full_path)]
    );

    // A symlink from the CLI root into the extra root.
    std::os::unix::fs::symlink(&conv.brain_dir, env.agy.cli_root.join("brain").join(&id))
        .expect("link into the extra root");
    assert!(
        listed_paths(
            &env,
            &mut log,
            "scan-without-flag",
            &[path_str(&env.agy.cli_root)]
        )
        .is_empty(),
        "a symlink to a directory outside every known root is not followed"
    );
    assert_eq!(
        listed_paths(
            &env,
            &mut log,
            "scan-with-flag",
            &[
                "--agy-data-dir",
                path_str(&extra),
                path_str(&env.agy.cli_root)
            ]
        ),
        vec![canonical(&conv.transcript_full_path)]
    );
}

/// Kills the stand-in `agy` when the test ends, pass or fail.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The `--app_data_dir` of a running `agy` that shares the caller's home
/// names a data root to search for a bare ID.
#[test]
fn test_r1_running_agy_app_data_dir_names_a_root() {
    use std::os::unix::process::CommandExt;

    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r1-running-agy");
    let root_name = format!("agy-custom-{}", uuid::Uuid::new_v4().simple());
    let conv = env.conversation(
        AgyConversationSpec::new().with_layout(AgyLayout::Root(env.agy.gemini.join(&root_name))),
    );

    let output = env.ah(
        &mut log,
        "before-agy",
        &["session-file", "list", &conv.id()],
    );
    assert!(
        !output.status.success(),
        "the custom root is unknown while no agy names it"
    );

    // A stand-in agy: /bin/sh with argv[0] = agy, kept alive by the `read`
    // builtin on a pipe that is never written (no child process to leak).
    let app_data_dir = format!("--app_data_dir={root_name}");
    let agy = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("agy")
            .args(["-c", "read _; exit 0", "agy", "--hub", &app_data_dir])
            .stdin(std::process::Stdio::piped())
            .env("HOME", &env.agy.home)
            .env_remove("GEMINI_DIR")
            .spawn()
            .expect("start the stand-in agy"),
    );
    // The process table shows the argv as soon as exec returns; poll briefly.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let found = loop {
        let output = env.ah(
            &mut log,
            "with-agy",
            &["--json", "session-file", "list", &conv.id()],
        );
        if output.status.success() || std::time::Instant::now() > deadline {
            break output;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    assert!(
        found.status.success(),
        "with an agy running with {app_data_dir}, the bare ID must resolve"
    );
    let listed = stdout_json(&found);
    assert_eq!(
        canonical(Path::new(listed[0]["path"].as_str().unwrap_or_default())),
        canonical(&conv.transcript_full_path)
    );
    drop(agy);
}

/// `--require-full` applies to `inspect` and `list` as it does to `convert`;
/// without it, both warn and report the fallback in JSON.
#[test]
fn test_r1_require_full_applies_to_inspect_and_list() {
    let env = MigrationEnv::new();
    // No store either: a store would be read instead of the lossy
    // transcript (`AgyCopyCompleteness`), and nothing would be lossy.
    let lossy =
        env.conversation(AgyConversationSpec::new().without_transcript_full().without_database());
    let mut log = FailureLog::new(SUITE, "r1-require-full");
    let id = lossy.id();

    for (label, args) in [
        (
            "inspect",
            vec![
                "--json",
                "session-file",
                "inspect",
                "--agent",
                "anti-gravity",
                id.as_str(),
            ],
        ),
        (
            "list",
            vec![
                "--json",
                "session-file",
                "list",
                "--agent",
                "anti-gravity",
                id.as_str(),
            ],
        ),
    ] {
        let output = env.ah(&mut log, label, &args);
        let text = combined(&output);
        assert!(
            output.status.success(),
            "{label} of a lossy conversation succeeds"
        );
        assert!(
            text.contains("lossy") && text.contains("transcript_full.jsonl"),
            "{label} warns that the input is lossy, naming transcript_full.jsonl"
        );
        let json = stdout_json(&output);
        let item = if json.is_array() {
            json[0].clone()
        } else {
            json
        };
        assert!(
            item["lossy_fallback"]["missing_full"]
                .as_str()
                .is_some_and(|path| path.ends_with("transcript_full.jsonl")),
            "{label} --json reports the lossy fallback"
        );

        let mut strict = args.clone();
        strict.insert(3, "--require-full");
        let output = env.ah(&mut log, &format!("{label}-require-full"), &strict);
        assert!(
            !output.status.success() && combined(&output).contains("transcript_full.jsonl"),
            "{label} --require-full fails naming transcript_full.jsonl"
        );
    }
}

// ---------------------------------------------------------------------------
// R2 — input sniffing beyond the traps (M1)
// ---------------------------------------------------------------------------

/// A few unparseable lines (not more than half) are skipped and counted once
/// in the summary; no per-line warning reaches the output.
#[test]
fn test_r2_per_line_failures_are_counted_once() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r2-counted-once");
    let mut text = std::fs::read_to_string(&conv.transcript_full_path).expect("read transcript");
    for n in 0..3 {
        text.push_str(&format!("not json, corrupt line {n}\n"));
    }
    std::fs::write(&conv.transcript_full_path, text).expect("write transcript");

    let output = env.ah(
        &mut log,
        "inspect",
        &[
            "--json",
            "session-file",
            "inspect",
            "--agent",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
        ],
    );
    let all = combined(&output);
    assert!(output.status.success(), "a mostly valid transcript parses");
    assert_eq!(
        stdout_json(&output)["skipped_line_count"],
        3,
        "the three bad lines are counted"
    );
    assert_eq!(
        all.matches("skipped 3 line(s)").count(),
        1,
        "the count is reported once"
    );
    assert!(
        !all.contains("Error parsing entry") && !all.contains("JSON parse error"),
        "no per-line parse warning is logged"
    );
}

/// A file whose first non-empty line is not a JSON object is refused before
/// parsing; a transcript that yields no events is a hard error.
#[test]
fn test_r2_non_json_input_and_empty_parses_are_refused() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r2-non-json");
    let plain = env.root.join("notes.jsonl");
    std::fs::write(&plain, "\n\nplain text, not JSONL\n{\"type\":\"user\"}\n").expect("write");
    let output = env.ah(
        &mut log,
        "non-json",
        &[
            "session-file",
            "inspect",
            "--agent",
            "claude-code",
            path_str(&plain),
        ],
    );
    let text = combined(&output);
    assert!(!output.status.success(), "a non-JSON first line is refused");
    assert!(
        text.contains("first non-empty line (line 3) is not a JSON object"),
        "the refusal says why"
    );

    let conv = env.conversation(AgyConversationSpec::new());
    let scaffolding = std::fs::read_to_string(&conv.transcript_full_path)
        .expect("read")
        .lines()
        .filter(|line| line.contains("\"SYSTEM_MESSAGE\""))
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    assert!(!scaffolding.is_empty(), "fixture has scaffolding lines");
    std::fs::write(&conv.transcript_full_path, scaffolding).expect("write scaffolding-only");
    let output = env.ah(
        &mut log,
        "zero-events",
        &[
            "session-file",
            "inspect",
            "--agent",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
        ],
    );
    assert!(
        !output.status.success() && combined(&output).contains("parsed no events"),
        "a transcript that yields no events is a hard error"
    );
}

/// A Claude Code transcript holding only the agent's own non-conversational
/// records (FSA2 failure class 2: `mode`, `permission-mode`, `cost-state`,
/// `last-prompt`, `file-history-snapshot`, `system/informational`) has nothing
/// to convert, which is not a failure: it reads as an empty session. A file
/// whose records Claude Code does not write (class 9's non-transcript JSONL)
/// is still refused as R2 demands.
#[test]
fn test_r2_metadata_only_claude_transcript_is_an_empty_session() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r2-metadata-only");
    let session = "00000000-0000-4000-8000-0000000000aa";
    let metadata_only = env.root.join(format!("{session}.jsonl"));
    let records = [
        format!(r#"{{"type":"mode","mode":"default","sessionId":"{session}"}}"#),
        format!(r#"{{"type":"permission-mode","permissionMode":"default","sessionId":"{session}"}}"#),
        r#"{"type":"file-history-snapshot","messageId":"m1","snapshot":{},"isSnapshotUpdate":false}"#
            .to_string(),
        format!(
            r#"{{"type":"system","subtype":"informational","content":"note","parentUuid":null,"uuid":"10000000-0000-4000-8000-000000000001","sessionId":"{session}","timestamp":"2026-10-01T10:00:00.000Z"}}"#
        ),
        format!(r#"{{"type":"cost-state","costUSD":0,"sessionId":"{session}"}}"#),
        format!(r#"{{"type":"last-prompt","lastPrompt":"p","sessionId":"{session}"}}"#),
    ];
    std::fs::write(&metadata_only, records.join("\n") + "\n").expect("write");
    let output = env.ah(
        &mut log,
        "metadata-only",
        &[
            "--json",
            "session-file",
            "inspect",
            "--agent",
            "claude-code",
            path_str(&metadata_only),
        ],
    );
    assert!(
        output.status.success(),
        "a metadata-only transcript is an empty session, not a refusal: {}",
        combined(&output)
    );
    let summary: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("inspect --json prints a summary");
    assert_eq!(summary["event_count"], records.len(), "every record read");
    assert_eq!(summary["parsed_event_count"], 0, "nothing to convert");
    assert_eq!(summary["session_id"], session);

    let foreign = env.root.join("non-transcript.jsonl");
    std::fs::write(
        &foreign,
        "{\"type\":\"launched\",\"agentId\":\"a1\",\"key\":\"k\",\"label\":\"l\"}\n\
         {\"type\":\"result\",\"agentId\":\"a1\",\"phase\":\"p\",\"result\":{}}\n",
    )
    .expect("write");
    let output = env.ah(
        &mut log,
        "non-transcript",
        &[
            "session-file",
            "inspect",
            "--agent",
            "claude-code",
            path_str(&foreign),
        ],
    );
    assert!(
        !output.status.success() && combined(&output).contains("parsed no events"),
        "records Claude Code does not write are still refused"
    );
}

/// R2 for Codex record types the reader does not know (FSA2 round B): a
/// record in the Codex envelope of an unknown type is handed on as an unknown
/// entry, not a parse failure, but it is no conversation either. A file of
/// only such records is still refused with "parsed no events", and the same
/// records next to a prompt read without a parse failure.
#[test]
fn test_r2_codex_file_of_only_unknown_record_types_is_refused() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r2-codex-unknown-only");
    let unknown = [
        r#"{"timestamp":"2026-10-01T10:00:00.000Z","type":"a_future_record_type","payload":{"x":1}}"#,
        r#"{"timestamp":"2026-10-01T10:00:01.000Z","type":"another_future_record_type","payload":{}}"#,
    ];
    let unknown_only = env.root.join("rollout-unknown-only.jsonl");
    std::fs::write(&unknown_only, unknown.join("\n") + "\n").expect("write");
    let output = env.ah(
        &mut log,
        "unknown-only",
        &[
            "session-file",
            "inspect",
            "--agent",
            "codex",
            path_str(&unknown_only),
        ],
    );
    assert!(
        !output.status.success() && combined(&output).contains("parsed no events"),
        "a Codex file of only unknown record types is refused: {}",
        combined(&output)
    );

    let with_prompt = env.root.join("rollout-unknown-and-prompt.jsonl");
    let prompt = r#"{"timestamp":"2026-10-01T10:00:02.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"List the files."}]}}"#;
    std::fs::write(&with_prompt, format!("{}\n{prompt}\n", unknown.join("\n"))).expect("write");
    let output = env.ah(
        &mut log,
        "unknown-and-prompt",
        &[
            "--json",
            "session-file",
            "inspect",
            "--agent",
            "codex",
            path_str(&with_prompt),
        ],
    );
    assert!(
        output.status.success(),
        "unknown record types beside a prompt read: {}",
        combined(&output)
    );
    let summary: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("inspect --json prints a summary");
    assert_eq!(
        summary["skipped_line_count"], 0,
        "no record failed to parse"
    );
    assert_eq!(summary["event_count"], 3, "every record is handed on");
    assert_eq!(summary["parsed_event_count"], 1, "the prompt converts");
}

/// OpenCode's native store is SQLite, so its parser is exempt from the SQLite
/// refusal that every JSONL parser applies.
#[test]
fn test_r2_opencode_sqlite_store_is_not_refused_as_sqlite() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r2-opencode-exempt");
    let output = env.ah(
        &mut log,
        "opencode",
        &[
            "session-file",
            "inspect",
            "--agent",
            "opencode",
            path_str(&conv.db_path),
        ],
    );
    assert!(
        !combined(&output).contains("is a SQLite database"),
        "the OpenCode parser must not get the JSONL parsers' SQLite refusal"
    );
    let output = env.ah(
        &mut log,
        "codex",
        &[
            "session-file",
            "inspect",
            "--agent",
            "codex",
            path_str(&conv.db_path),
        ],
    );
    assert!(
        !output.status.success() && combined(&output).contains("is a SQLite database"),
        "control: a JSONL parser does refuse the same file"
    );
}

// ---------------------------------------------------------------------------
// R3, R4, R8 — identity, working directory and fidelity beyond the traps (M2)
// ---------------------------------------------------------------------------

/// The one converted session in `out`, and its records.
fn single_converted(out: &Path) -> (PathBuf, Vec<Value>) {
    let files = jsonl_files(out);
    assert_eq!(files.len(), 1, "one converted file in {}", out.display());
    let records = claude_records(&files[0]);
    assert!(!records.is_empty(), "the converted session has records");
    (files[0].clone(), records)
}

/// `--session-id` wins over the conversation metadata; the directory output
/// is named after it; a non-UUID `--session-id` is refused for Claude Code;
/// an explicit output file named `<session-id>.jsonl` is accepted.
#[test]
fn test_r3_session_id_flag_overrides_metadata() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r3-session-id-flag");
    let chosen = "5b8f9c1e-0000-4a11-8b22-c33d44e55f66";

    let out = env.out_dir("r3-flag");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-with-flag",
        path_str(&conv.transcript_full_path),
        &out,
        &["--session-id", chosen],
    );
    assert!(
        output.status.success(),
        "conversion with --session-id succeeds"
    );
    let json = stdout_json(&output);
    assert_eq!(json[0]["session_id"], chosen);
    assert_eq!(json[0]["fidelity"]["session_id_source"], "flag");
    let (file, records) = single_converted(&out);
    assert_eq!(
        file,
        out.join(format!("{chosen}.jsonl")),
        "named <session-id>.jsonl"
    );
    assert!(records.iter().all(|r| r["sessionId"] == chosen));

    // Without the flag the metadata (the conversation ID) is used.
    let out = env.out_dir("r3-metadata");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-metadata",
        path_str(&conv.transcript_full_path),
        &out,
        &[],
    );
    assert!(output.status.success());
    assert_eq!(
        stdout_json(&output)[0]["fidelity"]["session_id_source"],
        "metadata"
    );

    // Without the database, the path rule (brain/<id>) gives the same ID.
    let no_db = env.conversation(AgyConversationSpec::new().without_database());
    let out = env.out_dir("r3-path");
    let workspace = env.root.join("r3-path-cwd");
    std::fs::create_dir_all(&workspace).expect("create cwd");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-path-rule",
        path_str(&no_db.transcript_full_path),
        &out,
        &["--cwd", path_str(&workspace)],
    );
    assert!(
        output.status.success(),
        "conversion without a database succeeds with --cwd"
    );
    let json = stdout_json(&output);
    assert_eq!(json[0]["session_id"], no_db.id().as_str());
    assert_eq!(json[0]["fidelity"]["session_id_source"], "path");

    // A non-UUID --session-id cannot name a Claude Code session.
    let out = env.out_dir("r3-not-uuid");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-non-uuid-flag",
        path_str(&conv.transcript_full_path),
        &out,
        &["--session-id", "my-session"],
    );
    assert!(
        !output.status.success() && combined(&output).contains("not a UUID"),
        "a non-UUID --session-id is refused for Claude Code"
    );
    assert!(jsonl_files(&out).is_empty(), "nothing written");

    // An explicit file named <session-id>.jsonl is the right name.
    let out = env.out_dir("r3-named-file");
    let named = out.join(format!("{}.jsonl", conv.id()));
    let output = env.ah(
        &mut log,
        "convert-named-file",
        &[
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
            "--to",
            "claude-code",
            "--output",
            path_str(&named),
        ],
    );
    assert!(
        output.status.success(),
        "a file named after the session ID is accepted"
    );
    assert!(named.is_file());
}

/// A source whose ID is not a UUID gets a fresh v4 for Claude Code, reported
/// in the JSON result (`generated`, with the replaced ID) and in the text.
#[test]
fn test_r3_non_uuid_source_gets_reported_fresh_uuid() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r3-fresh-uuid");
    // A hand-made data root whose brain/<id> is not a UUID, with no database.
    let logs = env
        .root
        .join("handmade-root")
        .join("brain")
        .join("conv-0001")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs).expect("create logs dir");
    let transcript = logs.join("transcript_full.jsonl");
    std::fs::copy(&conv.transcript_full_path, &transcript).expect("copy transcript");
    let cwd = path_str(&conv.workspaces[0]).to_string();

    let out = env.out_dir("r3-fresh-json");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-json",
        path_str(&transcript),
        &out,
        &["--cwd", &cwd],
    );
    assert!(output.status.success(), "conversion succeeds");
    let json = stdout_json(&output);
    let id = json[0]["session_id"].as_str().expect("session_id").to_string();
    let parsed = uuid::Uuid::parse_str(&id).expect("a UUID");
    assert_eq!(parsed.get_version_num(), 4, "a v4 UUID");
    assert_eq!(json[0]["fidelity"]["session_id_source"], "generated");
    assert_eq!(
        json[0]["identity"]["replaced_session_id"]["session_id"],
        "conv-0001"
    );
    assert_eq!(json[0]["identity"]["replaced_session_id"]["source"], "path");
    let (file, records) = single_converted(&out);
    assert_eq!(file, out.join(format!("{id}.jsonl")));
    assert!(records.iter().all(|r| r["sessionId"] == id.as_str()));

    let out = env.out_dir("r3-fresh-text");
    let output = env.ah(
        &mut log,
        "convert-text",
        &[
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&transcript),
            "--to",
            "claude-code",
            "--output",
            path_str(&out),
            "--cwd",
            &cwd,
        ],
    );
    let text = combined(&output);
    assert!(output.status.success());
    assert!(
        text.contains("fresh v4 UUID") && text.contains("conv-0001"),
        "the text output reports the fresh UUID and the ID it replaced"
    );
}

/// opencode refuses a session ID without the `ses` prefix, so converting an
/// AntiGravity conversation (a UUID ID) to OpenCode writes a fresh
/// opencode-format ID, reported as `generated` with the UUID it replaced; a
/// UUID `--session-id` is refused for OpenCode.
#[test]
fn test_r3_opencode_target_gets_a_reported_ses_id() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r3-opencode-ses-id");
    let source_id = conv.conversation_id.to_string();

    let out = env.out_dir("r3-opencode");
    let convert = |log: &mut FailureLog, label: &str, extra: &[&str]| {
        let mut args = vec![
            "--json",
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
            "--to",
            "opencode",
            "--output",
            path_str(&out),
        ];
        args.extend_from_slice(extra);
        env.ah(log, label, &args)
    };
    let output = convert(&mut log, "convert", &[]);
    assert!(output.status.success(), "conversion to opencode succeeds");
    let json = stdout_json(&output);
    let id = json[0]["session_id"].as_str().expect("session_id").to_string();
    let body = id.strip_prefix("ses_").unwrap_or_else(|| panic!("{id} starts with ses_"));
    assert_eq!(
        body.len(),
        26,
        "opencode's shape: 12 hex + 14 base62 ({id})"
    );
    assert!(body.bytes().all(|b| b.is_ascii_alphanumeric()), "{id}");
    assert_eq!(json[0]["fidelity"]["session_id_source"], "generated");
    assert_eq!(
        json[0]["identity"]["replaced_session_id"]["session_id"],
        source_id.as_str()
    );
    assert_eq!(
        json[0]["identity"]["replaced_session_id"]["source"],
        "metadata"
    );

    // The written database (named <session-id>.<ext>) carries the reported ID.
    let db = PathBuf::from(json[0]["output"].as_str().expect("output path"));
    assert_eq!(db.parent(), Some(out.as_path()));
    assert!(
        db.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&format!("{id}."))),
        "the output is named after {id}: {}",
        db.display()
    );
    let conn = rusqlite::Connection::open(&db).expect("open opencode.db");
    let stored: String = conn
        .query_row("SELECT id FROM session", [], |row| row.get(0))
        .expect("one session row");
    assert_eq!(stored, id);

    // A UUID --session-id would be refused by opencode, so ah refuses it.
    let output = convert(&mut log, "convert-uuid-flag", &["--session-id", &source_id]);
    assert!(
        !output.status.success() && combined(&output).contains("opencode session IDs are `ses_"),
        "a UUID --session-id is refused for opencode"
    );
}

/// R3 names a directory output `<session-id>.<ext>`, with the extension of
/// the format written. The OpenCode writer produces a SQLite store (opencode's
/// own is `opencode.db`), so the output is `<id>.db`, not `<id>.json`; under
/// the old `.json` name ah's own reader took the file for a legacy JSON
/// session and parsed nothing from it.
#[test]
fn test_r3_opencode_output_is_named_after_its_sqlite_store() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r3-opencode-db-name");

    let out = env.out_dir("r3-opencode-db");
    let output = env.ah(
        &mut log,
        "convert",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
            "--to",
            "opencode",
            "--output",
            path_str(&out),
        ],
    );
    assert!(output.status.success(), "conversion to opencode succeeds");
    let json = stdout_json(&output);
    let id = json[0]["session_id"].as_str().expect("session_id").to_string();
    let db = PathBuf::from(json[0]["output"].as_str().expect("output path"));
    assert_eq!(
        db,
        out.join(format!("{id}.db")),
        "the output is <session-id>.db"
    );
    let bytes = std::fs::read(&db).expect("read the written store");
    assert!(
        bytes.starts_with(b"SQLite format 3\0"),
        "{} is a SQLite database",
        db.display()
    );

    let cwd = json[0]["cwd"].as_str().expect("cwd").to_string();

    // ah's own OpenCode reader reads the written database back (opencode
    // message/part IDs and all). It takes the ses_ ID and the working
    // directory from the store's session row (R3, R4), so no --cwd is
    // needed, and keeps the ID: it fits the target.
    let back = env.out_dir("r3-opencode-read-back");
    let output = env.ah(
        &mut log,
        "read-back",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "opencode",
            path_str(&db),
            "--to",
            "opencode",
            "--output",
            path_str(&back),
        ],
    );
    assert!(
        output.status.success(),
        "the written opencode store reads back"
    );
    let json = stdout_json(&output);
    assert_eq!(json[0]["session_id"], id.as_str());
    assert_eq!(json[0]["fidelity"]["session_id_source"], "metadata");
    assert_eq!(json[0]["cwd"], cwd.as_str());
    assert_eq!(json[0]["fidelity"]["cwd_source"], "metadata");
    assert!(
        json[0]["fidelity"]["parsed_entry_count"]
            .as_u64()
            .is_some_and(|count| count > 0),
        "the read-back parses entries: {}",
        json[0]["fidelity"]
    );
}

/// Like OpenCode, the Goose writer produces a SQLite store (goose's own is
/// `sessions.db`), so a directory output is `<id>.db` (R3), not `<id>.jsonl`;
/// under the old `.jsonl` name ah's own reader took the file for a legacy
/// JSONL session.
#[test]
fn test_r3_goose_output_is_named_after_its_sqlite_store() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r3-goose-db-name");

    let out = env.out_dir("r3-goose-db");
    let output = env.ah(
        &mut log,
        "convert",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
            "--to",
            "goose",
            "--output",
            path_str(&out),
        ],
    );
    assert!(output.status.success(), "conversion to goose succeeds");
    let json = stdout_json(&output);
    let id = json[0]["session_id"].as_str().expect("session_id").to_string();
    let db = PathBuf::from(json[0]["output"].as_str().expect("output path"));
    assert_eq!(
        db,
        out.join(format!("{id}.db")),
        "the output is <session-id>.db"
    );
    let bytes = std::fs::read(&db).expect("read the written store");
    assert!(
        bytes.starts_with(b"SQLite format 3\0"),
        "{} is a SQLite database",
        db.display()
    );

    // ah's own Goose reader reads the written database back, with its
    // session ID and working directory.
    let back = env.out_dir("r3-goose-read-back");
    let output = env.ah(
        &mut log,
        "read-back",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "goose",
            path_str(&db),
            "--to",
            "goose",
            "--output",
            path_str(&back),
        ],
    );
    assert!(
        output.status.success(),
        "the written goose store reads back"
    );
    let json = stdout_json(&output);
    assert_eq!(json[0]["session_id"], id.as_str());
    assert_eq!(
        PathBuf::from(json[0]["output"].as_str().expect("output path")),
        back.join(format!("{id}.db"))
    );
    assert!(
        json[0]["fidelity"]["parsed_entry_count"]
            .as_u64()
            .is_some_and(|count| count > 0),
        "the read-back parses entries: {}",
        json[0]["fidelity"]
    );
}

/// An OpenCode SQLite source converts to Claude Code without `--cwd`: the
/// working directory is the one its `session` row records (R4), and its
/// `ses_` ID, which Claude Code (UUIDs) cannot keep, is replaced and reported
/// as the replaced metadata ID (R3), not the store's file name. A store with
/// several sessions converts the most recently updated one and says so.
#[test]
fn test_r4_opencode_source_converts_to_claude_with_its_rows_directory() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r4-opencode-source-to-claude");

    // An opencode store, written by ah from the synthetic conversation, and
    // renamed to opencode's own store name (which names no session).
    let staged = env.out_dir("r4-opencode-staged");
    let output = env.ah(
        &mut log,
        "to-opencode",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            path_str(&conv.transcript_full_path),
            "--to",
            "opencode",
            "--output",
            path_str(&staged),
        ],
    );
    assert!(output.status.success(), "conversion to opencode succeeds");
    let json = stdout_json(&output);
    let ses_id = json[0]["session_id"].as_str().expect("session_id").to_string();
    let cwd = json[0]["cwd"].as_str().expect("cwd").to_string();
    let store_dir = env.out_dir("r4-opencode-store");
    let store = store_dir.join("opencode.db");
    std::fs::rename(json[0]["output"].as_str().expect("output path"), &store)
        .expect("rename the store");

    let convert_to_claude = |log: &mut FailureLog, label: &str| {
        let out = env.out_dir(&format!("r4-opencode-{label}"));
        let output = env.ah(
            log,
            label,
            &[
                "--json",
                "session-file",
                "convert",
                "--from",
                "opencode",
                path_str(&store),
                "--to",
                "claude-code",
                "--output",
                path_str(&out),
            ],
        );
        (output, out)
    };

    let (output, out) = convert_to_claude(&mut log, "to-claude");
    assert!(
        output.status.success(),
        "an opencode source converts to claude-code without --cwd"
    );
    let json = stdout_json(&output);
    assert_eq!(json[0]["cwd"], cwd.as_str());
    assert_eq!(json[0]["fidelity"]["cwd_source"], "metadata");
    assert_eq!(json[0]["fidelity"]["session_id_source"], "generated");
    assert_eq!(
        json[0]["identity"]["replaced_session_id"]["session_id"],
        ses_id.as_str(),
        "the replaced ID is the session row's, not the store's file name"
    );
    assert_eq!(
        json[0]["identity"]["replaced_session_id"]["source"],
        "metadata"
    );
    let new_id = json[0]["session_id"].as_str().expect("session_id").to_string();
    let (_, records) = single_converted(&out);
    assert!(records.iter().all(|r| r["sessionId"] == new_id.as_str()));
    assert!(records.iter().all(|r| r["cwd"] == cwd.as_str()));
    assert!(
        !combined(&output).contains("using the most recently updated one"),
        "a one-session store needs no selection warning"
    );

    // A second, older session in the store: the newest is still the one
    // converted, and the command says which it took.
    {
        let conn = rusqlite::Connection::open(&store).expect("open the store");
        conn.execute(
            "INSERT INTO session (id, directory, time_created, time_updated) \
             VALUES ('ses_00000000000000000000000000', '/nonexistent/older', 0, 0)",
            [],
        )
        .expect("insert an older session");
    }
    let (output, _) = convert_to_claude(&mut log, "to-claude-multi");
    assert!(output.status.success(), "a multi-session store converts");
    let json = stdout_json(&output);
    assert_eq!(json[0]["cwd"], cwd.as_str());
    assert_eq!(
        json[0]["identity"]["replaced_session_id"]["session_id"],
        ses_id.as_str()
    );
    assert!(
        combined(&output).contains(&format!(
            "holds 2 sessions; using the most recently updated one, {ses_id}"
        )),
        "the selection is reported"
    );
}

/// `--cwd` wins over the recorded workspace; a `--cwd` that does not exist
/// is refused unless `--allow-missing-cwd`.
#[test]
fn test_r4_cwd_flag_overrides_workspace_and_must_exist() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r4-cwd-flag");
    let other = env.root.join("chosen-cwd");
    std::fs::create_dir_all(&other).expect("create cwd");

    let out = env.out_dir("r4-flag");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-cwd-flag",
        path_str(&conv.transcript_full_path),
        &out,
        &["--cwd", path_str(&other)],
    );
    assert!(output.status.success());
    let json = stdout_json(&output);
    assert_eq!(json[0]["cwd"], path_str(&other));
    assert_eq!(json[0]["fidelity"]["cwd_source"], "flag");
    let (_, records) = single_converted(&out);
    assert!(records.iter().all(|r| r["cwd"] == path_str(&other)));

    // Two recorded workspaces are resolved by --cwd.
    let multi = env.conversation(AgyConversationSpec::new().with_workspaces(2));
    let out = env.out_dir("r4-multi-flag");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-two-workspaces-with-flag",
        path_str(&multi.transcript_full_path),
        &out,
        &["--cwd", path_str(&multi.workspaces[1])],
    );
    assert!(
        output.status.success(),
        "--cwd chooses among recorded workspaces"
    );
    assert_eq!(
        stdout_json(&output)[0]["cwd"],
        path_str(&multi.workspaces[1])
    );

    let gone = env.root.join("no-such-dir");
    let out = env.out_dir("r4-missing-flag");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-missing-cwd-flag",
        path_str(&conv.transcript_full_path),
        &out,
        &["--cwd", path_str(&gone)],
    );
    assert!(
        !output.status.success()
            && combined(&output).contains(path_str(&gone))
            && combined(&output).contains("--allow-missing-cwd"),
        "a missing --cwd is refused, naming it and --allow-missing-cwd"
    );
    assert!(jsonl_files(&out).is_empty());
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-missing-cwd-flag-allowed",
        path_str(&conv.transcript_full_path),
        &out,
        &["--cwd", path_str(&gone), "--allow-missing-cwd"],
    );
    assert!(output.status.success(), "--allow-missing-cwd accepts it");
    assert_eq!(stdout_json(&output)[0]["identity"]["cwd_exists"], false);
}

/// A workspace URI with percent-encoded characters (space, `%`, `#`,
/// non-ASCII) decodes to the real directory.
#[test]
fn test_r4_percent_encoded_workspace_uri_is_decoded() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r4-percent-encoded");
    let workspace = env.root.join("work spaces").join("café #1 100%");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let workspace = canonical(&workspace);
    let conv =
        env.conversation(AgyConversationSpec::new().with_workspace_paths(vec![workspace.clone()]));
    let uri = file_uri(&workspace);
    assert!(
        uri.contains("%20") && uri.contains("%25") && uri.contains("%23") && uri.contains("%C3%A9"),
        "the fixture records the percent-encoded URI {uri}"
    );

    let out = env.out_dir("r4-percent");
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-percent-encoded",
        path_str(&conv.transcript_full_path),
        &out,
        &[],
    );
    assert!(output.status.success(), "conversion succeeds");
    assert_eq!(stdout_json(&output)[0]["cwd"], path_str(&workspace));
    let (_, records) = single_converted(&out);
    assert!(records.iter().all(|r| r["cwd"] == path_str(&workspace)));
}

/// The R8 fidelity fields are in the JSON and the text results: event
/// counts, lossy input, ID and cwd sources, the tool-name note with the
/// source's own tool names, and the live-state report (checked since M4;
/// before, it said "not checked" rather than pretending nothing is live).
#[test]
fn test_r8_fidelity_fields_in_text_and_json() {
    let env = MigrationEnv::new();
    // The lossy transcript and its store: the store is read (it is
    // complete, and the transcript fills what it lost), so the input is not
    // lossy, and the store's metadata names the session and its cwd.
    let conv = env.conversation(AgyConversationSpec::new().without_transcript_full());
    let mut log = FailureLog::new(SUITE, "r8-fidelity");
    let input = conv.id();

    let out = env.out_dir("r8-json");
    let output = convert_to_claude(&env, &mut log, "convert-json", &input, &out, &[]);
    assert!(
        output.status.success(),
        "conversion of the store beside the lossy transcript succeeds"
    );
    let fidelity = &stdout_json(&output)[0]["fidelity"];
    assert!(fidelity["parsed_entry_count"].as_u64().unwrap_or(0) > 0);
    assert!(fidelity["parsed_event_count"].as_u64().unwrap_or(0) > 0);
    assert_eq!(fidelity["skipped_line_count"], 0);
    assert_eq!(fidelity["lossy_input"], false);
    assert_eq!(fidelity["session_id_source"], "metadata");
    assert_eq!(fidelity["cwd_source"], "metadata");
    assert_eq!(fidelity["tool_names"], "source");
    assert!(
        fidelity["tool_names_note"]
            .as_str()
            .unwrap_or_default()
            .contains("source agent")
    );
    let names = fidelity["source_tool_names"].as_array().expect("tool names");
    for name in ["run_command", "schedule"] {
        assert!(
            names.iter().any(|n| n == name),
            "{name} listed as a source tool name"
        );
    }
    // M4: live state is checked for an AntiGravity source (it was null,
    // "not checked", until then).
    let live = fidelity["live_state"].as_array().expect("live state is checked");
    assert_eq!(
        live.len(),
        3,
        "the running cron, one-shot and command: {live:?}"
    );

    let out = env.out_dir("r8-text");
    let output = env.ah(
        &mut log,
        "convert-text",
        &[
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            &input,
            "--to",
            "claude-code",
            "--output",
            path_str(&out),
        ],
    );
    let text = combined(&output);
    assert!(output.status.success());
    for needle in [
        "Session ID:",
        "(from metadata)",
        "CWD:",
        "parsed entries",
        "line(s) skipped",
        "source agent's tool names",
        "run_command",
        "Live state:",
        "3 item(s)",
    ] {
        assert!(text.contains(needle), "text output lacks {needle:?}");
    }
    assert!(
        text.contains("Lossy input: no"),
        "the store is no lossy input: {text}"
    );

    // The lossy transcript alone: lossy in JSON and text. Only the store
    // records the cwd, so it is passed.
    let lossy =
        env.conversation(AgyConversationSpec::new().without_transcript_full().without_database());
    let cwd = env.root.join("r8-lossy-cwd");
    std::fs::create_dir_all(&cwd).expect("create cwd");
    let out = env.out_dir("r8-lossy-json");
    let lossy_id = lossy.id();
    let output = convert_to_claude(
        &env,
        &mut log,
        "convert-lossy-json",
        &lossy_id,
        &out,
        &["--cwd", path_str(&cwd)],
    );
    assert!(
        output.status.success(),
        "conversion of the lossy transcript succeeds"
    );
    let fidelity = &stdout_json(&output)[0]["fidelity"];
    assert_eq!(fidelity["lossy_input"], true);
    assert_eq!(fidelity["cwd_source"], "flag");
    assert!(fidelity["parsed_event_count"].as_u64().unwrap_or(0) > 0);
    let out = env.out_dir("r8-lossy-text");
    let output = env.ah(
        &mut log,
        "convert-lossy-text",
        &[
            "session-file",
            "convert",
            "--from",
            "anti-gravity",
            &lossy_id,
            "--to",
            "claude-code",
            "--output",
            path_str(&out),
            "--cwd",
            path_str(&cwd),
        ],
    );
    let text = combined(&output);
    assert!(output.status.success());
    assert!(
        text.contains("Lossy input: yes"),
        "text output lacks the lossy input: {text}"
    );
}

/// When R2 refuses a file, the AntiGravity hint resolves the conversation
/// through every root, including `--agy-data-dir`.
#[test]
fn test_r2_refusal_hint_honors_agy_data_dir() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r2-hint-agy-data-dir");
    let extra = env.root.join("hint-root");
    let conv =
        env.conversation(AgyConversationSpec::new().with_layout(AgyLayout::Root(extra.clone())));
    // A copy of the database under a name resolution does not recognize, so
    // the input reaches the sniff and is refused as SQLite.
    let misnamed = env.root.join(format!("{}.jsonl", conv.id()));
    std::fs::copy(&conv.db_path, &misnamed).expect("copy database");
    let transcript = canonical(&conv.transcript_full_path);
    let args = |extra_args: &[&'static str]| {
        let mut args = vec![
            "session-file".to_string(),
            "inspect".to_string(),
            "--agent".to_string(),
            "anti-gravity".to_string(),
            path_str(&misnamed).to_string(),
        ];
        args.extend(extra_args.iter().map(|arg| arg.to_string()));
        args
    };

    let without = args(&[]);
    let without: Vec<&str> = without.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "inspect-without-flag", &without);
    assert!(!output.status.success() && combined(&output).contains("SQLite"));
    assert!(
        !combined(&output).contains(path_str(&transcript)),
        "negative control: without --agy-data-dir the transcript is not found"
    );

    let mut with = args(&[]);
    with.push("--agy-data-dir".to_string());
    with.push(path_str(&extra).to_string());
    let with: Vec<&str> = with.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "inspect-with-flag", &with);
    let text = combined(&output);
    assert!(
        !output.status.success() && text.contains("SQLite"),
        "still refused"
    );
    assert!(
        text.contains(path_str(&transcript)),
        "the hint names the transcript under the --agy-data-dir root"
    );
}

// ---------------------------------------------------------------------------
// R5 — `ah session migrate` beyond the traps (M3)
// ---------------------------------------------------------------------------

/// `ah [--json] session migrate <source> --to claude-code <extra>`.
fn migrate(
    env: &MigrationEnv,
    log: &mut FailureLog,
    label: &str,
    json: bool,
    source: &str,
    extra: &[&str],
) -> Output {
    let mut args = Vec::new();
    if json {
        args.push("--json");
    }
    args.extend_from_slice(&["session", "migrate", source, "--to", "claude-code"]);
    args.extend_from_slice(extra);
    env.ah(log, label, &args)
}

/// Every file under `dir`, recursively (empty when `dir` does not exist).
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// `--dry-run` prints the path the session would be installed at and the
/// resume command, and leaves the Claude Code store untouched; a real run
/// afterwards installs exactly there.
#[test]
fn test_migrate_dry_run_writes_nothing() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "migrate-dry-run");
    let id = conv.id();
    let installed = env
        .claude_config_dir
        .join("projects")
        .join(claude_project_slug(&conv.workspaces[0]))
        .join(format!("{id}.jsonl"));
    let before = files_under(&env.claude_config_dir);

    let output = migrate(&env, &mut log, "dry-run", false, &id, &["--dry-run"]);
    let text = combined(&output);
    assert!(output.status.success(), "a dry run succeeds");
    assert!(
        text.contains(path_str(&installed)),
        "the dry run prints the path it would install at"
    );
    assert!(
        text.contains(&format!("claude --resume {id}")),
        "the dry run prints the resume command"
    );
    assert!(text.contains("nothing was written"), "the dry run says so");
    assert_eq!(
        files_under(&env.claude_config_dir),
        before,
        "a dry run writes nothing into the store"
    );
    assert!(!env.claude_config_dir.join("projects").exists());

    let output = migrate(&env, &mut log, "dry-run-json", true, &id, &["--dry-run"]);
    assert!(output.status.success(), "a JSON dry run succeeds");
    let json = stdout_json(&output);
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["installed"], false);
    assert_eq!(json["installed_path"], path_str(&installed));
    assert!(!installed.exists(), "still nothing written");

    let output = migrate(&env, &mut log, "real-run", false, &id, &[]);
    assert!(output.status.success(), "the real run succeeds");
    assert_eq!(
        files_under(&env.claude_config_dir),
        vec![installed.clone()],
        "the real run installs exactly the planned file and nothing else"
    );
}

/// An ID already in the store, in any project directory, is refused
/// (Claude Code resolves `--resume <id>` across projects), with the
/// existing path named and `--session-id` suggested; a dry run refuses too.
/// `--session-id` installs the copy under the new ID.
#[test]
fn test_migrate_refuses_existing_id_anywhere_and_session_id_escapes() {
    let env = MigrationEnv::new();
    // No live state, so the resume command carries no re-arm prompt.
    let conv = env.conversation(AgyConversationSpec::new().without_live_state());
    let mut log = FailureLog::new(SUITE, "migrate-existing-id");
    let id = conv.id();
    let projects = env.claude_config_dir.join("projects");
    let elsewhere = projects.join("-some-other-project").join(format!("{id}.jsonl"));
    std::fs::create_dir_all(elsewhere.parent().unwrap()).expect("create other project");
    std::fs::write(&elsewhere, b"existing\n").expect("write existing session");
    let slug_dir = projects.join(claude_project_slug(&conv.workspaces[0]));

    for (label, extra) in [
        ("refused", &[][..]),
        ("refused-dry-run", &["--dry-run"][..]),
    ] {
        let output = migrate(&env, &mut log, label, false, &id, extra);
        let text = combined(&output);
        assert!(
            !output.status.success(),
            "{label}: an existing ID is refused"
        );
        assert!(
            text.contains("--session-id"),
            "{label}: suggests --session-id"
        );
        assert!(
            text.contains(path_str(&elsewhere)),
            "{label}: names the existing session"
        );
        assert!(!slug_dir.exists(), "{label}: nothing installed");
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"existing\n");
    }

    let new_id = "0b8f3f6e-5d1c-4f3a-9e7b-2c4d6e8fa0b1";
    let output = migrate(
        &env,
        &mut log,
        "escaped",
        true,
        &id,
        &["--session-id", new_id],
    );
    assert!(
        output.status.success(),
        "--session-id installs under a new ID"
    );
    let installed = slug_dir.join(format!("{new_id}.jsonl"));
    assert!(installed.is_file(), "installed at {}", installed.display());
    let json = stdout_json(&output);
    assert_eq!(json["session_id"], new_id);
    assert_eq!(json["identity"]["session_id_source"], "flag");
    assert!(
        json["resume_command"]
            .as_str()
            .unwrap()
            .ends_with(&format!("claude --resume {new_id}"))
    );
    let records = claude_records(&installed);
    assert!(!records.is_empty());
    assert!(records.iter().all(|r| r["sessionId"] == new_id));
    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"existing\n");
}

/// `--target-version` is stamped without consulting `claude` at all (it
/// works with no `claude` on `PATH`); without it, a missing or failing
/// `claude` fails the command naming `--target-version`, for `migrate`,
/// `session-file convert` and `session export` alike, and nothing is
/// installed.
#[test]
fn test_r5_missing_or_failing_claude_names_target_version() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r5-claude-version-errors");
    let id = conv.id();
    // A PATH with no `claude`: an empty directory plus the system dirs.
    let empty_bin = env.root.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).expect("create empty bin");
    for dir in ["/usr/bin", "/bin"] {
        assert!(
            !Path::new(dir).join("claude").exists(),
            "precondition: no claude in {dir}"
        );
    }
    let no_claude_path = format!("{}:/usr/bin:/bin", empty_bin.display());
    // A `claude` that fails.
    let failing_bin = env.root.join("failing-bin");
    std::fs::create_dir_all(&failing_bin).expect("create failing bin");
    let failing = failing_bin.join("claude");
    std::fs::write(
        &failing,
        "#!/bin/sh\necho 'claude: broken install' >&2\nexit 2\n",
    )
    .expect("write failing claude");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755))
            .expect("make failing claude executable");
    }
    let failing_path = format!("{}:/usr/bin:/bin", failing_bin.display());
    let projects = env.claude_config_dir.join("projects");
    let out = env.out_dir("r5-convert");

    for (label, path, needle) in [
        ("missing", &no_claude_path, "not found on PATH"),
        ("failing", &failing_path, "broken install"),
    ] {
        let output = env.ah_with_path(
            &mut log,
            &format!("migrate-{label}"),
            &["session", "migrate", &id, "--to", "claude-code"],
            path,
        );
        let text = combined(&output);
        assert!(!output.status.success(), "{label}: migrate fails");
        assert!(
            text.contains("--target-version"),
            "{label}: names --target-version"
        );
        assert!(text.contains(needle), "{label}: says why ({needle})");
        assert!(!projects.exists(), "{label}: nothing installed");

        let output = env.ah_with_path(
            &mut log,
            &format!("convert-{label}"),
            &[
                "session-file",
                "convert",
                path_str(&conv.transcript_full_path),
                "--to",
                "claude-code",
                "--output",
                path_str(&out),
            ],
            path,
        );
        assert!(!output.status.success(), "{label}: convert fails");
        assert!(combined(&output).contains("--target-version"));
        assert!(
            jsonl_files(&out).is_empty(),
            "{label}: convert wrote nothing"
        );
    }

    let output = env.ah_with_path(
        &mut log,
        "migrate-flag-without-claude",
        &[
            "--json",
            "session",
            "migrate",
            &id,
            "--to",
            "claude-code",
            "--target-version",
            "2.1.5",
        ],
        &no_claude_path,
    );
    assert!(
        output.status.success(),
        "--target-version needs no installed claude"
    );
    let json = stdout_json(&output);
    assert_eq!(json["target_version"]["version"], "2.1.5");
    assert_eq!(json["target_version"]["source"], "flag");
    let installed = PathBuf::from(json["installed_path"].as_str().unwrap());
    let records = claude_records(&installed);
    assert!(!records.is_empty());
    assert!(records.iter().all(|r| r["version"] == "2.1.5"));
}

/// A converted Codex session records the `cli_version` of the installed
/// `codex` (the first on `PATH`), or `--target-version`; with neither it
/// fails naming `--target-version`. The retired `0.1.0` placeholder is never
/// stamped (R5).
#[test]
fn test_r5_codex_target_is_stamped_with_the_installed_codex_version() {
    const FAKE_CODEX_VERSION: &str = "0.199.0";
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r5-codex-version");
    let codex_bin = env.root.join("codex-bin");
    std::fs::create_dir_all(&codex_bin).expect("create codex bin");
    let codex = codex_bin.join("codex");
    std::fs::write(
        &codex,
        format!("#!/bin/sh\necho 'codex-cli {FAKE_CODEX_VERSION}'\n"),
    )
    .expect("write stand-in codex");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755))
            .expect("make stand-in codex executable");
    }
    let empty_bin = env.root.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).expect("create empty bin");
    for dir in ["/usr/bin", "/bin"] {
        assert!(
            !Path::new(dir).join("codex").exists(),
            "precondition: no codex in {dir}"
        );
    }
    let cli_version = |file: &Path| -> String {
        let text = std::fs::read_to_string(file).expect("read rollout");
        let header: Value =
            serde_json::from_str(text.lines().next().expect("a header")).expect("JSON header");
        assert_eq!(header["type"], "session_meta");
        header["payload"]["cli_version"].as_str().expect("cli_version").to_string()
    };
    let convert = |log: &mut FailureLog, label: &str, path: &str, extra: &[&str]| {
        let out = env.out_dir(&format!("r5-codex-{label}"));
        let mut args = vec![
            "--json",
            "session-file",
            "convert",
            path_str(&conv.transcript_full_path),
            "--to",
            "codex",
            "--output",
            path_str(&out),
        ];
        args.extend_from_slice(extra);
        let output = env.ah_with_path(log, label, &args, path);
        (output, out)
    };

    let codex_path = format!("{}:/usr/bin:/bin", codex_bin.display());
    let (output, _) = convert(&mut log, "installed", &codex_path, &[]);
    assert!(output.status.success(), "convert with an installed codex");
    let json = stdout_json(&output);
    assert_eq!(json[0]["target_version"]["version"], FAKE_CODEX_VERSION);
    assert_eq!(json[0]["target_version"]["source"], "installed");
    let rollout = PathBuf::from(json[0]["output"].as_str().expect("output path"));
    assert_eq!(cli_version(&rollout), FAKE_CODEX_VERSION);
    let text = std::fs::read_to_string(&rollout).expect("read rollout");
    assert!(!text.contains("\"0.1.0\""), "no placeholder version");

    let no_codex_path = format!("{}:/usr/bin:/bin", empty_bin.display());
    let (output, out) = convert(&mut log, "missing", &no_codex_path, &[]);
    assert!(!output.status.success(), "convert without codex fails");
    let text = combined(&output);
    assert!(text.contains("--target-version"), "names --target-version");
    assert!(text.contains("not found on PATH"), "says why");
    assert_eq!(
        std::fs::read_dir(&out).expect("read out").count(),
        0,
        "nothing written"
    );

    let (output, _) = convert(
        &mut log,
        "flag",
        &no_codex_path,
        &["--target-version", "0.128.0"],
    );
    assert!(output.status.success(), "--target-version needs no codex");
    let json = stdout_json(&output);
    assert_eq!(json[0]["target_version"]["source"], "flag");
    let rollout = PathBuf::from(json[0]["output"].as_str().expect("output path"));
    assert_eq!(cli_version(&rollout), "0.128.0");
}

/// The printed resume command is a correct POSIX shell command for a
/// working directory with spaces, a single quote and `$`: it splits into
/// `cd <cwd> && claude --resume <id>`, and its `cd` part really enters the
/// directory when a shell runs it.
#[test]
fn test_r5_resume_command_is_shell_quoted() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r5-resume-quoting");
    let workspace = env.root.join("it's a $HOME dir").join("with  spaces");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let workspace = canonical(&workspace);
    // No live state, so the resume command carries no re-arm prompt
    // (`test_r7_resume_command_carries_the_quoted_rearm_prompt` covers it).
    let conv = env.conversation(
        AgyConversationSpec::new()
            .with_workspace_paths(vec![workspace.clone()])
            .without_live_state(),
    );
    let id = conv.id();

    let output = migrate(&env, &mut log, "migrate", true, &id, &[]);
    assert!(output.status.success(), "migrate succeeds");
    let json = stdout_json(&output);
    let command = json["resume_command"].as_str().expect("resume_command").to_string();
    log.note(&format!("resume command: {command}"));
    assert_eq!(
        shell_words::split(&command).expect("the command parses as shell words"),
        vec![
            "cd".to_string(),
            path_str(&workspace).to_string(),
            "&&".to_string(),
            "claude".to_string(),
            "--resume".to_string(),
            id.clone(),
        ]
    );
    // Run the `cd` part in a real shell; `pwd -P` stands in for `claude`.
    let cd_part = command
        .strip_suffix(&format!(" && claude --resume {id}"))
        .expect("the command ends with the claude invocation");
    let shell = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{cd_part} && pwd -P"))
        .current_dir(&env.unrelated_cwd)
        .output()
        .expect("run /bin/sh");
    log.output("sh-cd", &shell);
    assert!(shell.status.success(), "the cd part runs");
    assert_eq!(
        String::from_utf8_lossy(&shell.stdout).trim_end_matches('\n'),
        path_str(&workspace)
    );
    // The text output prints the same command.
    let output = migrate(
        &env,
        &mut log,
        "dry-run-text",
        false,
        &id,
        &[
            "--dry-run",
            "--session-id",
            "5e0a6a7c-3c39-4f0e-8a51-0d7c7b9e2f11",
        ],
    );
    assert!(output.status.success());
    assert!(combined(&output).contains(&format!(
        "cd '{}' && claude --resume 5e0a6a7c-3c39-4f0e-8a51-0d7c7b9e2f11",
        path_str(&workspace).replace('\'', r"'\''")
    )));
}

/// A `--cwd` given through a symlink is installed under the slug of its
/// canonical target, which is what Claude Code's working directory reports,
/// and the resume command enters the canonical directory.
#[test]
fn test_r5_symlinked_cwd_is_canonicalized() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r5-symlinked-cwd");
    let real = env.root.join("real.workspace");
    std::fs::create_dir_all(&real).expect("create real workspace");
    let real = canonical(&real);
    let link = env.root.join("linked_workspace");
    std::os::unix::fs::symlink(&real, &link).expect("symlink workspace");

    let output = migrate(
        &env,
        &mut log,
        "migrate",
        true,
        &conv.id(),
        &["--cwd", path_str(&link)],
    );
    assert!(output.status.success(), "migrate succeeds");
    let json = stdout_json(&output);
    let expected = env
        .claude_config_dir
        .join("projects")
        .join(claude_project_slug(&real))
        .join(format!("{}.jsonl", conv.id()));
    assert_eq!(json["installed_path"], path_str(&expected));
    assert!(expected.is_file());
    assert!(
        json["resume_command"]
            .as_str()
            .unwrap()
            .starts_with(&format!("cd '{}' ", path_str(&real)))
    );
}

/// The JSON result carries what the text result prints: the installed path
/// (also as `output`), the resume command, the stamped version and where it
/// came from, the identity and R8 fidelity fields, and (since M4) the
/// checked live state and live source of a conversation with no live work:
/// an empty list, no re-arm prompt, not live.
#[test]
fn test_r5_migrate_json_result() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new().without_live_state());
    let mut log = FailureLog::new(SUITE, "r5-json");
    let id = conv.id();
    let workspace = &conv.workspaces[0];

    let output = migrate(&env, &mut log, "migrate-json", true, &id, &[]);
    assert!(output.status.success(), "migrate succeeds");
    let json = stdout_json(&output);
    let installed = env
        .claude_config_dir
        .join("projects")
        .join(claude_project_slug(workspace))
        .join(format!("{id}.jsonl"));
    assert_eq!(json["dry_run"], false);
    assert_eq!(json["installed"], true);
    assert_eq!(json["installed_path"], path_str(&installed));
    assert_eq!(json["output"], path_str(&installed));
    assert_eq!(
        json["resume_command"],
        format!("cd '{}' && claude --resume {id}", path_str(workspace))
    );
    assert_eq!(json["from"], "anti-gravity");
    assert_eq!(json["to"], "claude-code");
    assert_eq!(json["session_id"], id.as_str());
    assert_eq!(json["cwd"], path_str(workspace));
    assert_eq!(json["identity"]["session_id_source"], "metadata");
    assert_eq!(json["identity"]["cwd_source"], "metadata");
    assert_eq!(json["target_version"]["version"], FAKE_CLAUDE_VERSION);
    assert_eq!(json["target_version"]["source"], "installed");
    assert_eq!(
        json["target_version"]["binary"],
        path_str(&env.fake_bin.join("claude"))
    );
    let fidelity = &json["fidelity"];
    assert!(fidelity["parsed_event_count"].as_u64().unwrap() > 0);
    assert_eq!(fidelity["lossy_input"], false);
    assert_eq!(fidelity["tool_names"], "source");
    assert_eq!(
        fidelity["live_state"],
        serde_json::json!([]),
        "live state: checked, nothing live"
    );
    assert!(json["rearm_prompt"].is_null(), "nothing to re-arm or drop");
    assert_eq!(json["live_source"]["live"], false, "live source: checked");
    assert!(installed.is_file());

    // The text result prints the same facts.
    let output = migrate(
        &env,
        &mut log,
        "migrate-text",
        false,
        &id,
        &[
            "--dry-run",
            "--session-id",
            "9d2b1e4a-7c3f-4b8e-a1d0-6f5e4c3b2a19",
        ],
    );
    let text = combined(&output);
    assert!(output.status.success());
    for needle in [
        FAKE_CLAUDE_VERSION,
        "Session ID:",
        "CWD:",
        "Lossy input:",
        "Tool names:",
        "Live state:",
        "Live source:",
        "Resume with",
    ] {
        assert!(text.contains(needle), "the text result has {needle}");
    }
}

/// `--verify` reports what `claude` itself does: a `claude` that does not
/// find the session ("No conversation found", exit 1) fails the migration,
/// which installs nothing, in a real run and in a dry run. Runs without the
/// real `claude` (the stand-in answers `--version` like it).
#[test]
fn test_r5_verify_fails_when_claude_does_not_find_the_session() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r5-verify-not-found");
    let id = conv.id();
    std::fs::write(
        env.fake_bin.join("claude"),
        format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo '{FAKE_CLAUDE_VERSION} (Claude Code)'; exit 0;; \
             --help) echo '  --settings <file-or-json>  Settings'; exit 0;; esac\n\
             echo \"No conversation found with session ID: x\" >&2\nexit 1\n"
        ),
    )
    .expect("write stand-in claude");
    for (label, extra) in [
        ("real", vec!["--verify"]),
        ("dry-run", vec!["--verify", "--dry-run"]),
    ] {
        let output = migrate(&env, &mut log, label, false, &id, &extra);
        let text = combined(&output);
        assert!(
            !output.status.success(),
            "{label}: verification fails: {text}"
        );
        assert!(
            text.contains("--verify failed"),
            "{label}: names the flag: {text}"
        );
        assert!(
            text.contains("No conversation found"),
            "{label}: says why: {text}"
        );
        assert!(text.contains("Nothing was installed"), "{label}: {text}");
        assert!(
            files_under(&env.claude_config_dir).is_empty(),
            "{label}: nothing installed or written to the store"
        );
    }
}

// ---------------------------------------------------------------------------
// The real `claude` (M5): --verify and the end-to-end resume
// ---------------------------------------------------------------------------

/// Set to `1` to turn the "no `claude` on PATH" skip into a failure.
const REQUIRE_REAL_CLAUDE_ENV: &str = "AH_TEST_REQUIRE_REAL_CLAUDE";

/// The real `claude` on the test's `PATH`, or `None` after a visible skip
/// (printed, and recorded through `ci-skip-tracker`).
fn real_claude_or_skip(test: &str) -> Option<PathBuf> {
    // Administrator-managed Claude Code settings cannot be switched off and
    // could route the real `claude` away from the loopback mock; such a host
    // skips rather than risk it (`--verify` refuses there for the same reason).
    let obstacle = match (
        which::which("claude"),
        ah_agents::claude_code::session_verify::managed_settings_obstacle(),
    ) {
        (Ok(path), None) => return Some(path),
        (Err(_), _) => "the real `claude` (Claude Code) is not on PATH; this test runs it against \
                        a local mock and needs it installed"
            .to_string(),
        (Ok(_), Some(obstacle)) => format!(
            "{obstacle}, which could route the real `claude` away from the local mock, so it is \
             not run here"
        ),
    };
    let reason = format!(
        "SKIPPED {test}: {obstacle}. Set {REQUIRE_REAL_CLAUDE_ENV}=1 to make this a failure."
    );
    assert!(
        std::env::var(REQUIRE_REAL_CLAUDE_ENV).as_deref() != Ok("1"),
        "{reason}"
    );
    // Printed (nextest shows a passing test's stderr with --no-capture or on
    // failure; the record below is what CI lists).
    let _ = std::io::Write::write_all(
        &mut std::io::stderr().lock(),
        format!("{reason}\n").as_bytes(),
    );
    ci_skip_tracker::record_skipped_test(test, &reason);
    None
}

/// `PATH` for `ah` with the real `claude` first, so the installed version is
/// the real one and `--verify` runs it.
fn path_with(claude: &Path, rest: &str) -> String {
    format!(
        "{}:{rest}",
        claude.parent().expect("claude has a directory").display()
    )
}

/// `--verify` with the real `claude`: it resumes the session and sends its
/// first and last message to ah's loopback endpoint, so the migration is
/// verified and installed (in a dry run: verified, nothing installed). The
/// operator's store gets only the installed file: the verification runs from
/// a temporary copy.
#[test]
fn test_r5_verify_with_real_claude_passes_and_installs() {
    let Some(claude) = real_claude_or_skip("test_r5_verify_with_real_claude_passes_and_installs")
    else {
        return;
    };
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r5-verify-real");
    let id = conv.id();
    let path = path_with(&claude, "/usr/bin:/bin");

    let output = env.ah_with_path(
        &mut log,
        "dry-run",
        &[
            "--json",
            "session",
            "migrate",
            &id,
            "--to",
            "claude-code",
            "--verify",
            "--dry-run",
        ],
        &path,
    );
    assert!(
        output.status.success(),
        "dry run verifies: {}",
        combined(&output)
    );
    let json = stdout_json(&output);
    assert_eq!(json["installed"], false);
    assert_eq!(json["verification"]["verified"], true);
    assert!(
        files_under(&env.claude_config_dir).is_empty(),
        "a verified dry run writes nothing to the store (not even claude's own state)"
    );

    let output = env.ah_with_path(
        &mut log,
        "real",
        &[
            "--json",
            "session",
            "migrate",
            &id,
            "--to",
            "claude-code",
            "--verify",
        ],
        &path,
    );
    assert!(
        output.status.success(),
        "verifies and installs: {}",
        combined(&output)
    );
    let json = stdout_json(&output);
    let verification = &json["verification"];
    assert_eq!(verification["verified"], true);
    assert_eq!(json["installed"], true);
    assert_eq!(
        verification["claude_binary"],
        claude.display().to_string(),
        "the first claude on PATH, the one the resume command runs"
    );
    assert!(
        verification["markers"]["first_message"]
            .as_str()
            .is_some_and(|marker| marker.contains(&conv.first_user_marker)),
        "vacuity guard: the first message required is the fixture's first user message: \
         {verification}"
    );
    let history = verification["loaded"]["history_messages"].as_u64().unwrap_or(0);
    assert!(
        history >= 4,
        "claude resumed with the converted history: {verification}"
    );
    let command: Vec<&str> = verification["command"]
        .as_array()
        .expect("command is a list")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for arg in [
        "-p",
        "--resume",
        id.as_str(),
        "--fork-session",
        "--no-session-persistence",
    ] {
        assert!(command.contains(&arg), "{arg} in {command:?}");
    }
    let installed = PathBuf::from(json["installed_path"].as_str().expect("installed_path"));
    assert_eq!(files_under(&env.claude_config_dir), vec![installed]);

    let output = env.ah_with_path(
        &mut log,
        "text",
        &[
            "session",
            "migrate",
            &id,
            "--to",
            "claude-code",
            "--verify",
            "--dry-run",
            "--session-id",
            "5e6f7a8b-9c0d-4e1f-8a2b-3c4d5e6f7a8b",
        ],
        &path,
    );
    let text = combined(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Verified:") && text.contains("yes:"),
        "{text}"
    );
    assert!(text.contains("nothing was sent to a model"), "{text}");
}

/// `--verify` judges the real `claude`'s behavior, not its exit status: a
/// stand-in that drops the first line of the session copy and then runs the
/// real `claude` makes it resume the rest and exit 0 (Claude Code 2.1.300
/// does), and the verification still fails naming the missing first
/// message, installing nothing.
#[test]
fn test_r5_verify_with_real_claude_fails_on_a_truncated_session() {
    let Some(claude) =
        real_claude_or_skip("test_r5_verify_with_real_claude_fails_on_a_truncated_session")
    else {
        return;
    };
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r5-verify-truncated");
    let id = conv.id();
    let wrapper_dir = env.root.join("truncating-bin");
    std::fs::create_dir_all(&wrapper_dir).expect("create wrapper dir");
    let wrapper = wrapper_dir.join("claude");
    // `tail` and `mv` by absolute path: the wrapper runs with ah's PATH
    // (`<wrapper dir>:/usr/bin:/bin`), and on NixOS those two directories
    // hold only `env` and `sh`.
    let tool = |name: &str| which::which(name).unwrap_or_else(|err| panic!("{name}: {err}"));
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version|--help) exec '{claude}' \"$@\";; esac\n\
             for f in \"$CLAUDE_CONFIG_DIR\"/projects/*/*.jsonl; do\n\
               '{tail}' -n +2 \"$f\" > \"$f.cut\" && '{mv}' \"$f.cut\" \"$f\"\n\
             done\n\
             exec '{claude}' \"$@\"\n",
            claude = claude.display(),
            tail = tool("tail").display(),
            mv = tool("mv").display(),
        ),
    )
    .expect("write truncating wrapper");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
            .expect("make wrapper executable");
    }
    let output = env.ah_with_path(
        &mut log,
        "truncated",
        &["session", "migrate", &id, "--to", "claude-code", "--verify"],
        &path_with(&wrapper, "/usr/bin:/bin"),
    );
    let text = combined(&output);
    assert!(!output.status.success(), "verification fails: {text}");
    assert!(text.contains("did not load all of its history"), "{text}");
    assert!(
        text.contains("first message") && text.contains(&conv.first_user_marker),
        "{text}"
    );
    assert!(
        !text.contains("No conversation found"),
        "claude found the session: {text}"
    );
    assert!(text.contains("Nothing was installed"), "{text}");
    assert!(
        files_under(&env.claude_config_dir).is_empty(),
        "nothing installed"
    );
}

/// `session-file convert --help` points to `ah session migrate` for
/// installing, and `session migrate --help` warns that `--verify` may cost
/// model tokens.
#[test]
fn test_r5_help_texts() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r5-help");
    let output = env.ah(
        &mut log,
        "convert-help",
        &["session-file", "convert", "--help"],
    );
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("ah session migrate"),
        "convert --help points to `ah session migrate`"
    );

    let output = env.ah(&mut log, "migrate-help", &["session", "migrate", "--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout).to_lowercase();
    for flag in [
        "--to",
        "--from",
        "--session-id",
        "--cwd",
        "--allow-missing-cwd",
        "--agy-data-dir",
        "--require-full",
        "--dry-run",
        "--verify",
        "--rearm-prompt-file",
        "--target-version",
    ] {
        assert!(help.contains(flag), "migrate --help lists {flag}");
    }
    assert!(
        help.contains("may cost model tokens"),
        "migrate --help says --verify may cost model tokens"
    );
}

// ---------------------------------------------------------------------------
// T8, T9 — live state and live source (R6, R7), M4
// ---------------------------------------------------------------------------

/// The `live_state` entries of a JSON result, keyed by source task ID.
fn live_items_by_task(live_state: &Value) -> std::collections::BTreeMap<String, Value> {
    live_state
        .as_array()
        .unwrap_or_else(|| panic!("live_state is a list (checked); got {live_state}"))
        .iter()
        .map(|item| {
            (
                item["source_task_id"].as_str().unwrap_or_default().to_string(),
                item.clone(),
            )
        })
        .collect()
}

/// Exactly the running cron is re-armed; the killed cron and the finished
/// one-shot are absent; the running one-shot and the background command are
/// dropped. Checked through `convert`, `migrate` (whose re-arm prompt says
/// all of it) and `inspect` (no target, so no disposition).
#[test]
fn test_t8_running_cron_rearmed_killed_cron_ignored() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t8-live-state");
    let ls = &conv.live_state;
    let id = conv.id();

    let check = |label: &str, live_state: &Value| {
        let items = live_items_by_task(live_state);
        assert_eq!(
            items.len(),
            3,
            "{label}: exactly three live items: {live_state}"
        );
        let cron = &items[&ls.running_cron.task_id];
        assert_eq!(cron["kind"], "recurring_cron", "{label}");
        assert_eq!(cron["disposition"], "rearm", "{label}");
        assert_eq!(
            cron["schedule"],
            ls.running_cron.cron_expression.as_deref().unwrap(),
            "{label}"
        );
        assert_eq!(cron["prompt"], ls.running_cron.prompt_or_command, "{label}");
        assert_eq!(
            cron["source_step_index"], ls.running_cron.call_step_index,
            "{label}"
        );
        assert_eq!(cron["status_from"], "database", "{label}");
        assert!(
            !items.contains_key(&ls.killed_cron.task_id),
            "{label}: killed cron absent"
        );
        assert!(
            !items.contains_key(&ls.finished_one_shot.task_id),
            "{label}: finished one-shot absent"
        );
        let wait = &items[&ls.running_one_shot.task_id];
        assert_eq!(wait["kind"], "one_shot_wait", "{label}");
        assert_eq!(wait["disposition"], "dropped", "{label}");
        assert_eq!(
            wait["prompt"], ls.running_one_shot.prompt_or_command,
            "{label}"
        );
        assert_eq!(
            wait["timer_condition"],
            ls.running_one_shot.timer_condition.as_deref().unwrap(),
            "{label}"
        );
        assert_eq!(wait["schedule"], "600s", "{label}");
        let command = &items[&ls.background_command.task_id];
        assert_eq!(command["kind"], "background_command", "{label}");
        assert_eq!(command["disposition"], "dropped", "{label}");
        assert_eq!(
            command["command"], ls.background_command.prompt_or_command,
            "{label}"
        );
    };

    let out = env.out_dir("t8");
    let output = convert_to_claude(&env, &mut log, "convert", &id, &out, &[]);
    assert!(output.status.success(), "convert succeeds");
    check(
        "convert",
        &stdout_json(&output)[0]["fidelity"]["live_state"],
    );

    let output = migrate(&env, &mut log, "migrate", true, &id, &["--dry-run"]);
    assert!(output.status.success(), "migrate --dry-run succeeds");
    let json = stdout_json(&output);
    check("migrate", &json["fidelity"]["live_state"]);
    let prompt = json["rearm_prompt"].as_str().expect("a re-arm prompt");
    for needle in [
        "migrated from AntiGravity (agy)",
        "CronCreate",
        ls.running_cron.cron_expression.as_deref().unwrap(),
        ls.running_cron.prompt_or_command.as_str(),
        "7 days",
        "Dropped",
        ls.running_one_shot.prompt_or_command.as_str(),
        ls.background_command.prompt_or_command.as_str(),
    ] {
        assert!(
            prompt.contains(needle),
            "the re-arm prompt has {needle:?}:\n{prompt}"
        );
    }
    for absent in [
        &ls.killed_cron.prompt_or_command,
        &ls.finished_one_shot.prompt_or_command,
    ] {
        assert!(
            !prompt.contains(absent.as_str()),
            "{absent:?} is not live:\n{prompt}"
        );
    }
    assert!(
        !prompt.contains("may still be alive"),
        "no agy runs, so the command is not said to be alive under it"
    );

    // The text result lists each item with its disposition.
    let output = migrate(&env, &mut log, "migrate-text", false, &id, &["--dry-run"]);
    let text = combined(&output);
    assert!(output.status.success());
    assert!(text.contains("3 item(s)"), "text: {text}");
    let cron_line = text
        .lines()
        .find(|line| line.contains(&ls.running_cron.task_id))
        .expect("a line for the running cron");
    assert!(cron_line.trim_start().starts_with("rearm"), "{cron_line}");
    let command_line = text
        .lines()
        .find(|line| line.contains("cargo build --release") && line.contains("dropped"))
        .expect("a dropped line for the background command");
    assert!(command_line.contains(&ls.background_command.task_id));
    assert!(!text.contains(&ls.killed_cron.task_id));

    // inspect reports the same items, with no target to decide for.
    let output = env.ah(
        &mut log,
        "inspect",
        &[
            "--json",
            "session-file",
            "inspect",
            "--agent",
            "anti-gravity",
            &id,
        ],
    );
    assert!(output.status.success(), "inspect succeeds");
    let items = live_items_by_task(&stdout_json(&output)["live_state"]);
    assert_eq!(items.len(), 3);
    assert!(items.values().all(|item| item["disposition"].is_null()));
}

/// R7 reads the authoritative `steps.status`: when the transcript still says
/// the finished one-shot is `RUNNING`, the database's `DONE` wins.
#[test]
fn test_r7_database_status_preferred_over_stale_transcript() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new().with_stale_transcript_statuses());
    let mut log = FailureLog::new(SUITE, "r7-db-status");
    let full = std::fs::read_to_string(&conv.transcript_full_path).expect("transcript");
    let finished = &conv.live_state.finished_one_shot.task_id;
    let stale_line = full.lines().find(|line| line.contains(finished.as_str())).unwrap();
    assert!(
        stale_line.contains("\"RUNNING\""),
        "vacuity guard: the transcript says RUNNING"
    );

    let output = migrate(&env, &mut log, "migrate", true, &conv.id(), &["--dry-run"]);
    assert!(output.status.success());
    let items = live_items_by_task(&stdout_json(&output)["fidelity"]["live_state"]);
    assert!(!items.contains_key(finished), "the database says DONE");
    assert_eq!(items.len(), 3);
    assert!(items.values().all(|item| item["status_from"] == "database"));
}

/// Without a database, R7 falls back to the transcript's statuses: the
/// stale `RUNNING` then counts, and each item says where its status came
/// from.
#[test]
fn test_r7_transcript_statuses_without_database() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "r7-transcript-fallback");
    for (label, stale, expected) in [("fresh", false, 3), ("stale", true, 4)] {
        let mut spec = AgyConversationSpec::new().without_database();
        if stale {
            spec = spec.with_stale_transcript_statuses();
        }
        let conv = env.conversation(spec);
        assert!(!conv.db_path.exists(), "vacuity guard: no database");
        let output = migrate(
            &env,
            &mut log,
            label,
            true,
            &conv.id(),
            &["--dry-run", "--cwd", path_str(&conv.workspaces[0])],
        );
        assert!(output.status.success(), "{label}: migrate succeeds");
        let items = live_items_by_task(&stdout_json(&output)["fidelity"]["live_state"]);
        assert_eq!(items.len(), expected, "{label}: {items:?}");
        assert!(items.values().all(|item| item["status_from"] == "transcript"));
        assert_eq!(
            items.contains_key(&conv.live_state.finished_one_shot.task_id),
            stale,
            "{label}: the finished one-shot is live only by the stale transcript"
        );
        assert!(items.contains_key(&conv.live_state.running_cron.task_id));
        assert!(!items.contains_key(&conv.live_state.killed_cron.task_id));
    }
}

/// With a stand-in `agy` whose arguments name the conversation, migrate
/// warns that the copy is a fork of a live conversation, and never stops
/// the source.
#[test]
fn test_t9_live_agy_source_warns_fork() {
    use std::os::unix::process::CommandExt;

    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "t9-live-source");
    let id = conv.id();

    // Negative control: nothing names the conversation yet.
    let output = migrate(&env, &mut log, "before-agy", true, &id, &["--dry-run"]);
    assert!(output.status.success());
    let json = stdout_json(&output);
    assert_eq!(json["live_source"]["live"], false);
    assert!(json["live_source"]["warning"].is_null());

    // A stand-in agy: /bin/sh with argv[0] = agy and `--conversation <id>`,
    // kept alive by the `read` builtin on a pipe that is never written.
    let mut agy = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("agy")
            .args(["-c", "read _; exit 0", "agy", "--conversation", &id])
            .stdin(std::process::Stdio::piped())
            .env("HOME", &env.agy.home)
            .spawn()
            .expect("start the stand-in agy"),
    );
    let pid = agy.0.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let json = loop {
        let output = migrate(&env, &mut log, "with-agy", true, &id, &["--dry-run"]);
        assert!(output.status.success());
        let json = stdout_json(&output);
        if json["live_source"]["live"] == true || std::time::Instant::now() > deadline {
            break json;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let live_source = &json["live_source"];
    assert_eq!(
        live_source["live"], true,
        "the agy naming {id} makes it live"
    );
    let holders = live_source["holders"].as_array().expect("holders");
    assert!(
        holders.iter().any(|holder| holder["kind"] == "process" && holder["pid"] == pid),
        "the stand-in (pid {pid}) is named: {holders:?}"
    );
    let warning = live_source["warning"].as_str().expect("the fork warning");
    for needle in [
        "fork of a live conversation",
        "will not reach the copy",
        "Stop the source",
    ] {
        assert!(
            warning.contains(needle),
            "warning has {needle:?}: {warning}"
        );
    }
    // The background command may still be alive under the running source.
    assert!(
        json["rearm_prompt"].as_str().unwrap_or_default().contains("may still be alive"),
        "{}",
        json["rearm_prompt"]
    );

    // A real (non-dry) migration in text mode prints the warning too.
    let output = migrate(&env, &mut log, "with-agy-text", false, &id, &[]);
    let text = combined(&output);
    assert!(
        output.status.success(),
        "a live source is a warning, not an error"
    );
    assert!(
        text.contains("LIVE:") && text.contains(&format!("agy pid {pid}")),
        "{text}"
    );
    assert!(text.contains("WARNING:") && text.contains("fork of a live conversation"));

    assert!(
        agy.0.try_wait().expect("poll the stand-in").is_none(),
        "the source is never stopped"
    );
}

/// A presence lock makes the source live only while another process holds
/// it: a lock file nobody holds (left by a crashed agy) is reported as
/// stale, not live. The lock is found under the CLI root as well as the
/// conversation's own root.
#[test]
fn test_r6_held_presence_lock_warns_and_stale_lock_does_not() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r6-presence-lock");
    let id = conv.id();

    for root in [&conv.data_root, &env.agy.cli_root] {
        let lock = root.join("presence").join(format!("{id}.lock"));
        std::fs::create_dir_all(lock.parent().unwrap()).expect("create presence dir");
        std::fs::write(&lock, b"").expect("create lock file");

        let output = migrate(&env, &mut log, "stale-lock", true, &id, &["--dry-run"]);
        assert!(output.status.success());
        let live_source = &stdout_json(&output)["live_source"];
        assert_eq!(
            live_source["live"], false,
            "an unheld lock is stale: {live_source}"
        );
        assert!(
            live_source["stale_presence_locks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|path| path == path_str(&lock)),
            "{live_source}"
        );

        // Hold it as agy does (an exclusive flock); `ah` is another process.
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock)
            .expect("open lock");
        holder.try_lock().expect("take the lock");
        let output = migrate(&env, &mut log, "held-lock", false, &id, &["--dry-run"]);
        let text = combined(&output);
        assert!(output.status.success());
        assert!(
            text.contains("LIVE:") && text.contains(path_str(&lock)),
            "{text}"
        );
        assert!(text.contains("fork of a live conversation"), "{text}");
        holder.unlock().expect("release the lock");
        drop(holder);
        std::fs::remove_file(&lock).expect("remove lock");
    }
}

/// `--rearm-prompt-file` receives exactly the prompt the JSON reports; a
/// dry run writes no file; a missing directory refuses the migration before
/// anything is installed.
#[test]
fn test_r7_rearm_prompt_file_written_but_not_on_dry_run() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r7-rearm-file");
    let id = conv.id();
    let file = env.root.join("rearm.txt");

    let bad = env.root.join("no-such-dir").join("rearm.txt");
    let output = migrate(
        &env,
        &mut log,
        "missing-dir",
        false,
        &id,
        &["--rearm-prompt-file", path_str(&bad)],
    );
    assert!(!output.status.success(), "a missing directory is refused");
    assert!(combined(&output).contains("does not exist"));
    assert!(
        !env.claude_config_dir.join("projects").exists(),
        "nothing installed"
    );

    let output = migrate(
        &env,
        &mut log,
        "dry-run",
        true,
        &id,
        &["--dry-run", "--rearm-prompt-file", path_str(&file)],
    );
    assert!(output.status.success());
    let json = stdout_json(&output);
    assert!(json["rearm_prompt"].is_string(), "the prompt is reported");
    assert_eq!(json["rearm_prompt_file"]["written"], false);
    assert!(!file.exists(), "a dry run writes nothing");

    let output = migrate(
        &env,
        &mut log,
        "real",
        true,
        &id,
        &["--rearm-prompt-file", path_str(&file)],
    );
    assert!(output.status.success());
    let json = stdout_json(&output);
    assert_eq!(json["rearm_prompt_file"]["path"], path_str(&file));
    assert_eq!(json["rearm_prompt_file"]["written"], true);
    assert_eq!(
        std::fs::read_to_string(&file).expect("prompt file"),
        format!("{}\n", json["rearm_prompt"].as_str().unwrap())
    );
}

/// The resume command carries the multi-line re-arm prompt as one quoted
/// word: `sh -n` parses it, and run by a shell it hands `claude` exactly the
/// prompt as its argument after `--resume <id>`.
#[test]
fn test_r7_resume_command_carries_the_quoted_rearm_prompt() {
    let env = MigrationEnv::new();
    let workspace = env.root.join("it's a $HOME dir");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let workspace = canonical(&workspace);
    let conv =
        env.conversation(AgyConversationSpec::new().with_workspace_paths(vec![workspace.clone()]));
    let mut log = FailureLog::new(SUITE, "r7-resume-prompt");
    let id = conv.id();

    let output = migrate(&env, &mut log, "migrate", true, &id, &["--dry-run"]);
    assert!(output.status.success());
    let json = stdout_json(&output);
    let prompt = json["rearm_prompt"].as_str().expect("a re-arm prompt").to_string();
    assert!(
        prompt.contains('\n'),
        "vacuity guard: the prompt is multi-line"
    );
    assert!(prompt.contains('"'), "vacuity guard: the prompt has quotes");
    let command = json["resume_command"].as_str().expect("resume_command").to_string();
    log.note(&format!("resume command: {command}"));

    let syntax = Command::new("/bin/sh").args(["-n", "-c", &command]).output().expect("sh -n");
    log.output("sh-n", &syntax);
    assert!(syntax.status.success(), "sh -n parses the resume command");
    assert_eq!(
        shell_words::split(&command).expect("shell words"),
        vec![
            "cd".to_string(),
            path_str(&workspace).to_string(),
            "&&".to_string(),
            "claude".to_string(),
            "--resume".to_string(),
            id.clone(),
            prompt.clone(),
        ]
    );

    // Run it with a `claude` that records its third argument.
    let stub_dir = env.root.join("stub-claude");
    std::fs::create_dir_all(&stub_dir).unwrap();
    let received = env.root.join("received-prompt.txt");
    let stub = stub_dir.join("claude");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s' \"$3\" > '{}'\n",
            path_str(&received)
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let run = Command::new("/bin/sh")
        .args(["-c", &command])
        .current_dir(&env.unrelated_cwd)
        .env("PATH", format!("{}:/usr/bin:/bin", stub_dir.display()))
        .output()
        .expect("run the resume command");
    log.output("sh-run", &run);
    assert!(run.status.success());
    assert_eq!(std::fs::read_to_string(&received).unwrap(), prompt);

    // The text output prints the same command.
    let output = migrate(&env, &mut log, "text", false, &id, &["--dry-run"]);
    assert!(combined(&output).contains(&command));
}

/// The re-arm prompt is never injected into the installed session, and
/// Claude Code's `scheduled_tasks.json` is never written.
#[test]
fn test_r7_prompt_not_injected_and_no_scheduled_tasks_json() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "r7-not-injected");
    let output = migrate(&env, &mut log, "migrate", true, &conv.id(), &[]);
    assert!(output.status.success());
    let json = stdout_json(&output);
    let prompt = json["rearm_prompt"].as_str().expect("a re-arm prompt");
    let installed = PathBuf::from(json["installed_path"].as_str().unwrap());
    let content = std::fs::read_to_string(&installed).expect("installed session");
    let first_line = prompt.lines().next().unwrap();
    assert!(
        !content.contains(first_line),
        "the prompt is not in the session file"
    );
    assert!(
        !content.contains("CronCreate"),
        "no re-arm instruction in the session file"
    );
    // The last record is the source's last step, not a queued user turn.
    let records = claude_records(&installed);
    let last = records.last().unwrap();
    assert_ne!(last["type"], "user", "no injected user turn: {last}");

    let scheduled: Vec<PathBuf> = files_under(&env.root)
        .into_iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "scheduled_tasks.json"))
        .collect();
    assert!(
        scheduled.is_empty(),
        "scheduled_tasks.json written: {scheduled:?}"
    );
}

/// A conversation with no live work: `live_state` is an empty list (checked),
/// there is no re-arm prompt, the resume command is the bare one, and
/// `--rearm-prompt-file` is not written.
#[test]
fn test_r7_no_live_state_means_no_rearm_prompt() {
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new().without_live_state());
    let mut log = FailureLog::new(SUITE, "r7-no-live-state");
    let id = conv.id();
    let file = env.root.join("rearm.txt");
    let output = migrate(
        &env,
        &mut log,
        "migrate",
        true,
        &id,
        &["--rearm-prompt-file", path_str(&file)],
    );
    assert!(output.status.success());
    let json = stdout_json(&output);
    assert_eq!(json["fidelity"]["live_state"], serde_json::json!([]));
    assert!(json["rearm_prompt"].is_null());
    assert_eq!(json["rearm_prompt_file"]["written"], false);
    assert!(!file.exists());
    assert_eq!(
        json["resume_command"],
        format!(
            "cd '{}' && claude --resume {id}",
            path_str(&conv.workspaces[0])
        )
    );

    let output = migrate(
        &env,
        &mut log,
        "text",
        false,
        &id,
        &[
            "--dry-run",
            "--session-id",
            "3c4d5e6f-7a8b-4c9d-8e0f-1a2b3c4d5e6f",
        ],
    );
    let text = combined(&output);
    assert!(output.status.success());
    assert!(
        text.contains("Live state:") && text.contains("none (checked"),
        "{text}"
    );
    assert!(text.contains("nothing to re-arm or drop"), "{text}");
}

/// The repository's scenario mock LLM (`llm-api-proxy test-server`) on a
/// free loopback port, logging every request body.
struct ScenarioMockLlm {
    child: std::process::Child,
    url: String,
    request_log: PathBuf,
}

impl ScenarioMockLlm {
    fn start(dir: &Path) -> Self {
        let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/scenarios/session/migrated_session_resume_probe.yaml");
        assert!(scenario.is_file(), "scenario {} exists", scenario.display());
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("pick a free port")
            .port();
        let request_log = dir.join("mock-llm-requests.json");
        let child = Command::new(ah_agents::test_utils::llm_api_proxy_bin())
            .args([
                "test-server",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .arg("--scenario-file")
            .arg(&scenario)
            .args(["--agent-type", "claude", "--log-body", "--request-log"])
            .arg(&request_log)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start llm-api-proxy test-server");
        let mock = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            request_log,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while ureq::get(&format!("{}/health", mock.url)).call().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the mock LLM did not become healthy"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        mock
    }

    /// The `messages` of every Messages API request logged so far.
    fn logged_messages(&self) -> Vec<Vec<Value>> {
        let text = std::fs::read_to_string(&self.request_log).unwrap_or_default();
        serde_json::Deserializer::from_str(&text)
            .into_iter::<Value>()
            .map_while(Result::ok)
            .filter_map(|entry| entry["body"]["messages"].as_array().cloned())
            .collect()
    }
}

impl Drop for ScenarioMockLlm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A proxy that lets nothing through, for the real `claude`'s proxy
/// variables: anything it sends to a host other than the loopback mock
/// (exempted by `NO_PROXY`) is refused here with HTTP 403 and counted, so the
/// test can assert that `claude` reached for nothing else.
struct BlockingProxy {
    url: String,
    attempts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl BlockingProxy {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind blocking proxy");
        let url = format!("http://{}", listener.local_addr().expect("proxy address"));
        let attempts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = attempts.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                use std::io::{Read, Write};
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut head = [0u8; 256];
                let read = stream.read(&mut head).unwrap_or(0);
                let line = String::from_utf8_lossy(&head[..read])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                recorded.lock().expect("proxy log").push(line);
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        Self { url, attempts }
    }

    /// The request lines `claude` sent through the proxy.
    fn attempts(&self) -> Vec<String> {
        self.attempts.lock().expect("proxy log").clone()
    }
}

/// Run the real `claude` exactly as R5 names it, fully isolated: a cleared
/// environment with a temporary `HOME` and `CLAUDE_CONFIG_DIR`, the model
/// endpoint pointed at the mock, a dummy API key, and Claude Code's
/// telemetry, auto-update and other non-essential traffic switched off, and
/// every proxy variable at `proxy`, which refuses whatever is not for the
/// mock. It never sees the operator's `~/.claude` or credentials, and never
/// reaches the Anthropic API.
#[allow(clippy::too_many_arguments)]
fn run_real_claude(
    claude: &Path,
    config_dir: &Path,
    home: &Path,
    cwd: &Path,
    base_url: &str,
    proxy: &BlockingProxy,
    session_id: &str,
    probe: &str,
) -> Output {
    let mut command = Command::new(claude);
    command
        .args([
            "-p",
            "--resume",
            session_id,
            "--fork-session",
            "--no-session-persistence",
            probe,
        ])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", path_with(claude, "/usr/bin:/bin"))
        .env("HOME", home)
        .env("CLAUDE_CONFIG_DIR", config_dir)
        .env("ANTHROPIC_BASE_URL", base_url)
        .env("ANTHROPIC_API_KEY", "sk-ant-test-dummy-not-a-real-key")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .stdin(std::process::Stdio::null());
    // After env_clear (which would drop them).
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        command.env(name, &proxy.url);
    }
    output_within(command, REAL_CLAUDE_TIMEOUT, "the real claude")
}

/// Every string anywhere inside `value`.
fn strings_in(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text.as_str()],
        Value::Array(items) => items.iter().flat_map(strings_in).collect(),
        Value::Object(map) => map.values().flat_map(strings_in).collect(),
        _ => Vec::new(),
    }
}

/// One line per message of each request (role and the start of its text),
/// for failure messages.
fn summarize_requests(requests: &[Vec<Value>]) -> String {
    requests
        .iter()
        .enumerate()
        .map(|(index, messages)| {
            let lines: Vec<String> = messages
                .iter()
                .map(|message| {
                    let text: String = strings_in(message).join(" | ").chars().take(160).collect();
                    format!("    {}: {text}", message["role"].as_str().unwrap_or("?"))
                })
                .collect();
            format!("\n  request {index}:\n{}", lines.join("\n"))
        })
        .collect()
}

/// Does any `tool_result` block in `messages` carry `needle`?
fn tool_result_contains(messages: &[Value], needle: &str) -> bool {
    messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .any(|block| strings_in(&block["content"]).iter().any(|text| text.contains(needle)))
}

/// End to end (T10, R5): the fixture conversation, migrated with `ah session
/// migrate` into a temporary `CLAUDE_CONFIG_DIR`, is resumed by the real
/// `claude -p --resume <id> --fork-session --no-session-persistence <probe>`
/// against the repository's scenario mock LLM, and the request the mock
/// receives carries the converted history: the fixture's unique first user
/// message and a tool result (the one only `transcript_full.jsonl` carries),
/// before the probe.
///
/// Negative control: the same file under a stem that differs from its
/// `sessionId` is not found by `claude --resume <id>` (exit non-zero, "No
/// conversation found"), and the mock receives nothing from that run.
///
/// Safety: every proxy variable points at a blocking proxy, and neither run
/// sends anything through it (claude reached for no host but the loopback
/// mock); a third run pointed at a non-loopback endpoint shows that the real
/// claude does route through the proxy, so that assertion is not vacuous.
#[test]
fn e2e_migrated_agy_session_resumes_in_real_claude() {
    let Some(claude) = real_claude_or_skip("e2e_migrated_agy_session_resumes_in_real_claude")
    else {
        return;
    };
    let env = MigrationEnv::new();
    let conv = env.conversation(AgyConversationSpec::new());
    let mut log = FailureLog::new(SUITE, "e2e-real-claude");
    let id = conv.id();
    let output = env.ah_with_path(
        &mut log,
        "migrate",
        &["--json", "session", "migrate", &id, "--to", "claude-code"],
        &path_with(&claude, "/usr/bin:/bin"),
    );
    assert!(output.status.success(), "migrate: {}", combined(&output));
    let json = stdout_json(&output);
    let installed = PathBuf::from(json["installed_path"].as_str().expect("installed_path"));
    let installed_bytes = std::fs::read(&installed).expect("read the installed session");
    assert!(
        String::from_utf8_lossy(&installed_bytes).contains(&conv.first_user_marker),
        "vacuity guard: the installed session carries the first user message"
    );

    let mock = ScenarioMockLlm::start(&env.root);
    let proxy = BlockingProxy::start();
    let home = env.root.join("claude-home");
    std::fs::create_dir_all(&home).expect("create claude home");
    let probe = format!("E2E-PROBE-{}", uuid::Uuid::new_v4().simple());
    let output = run_real_claude(
        &claude,
        &env.claude_config_dir,
        &home,
        &conv.workspaces[0],
        &mock.url,
        &proxy,
        &id,
        &probe,
    );
    log.output("claude-resume", &output);
    let text = combined(&output);
    assert!(
        output.status.success(),
        "claude resumes the migrated session: {text}"
    );
    assert!(!text.contains("No conversation found"), "{text}");
    assert!(
        text.contains("MIGRATED-SESSION-MOCK-REPLY"),
        "claude printed the mock's reply, so it talked to the mock: {text}"
    );

    let requests = mock.logged_messages();
    // The probe is the new user turn. Claude Code may add messages after it
    // (2.1.272 appends a system-role message), so it is found by content.
    let history = requests
        .iter()
        .find_map(|messages| {
            let at = messages
                .iter()
                .position(|message| strings_in(message).iter().any(|text| text.contains(&probe)))?;
            Some(&messages[..at])
        })
        .unwrap_or_else(|| {
            panic!(
                "a request carries the probe; got {} request(s): {}",
                requests.len(),
                summarize_requests(&requests)
            )
        });
    assert!(
        history.len() >= 4,
        "history before the probe: {}",
        summarize_requests(&requests)
    );
    assert!(
        history.iter().any(|message| strings_in(message)
            .iter()
            .any(|text| text.contains(&conv.first_user_marker))),
        "vacuity guard: the history before the probe carries the fixture's unique first user \
         message {}",
        conv.first_user_marker
    );
    assert!(
        tool_result_contains(history, &conv.full_only_marker),
        "the history carries a tool result: the view_file output with {}",
        conv.full_only_marker
    );
    assert_eq!(
        files_under(&env.claude_config_dir.join("projects")),
        vec![installed.clone()],
        "--no-session-persistence: the resume wrote no session"
    );
    assert_eq!(
        std::fs::read(&installed).expect("re-read"),
        installed_bytes,
        "the resume left the installed session as it was"
    );

    // Negative control: same content, file stem != sessionId.
    let other_config = env.root.join("claude-config-mismatched-stem");
    let other_project = other_config
        .join("projects")
        .join(installed.parent().and_then(Path::file_name).expect("project dir"));
    std::fs::create_dir_all(&other_project).expect("create project dir");
    let other_stem = uuid::Uuid::new_v4().to_string();
    std::fs::write(
        other_project.join(format!("{other_stem}.jsonl")),
        &installed_bytes,
    )
    .expect("write the mismatched copy");
    let before = mock.logged_messages().len();
    let output = run_real_claude(
        &claude,
        &other_config,
        &home,
        &conv.workspaces[0],
        &mock.url,
        &proxy,
        &id,
        &probe,
    );
    log.output("claude-resume-mismatched-stem", &output);
    let text = combined(&output);
    assert!(
        !output.status.success(),
        "a mismatched stem is not resumable: {text}"
    );
    assert!(text.contains("No conversation found"), "{text}");
    assert_eq!(
        mock.logged_messages().len(),
        before,
        "the mock received nothing from the failed resume"
    );
    assert_eq!(
        proxy.attempts(),
        Vec::<String>::new(),
        "claude reached for no host but the loopback mock in either run"
    );

    // Control for that assertion: the real claude does honor the proxy
    // variables. Pointed at a non-loopback endpoint (203.0.113.1, TEST-NET-3,
    // which nothing answers), its request lands on the blocking proxy and is
    // refused there.
    let output = run_real_claude(
        &claude,
        &env.claude_config_dir,
        &home,
        &conv.workspaces[0],
        "http://203.0.113.1",
        &proxy,
        &id,
        &probe,
    );
    log.output("claude-resume-non-loopback-endpoint", &output);
    assert!(
        !output.status.success(),
        "refused by the proxy: {}",
        combined(&output)
    );
    let attempts = proxy.attempts();
    assert!(
        !attempts.is_empty() && attempts.iter().all(|line| line.contains("203.0.113.1")),
        "the request went to the blocking proxy and nowhere else: {attempts:?}"
    );
}

// ---------------------------------------------------------------------------
// Cursor sources (FSA2m class M6)
// ---------------------------------------------------------------------------

/// Cursor's three sources are read by `inspect`, `list` and `convert`: the
/// CLI's `store.db` names its conversation and verified workspace, its tool
/// call converts paired with its result; an agent transcript names its
/// conversation by its file and its workspace by its project directory; the
/// IDE's `state.vscdb` holds conversations by id. `list` of a directory
/// holding a store and the transcript Cursor wrote from it lists the store
/// alone. Cursor is a read-only format: converting *to* it is refused.
#[test]
fn test_cursor_sources_inspect_list_and_convert() {
    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "cursor-sources");
    let home = env.root.join("cursor-home");
    // Real directories, so that the conversion's working directory exists.
    let store_cwd = env.root.join("work/cursor-store");
    let transcript_cwd = env.root.join("work/cursor-transcript");
    for dir in [&store_cwd, &transcript_cwd] {
        std::fs::create_dir_all(dir).expect("create a workspace");
    }
    let store_cwd = path_str(&store_cwd).to_string();
    let transcript_cwd = path_str(&transcript_cwd).to_string();
    let sample = cursor_fixture::write_sample(
        &home,
        &store_cwd,
        &ah_agents::cursor_session::paths::workspace_hash(&store_cwd),
        &transcript_cwd,
        "synthetic",
    );

    let inspect = env.ah(
        &mut log,
        "inspect-store",
        &["--json", "session-file", "inspect", path_str(&sample.store)],
    );
    assert!(inspect.status.success(), "inspect of a CLI store succeeds");
    let summary = stdout_json(&inspect);
    assert_eq!(summary["agent"], "cursor");
    assert_eq!(summary["session_id"], cursor_fixture::STORE_ID);
    assert_eq!(summary["session_id_source"], "metadata");
    assert_eq!(summary["cwd"], store_cwd.as_str());
    assert_eq!(summary["entry_type_counts"]["tool_use"], 1);
    assert_eq!(summary["entry_type_counts"]["tool_result"], 1);
    assert_eq!(summary["entry_type_counts"]["user_message"], 2);

    let inspect = env.ah(
        &mut log,
        "inspect-transcript",
        &[
            "--json",
            "session-file",
            "inspect",
            path_str(&sample.transcript),
        ],
    );
    assert!(inspect.status.success(), "inspect of a transcript succeeds");
    let summary = stdout_json(&inspect);
    assert_eq!(summary["session_id"], cursor_fixture::TRANSCRIPT_ID);
    assert_eq!(summary["session_id_source"], "path");
    assert_eq!(summary["cwd"], transcript_cwd.as_str());
    // The last line has no newline (Cursor writes a transcript whole); it is
    // read all the same.
    assert_eq!(summary["entry_type_counts"]["tool_use"], 1);
    assert_eq!(summary["skipped_line_count"], 0);

    let inspect = env.ah(
        &mut log,
        "inspect-ide",
        &[
            "--json",
            "session-file",
            "inspect",
            path_str(&sample.ide_state),
        ],
    );
    assert!(
        inspect.status.success(),
        "inspect of the IDE store succeeds"
    );
    let summary = stdout_json(&inspect);
    assert_eq!(summary["session_id"], cursor_fixture::IDE_COMPOSER);
    assert_eq!(summary["cwd"], "/work/cursor-ide");

    let chats = home.join(".cursor");
    let list = env.ah(
        &mut log,
        "list",
        &[
            "--json",
            "session-file",
            "list",
            path_str(&chats),
            "--agent",
            "cursor",
        ],
    );
    assert!(list.status.success(), "list succeeds");
    let listed: Vec<String> = stdout_json(&list)
        .as_array()
        .expect("a list")
        .iter()
        .map(|file| file["path"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        listed.contains(&path_str(&sample.store).to_string()),
        "{listed:?}"
    );
    assert!(
        listed.contains(&path_str(&sample.transcript).to_string()),
        "{listed:?}"
    );
    assert!(
        !listed.contains(&path_str(&sample.store_transcript).to_string()),
        "the store's own transcript is a copy: {listed:?}"
    );

    let out = env.out_dir("cursor-to-claude");
    let convert = env.ah(
        &mut log,
        "convert-store",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "cursor",
            path_str(&sample.store),
            "--to",
            "claude-code",
            "--output",
            path_str(&out),
            "--target-version",
            "2.1.300",
        ],
    );
    assert!(
        convert.status.success(),
        "a CLI store converts to claude-code"
    );
    let json = stdout_json(&convert);
    assert_eq!(json[0]["cwd"], store_cwd.as_str());
    let (_, records) = single_converted(&out);
    let text = serde_json::to_string(&records).expect("records serialize");
    assert!(
        text.contains("list the files synthetic"),
        "the prompt is converted"
    );
    assert!(
        text.contains("https://github.com/example/repo/pull/7"),
        "the tool result is converted"
    );
    assert!(
        !text.contains("You are a synthetic agent."),
        "Cursor's system prompt is not a conversation turn"
    );
    let tool_use_ids: Vec<&str> = records
        .iter()
        .flat_map(|record| record["message"]["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| block["id"].as_str())
        .collect();
    let tool_result_ids: Vec<&str> = records
        .iter()
        .flat_map(|record| record["message"]["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_result")
        .filter_map(|block| block["tool_use_id"].as_str())
        .collect();
    assert_eq!(tool_use_ids.len(), 1, "one tool call: {text}");
    assert_eq!(
        tool_use_ids, tool_result_ids,
        "the call and its result stay paired"
    );

    let refused = env.ah(
        &mut log,
        "convert-to-cursor",
        &[
            "session-file",
            "convert",
            "--from",
            "cursor",
            path_str(&sample.store),
            "--to",
            "cursor",
            "--output",
            path_str(&env.out_dir("to-cursor")),
        ],
    );
    assert!(!refused.status.success(), "converting to Cursor is refused");
    assert!(combined(&refused).contains("read-only"), "and says why");
}

// ---------------------------------------------------------------------------
// macOS IDE chat stores (FSA2m class M7)
// ---------------------------------------------------------------------------

/// VS Code Copilot Chat sessions and Windsurf Cascades are read by
/// `inspect`, `list` and `convert`: a chat session names its id and its
/// window's folder, its tool calls convert paired with their results, and
/// its mutation log reads as the flat document does; `list` of a window
/// holding both files of one session lists the log alone. A Windsurf
/// Cascade names its conversation and workspace. Both are read-only
/// formats: converting *to* them is refused, and Zed's threads, which are
/// not read, are refused saying so.
#[test]
fn test_ide_chat_sources_inspect_list_and_convert() {
    use ah_agents::agy_session::trajectory::fixture::{FixtureStep, step_type, write_protobuf};
    use ah_agents::copilot_chat_session::fixture as copilot_chat;
    use ah_agents::zed_session::fixture as zed;

    let env = MigrationEnv::new();
    let mut log = FailureLog::new(SUITE, "ide-chat-sources");
    let home = env.root.join("ide-home");
    let user = copilot_chat::user_dir(&home, "Code");
    let flat = copilot_chat::write_workspace_session(&user, "w1", false);
    let logged = copilot_chat::write_workspace_session(&user, "w1", true);

    for (label, path) in [("inspect-flat", &flat), ("inspect-log", &logged)] {
        let inspect = env.ah(
            &mut log,
            label,
            &["--json", "session-file", "inspect", path_str(path)],
        );
        assert!(inspect.status.success(), "{label} succeeds");
        let summary = stdout_json(&inspect);
        assert_eq!(summary["agent"], "copilot-chat", "{label}");
        assert_eq!(summary["session_id"], copilot_chat::SESSION_ID, "{label}");
        #[cfg(unix)]
        assert_eq!(summary["cwd"], "/synthetic/workspace", "{label}");
        assert_eq!(summary["entry_type_counts"]["user_message"], 2, "{label}");
        assert_eq!(summary["entry_type_counts"]["tool_use"], 2, "{label}");
        assert_eq!(summary["entry_type_counts"]["tool_result"], 2, "{label}");
    }

    let list = env.ah(
        &mut log,
        "list",
        &[
            "--json",
            "session-file",
            "list",
            path_str(&user),
            "--agent",
            "copilot-chat",
        ],
    );
    assert!(list.status.success(), "list succeeds");
    let listed: Vec<String> = stdout_json(&list)
        .as_array()
        .expect("a list")
        .iter()
        .map(|file| file["path"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        listed,
        vec![path_str(&logged).to_string()],
        "the log is the session; the flat file beside it a copy"
    );

    let out = env.out_dir("copilot-chat-to-claude");
    let convert = env.ah(
        &mut log,
        "convert-copilot-chat",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "copilot-chat",
            path_str(&logged),
            "--to",
            "claude-code",
            "--output",
            path_str(&out),
            "--target-version",
            "2.1.300",
            "--cwd",
            path_str(&env.root),
        ],
    );
    assert!(
        convert.status.success(),
        "a Copilot Chat session converts to claude-code"
    );
    let (_, records) = single_converted(&out);
    let text = serde_json::to_string(&records).expect("records serialize");
    assert!(
        text.contains("Rename the helper"),
        "the prompt is converted"
    );
    assert!(
        text.contains("fn helper() {}"),
        "the model-side tool result is converted"
    );
    assert!(
        text.contains("synthetic ok"),
        "the view-side tool result too"
    );
    let ids = |kind: &str, key: &str| -> Vec<String> {
        records
            .iter()
            .flat_map(|record| record["message"]["content"].as_array().into_iter().flatten())
            .filter(|block| block["type"] == kind)
            .filter_map(|block| block[key].as_str().map(str::to_string))
            .collect()
    };
    let tool_use_ids = ids("tool_use", "id");
    assert_eq!(tool_use_ids.len(), 2, "two tool calls: {text}");
    assert_eq!(
        tool_use_ids,
        ids("tool_result", "tool_use_id"),
        "each call stays paired with its result"
    );

    let cascade_id = "5f0c3a52-0000-4000-8000-0000000000aa";
    let cascade = home.join(format!(".codeium/windsurf/cascade/{cascade_id}.pb"));
    write_protobuf(
        &cascade,
        cascade_id,
        Some("file:///synthetic/windsurf-workspace"),
        &[
            FixtureStep {
                step_type: step_type::USER_INPUT,
                status: 3,
                source: 4,
                created_at: 1_767_225_600,
                user_query: Some("Synthetic windsurf question".to_string()),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: 3,
                source: 2,
                created_at: 1_767_225_601,
                planner: Some((
                    "Synthetic windsurf answer".to_string(),
                    String::new(),
                    Vec::new(),
                )),
                ..FixtureStep::default()
            },
        ],
    );
    let inspect = env.ah(
        &mut log,
        "inspect-cascade",
        &["--json", "session-file", "inspect", path_str(&cascade)],
    );
    assert!(inspect.status.success(), "inspect of a Cascade succeeds");
    let summary = stdout_json(&inspect);
    assert_eq!(summary["agent"], "windsurf");
    assert_eq!(summary["session_id"], cascade_id);
    #[cfg(unix)]
    assert_eq!(summary["cwd"], "/synthetic/windsurf-workspace");
    assert_eq!(summary["entry_type_counts"]["user_message"], 1);

    for (label, from, to, input) in [
        (
            "convert-to-copilot-chat",
            "copilot-chat",
            "copilot-chat",
            &logged,
        ),
        ("convert-to-windsurf", "windsurf", "windsurf", &cascade),
    ] {
        let refused = env.ah(
            &mut log,
            label,
            &[
                "session-file",
                "convert",
                "--from",
                from,
                path_str(input),
                "--to",
                to,
                "--output",
                path_str(&env.out_dir(label)),
                // The synthetic workspace does not exist; the refusal is
                // about the target format.
                "--allow-missing-cwd",
            ],
        );
        assert!(!refused.status.success(), "{label} is refused");
        assert!(combined(&refused).contains("read-only"), "{label} says why");
    }
    // Zed: `threads.db` (many threads; unpinned, the newest with messages),
    // the legacy LMDB store and a text thread, each inspected by its path.
    let zed_threads = home.join("Library/Application Support/Zed/threads");
    let zed_db = zed::write_threads_db(&zed_threads);
    let zed_lmdb = zed::write_lmdb_store(&zed_threads);
    let zed_text = zed::write_text_thread(
        &home.join(".config/zed/conversations"),
        "Synthetic - 1",
        &zed::text_thread(),
    );
    for (label, path, session_id, users, tools, results) in [
        ("inspect-zed-db", &zed_db, zed::THREAD_ID, 1, 2, 3),
        (
            "inspect-zed-lmdb",
            &zed_lmdb,
            zed::LMDB_THREAD_IDS[0],
            1,
            1,
            1,
        ),
        ("inspect-zed-text", &zed_text, zed::TEXT_THREAD_ID, 1, 0, 0),
    ] {
        let inspect = env.ah(
            &mut log,
            label,
            &["--json", "session-file", "inspect", path_str(path)],
        );
        assert!(inspect.status.success(), "{label} succeeds");
        let summary = stdout_json(&inspect);
        assert_eq!(summary["agent"], "zed", "{label}");
        assert_eq!(summary["session_id"], session_id, "{label}");
        let count = |kind: &str| summary["entry_type_counts"][kind].as_u64().unwrap_or(0);
        assert_eq!(count("user_message"), users, "{label}");
        assert_eq!(count("tool_use"), tools, "{label}");
        assert_eq!(count("tool_result"), results, "{label}");
        if label != "inspect-zed-text" {
            #[cfg(unix)]
            assert_eq!(summary["cwd"], zed::WORKSPACE, "{label}");
        }
    }
    let list = env.ah(
        &mut log,
        "list-zed",
        &[
            "--json",
            "session-file",
            "list",
            path_str(&home),
            "--agent",
            "zed",
        ],
    );
    assert!(list.status.success(), "list --agent zed succeeds");
    let mut listed: Vec<String> = stdout_json(&list)
        .as_array()
        .expect("a list")
        .iter()
        .map(|file| file["path"].as_str().unwrap_or_default().to_string())
        .collect();
    listed.sort();
    let mut expected: Vec<String> = [&zed_db, &zed_lmdb, &zed_text]
        .iter()
        .map(|path| path_str(path).to_string())
        .collect();
    expected.sort();
    assert_eq!(
        listed, expected,
        "the stores and the text thread, not lock.mdb"
    );

    let out = env.out_dir("zed-to-claude");
    let convert = env.ah(
        &mut log,
        "convert-zed-lmdb",
        &[
            "--json",
            "session-file",
            "convert",
            "--from",
            "zed",
            path_str(&zed_lmdb),
            "--to",
            "claude-code",
            "--output",
            path_str(&out),
            "--target-version",
            "2.1.300",
            "--cwd",
            path_str(&env.root),
        ],
    );
    assert!(
        convert.status.success(),
        "a Zed LMDB thread converts to claude-code"
    );
    let (_, records) = single_converted(&out);
    let text = serde_json::to_string(&records).expect("records serialize");
    assert!(
        text.contains("Synthetic legacy question"),
        "the prompt is converted"
    );
    assert!(
        text.contains("synthetic listing"),
        "the tool result is converted"
    );
    let ids = |kind: &str, key: &str| -> Vec<String> {
        records
            .iter()
            .flat_map(|record| record["message"]["content"].as_array().into_iter().flatten())
            .filter(|block| block["type"] == kind)
            .filter_map(|block| block[key].as_str().map(str::to_string))
            .collect()
    };
    let tool_use_ids = ids("tool_use", "id");
    assert_eq!(tool_use_ids.len(), 1, "one tool call: {text}");
    assert_eq!(
        tool_use_ids,
        ids("tool_result", "tool_use_id"),
        "the call stays paired with its result"
    );

    let refused = env.ah(
        &mut log,
        "convert-to-zed",
        &[
            "session-file",
            "convert",
            "--from",
            "zed",
            path_str(&zed_db),
            "--to",
            "zed",
            "--output",
            path_str(&env.out_dir("convert-to-zed")),
            "--allow-missing-cwd",
        ],
    );
    assert!(!refused.status.success(), "converting to Zed is refused");
    assert!(combined(&refused).contains("read-only"), "and says why");
}
