// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A relaunched Claude Code session resumes the conversation its lost
//! execution had, even when the session's recorded history holds none of it.
//!
//! A dormant session's wake-up relaunches the agent in a workspace branched
//! from the session's own, seeded from the session's recorded history
//! (`specs/Session-Lifecycle.md` § Resume / Continuation). The history is a
//! projection of the agent's transcript that the recorder writes as the agent
//! works, so a process lost mid-turn (killed with the server under it) can
//! leave a transcript whose turns the history never received. Measured on a
//! downstream integration gate: the history held no turn of the first
//! execution, the relaunch had no seed, and Claude Code started a new
//! conversation with the wake-up prompt alone.
//!
//! The relaunch names the lost execution's working directory
//! (`--resume-recover-cwd`), and the launcher resumes the lost execution's own
//! transcript, under that directory's project key in the agent's home, when it
//! holds more of the conversation than the seed. "Own" is a positive
//! attribution in the execution-transcript record
//! (`$AH_HOME/session-execution-transcripts.jsonl`): the agent's home is
//! shared, so the directory can hold other sessions' transcripts, and the
//! user's own in a host home, which are never taken.
//!
//! MOCKS, JUSTIFIED. The agent is a deterministic stand-in pinned through the
//! production `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. It
//! reports the arguments it was started with and the transcript it was asked
//! to resume, which is what the real Claude Code reads. The launcher, its
//! agent home and the transcript files are real.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "agent-resume-recovers-lost-transcript";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Variables of the test runner's own environment that would send the
/// launch somewhere else.
const AMBIENT: &[&str] = &[
    "IN_AGENT_SHELL",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_PROVIDER",
    "AH_BRANCH_TASK_ID",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "CLAUDE_CONFIG_DIR",
    "_AH_TEST_HOME",
];

/// Claude Code's project key for `path`: every character outside
/// `[A-Za-z0-9]` becomes `-` (paths here are short and ASCII).
fn project_key(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The lost execution's transcript, as Claude Code wrote it: the prompt, a
/// tool call and its result, and a record of another kind, all under the
/// lost execution's working directory and session ID.
fn lost_transcript(lost_cwd: &Path, session_id: &str) -> String {
    let cwd = lost_cwd.to_string_lossy();
    [
        serde_json::json!({"type": "user", "uuid": "u1", "parentUuid": null, "isSidechain": false,
            "sessionId": session_id, "cwd": cwd,
            "message": {"role": "user", "content": "Read a.txt, then report."}}),
        serde_json::json!({"type": "attachment", "uuid": "a1", "parentUuid": "u1",
            "sessionId": session_id, "cwd": cwd}),
        serde_json::json!({"type": "assistant", "uuid": "t1", "parentUuid": "a1", "isSidechain": false,
            "sessionId": session_id, "cwd": cwd,
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_0000", "name": "Read",
                 "input": {"file_path": "/work/a.txt"}}]}}),
        serde_json::json!({"type": "user", "uuid": "r1", "parentUuid": "t1", "isSidechain": false,
            "sessionId": session_id, "cwd": cwd,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_0000", "content": "contents of a.txt"}]}}),
    ]
    .iter()
    .map(|record| format!("{record}\n"))
    .collect()
}

/// A stand-in for the `claude` CLI: answers the `--version` probe, and
/// otherwise writes its arguments, one per line, to `args.txt` in `observed`
/// and copies the transcript `--resume <id>` names, from the Claude home it
/// runs with, to `resumed.jsonl` there.
fn fake_agent(dir: &Path, observed: &Path) -> PathBuf {
    let script = dir.join("fake-claude");
    let observed = observed.display();
    ah_test_process_tree::write_executable(
        &script,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi
mkdir -p "{observed}"
: > "{observed}/args.txt"
resume=""
take=""
for arg in "$@"; do
  printf '%s\n' "$arg" >> "{observed}/args.txt"
  if [ -n "$take" ]; then resume="$arg"; take=""; fi
  if [ "$arg" = "--resume" ]; then take=1; fi
done
echo "$PWD" > "{observed}/pwd.txt"
[ -t 0 ] || cat > "{observed}/stdin.txt"
if [ -n "$resume" ]; then
  found=$(find "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/projects" -name "$resume.jsonl" | head -1)
  [ -n "$found" ] && cp "$found" "{observed}/resumed.jsonl" && echo "$found" > "{observed}/resumed-path.txt"
fi
# A fresh conversation writes its transcript, as Claude Code does: under the
# id the launch names (`--session-id`), or else under one it makes up itself,
# opening with the prompt it was given (its stdin, else its last argument).
named=""
take_id=""
for arg in "$@"; do
  if [ -n "$take_id" ]; then named="$arg"; take_id=""; fi
  if [ "$arg" = "--session-id" ]; then take_id=1; fi
  last="$arg"
done
if [ -z "$resume" ]; then
  if [ -z "$named" ]; then
    named=$(cat /proc/sys/kernel/random/uuid 2>/dev/null || uuidgen | tr 'A-Z' 'a-z')
  fi
  echo "$named" > "{observed}/conversation.txt"
  prompt="$(cat "{observed}/stdin.txt" 2>/dev/null)"
  [ -n "$prompt" ] || prompt="$last"
  prompt_json=$(printf '%s' "$prompt" | sed -e ':a' -e 'N' -e '$!ba' -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/\n/\\n/g')
  project="${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/projects/$(printf '%s' "$PWD" | sed 's/[^A-Za-z0-9]/-/g')"
  mkdir -p "$project"
  # Another session in the same directory, started at the same time, whose
  # prompt goes on past this launch's: written first, so it is there before
  # this launch's own transcript.
  if [ -n "$FAKE_FOREIGN_PROMPT" ]; then
    foreign=$(cat /proc/sys/kernel/random/uuid 2>/dev/null || uuidgen | tr 'A-Z' 'a-z')
    echo "$foreign" > "{observed}/foreign.txt"
    printf '%s\n' \
      "{{\"type\":\"user\",\"sessionId\":\"$foreign\",\"cwd\":\"$PWD\",\"message\":{{\"role\":\"user\",\"content\":\"$FAKE_FOREIGN_PROMPT\"}}}}" \
      > "$project/$foreign.jsonl"
  fi
  printf '%s\n' \
    "{{\"type\":\"user\",\"sessionId\":\"$named\",\"cwd\":\"$PWD\",\"message\":{{\"role\":\"user\",\"content\":\"$prompt_json\"}}}}" \
    "{{\"type\":\"assistant\",\"sessionId\":\"$named\",\"cwd\":\"$PWD\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"toolu_0000\",\"name\":\"Read\",\"input\":{{}}}}]}}}}" \
    "{{\"type\":\"user\",\"sessionId\":\"$named\",\"cwd\":\"$PWD\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_0000\",\"content\":\"first result\"}}]}}}}" \
    > "$project/$named.jsonl"
  # Stay up, as an agent does, past the launcher's settle window, so the
  # launcher attributes the transcript while the launch runs.
  sleep 5
fi
exit 0
"#
        ),
    )
    .expect("write the fake agent");
    script
}

fn init_git_repo(path: &Path) {
    std::fs::create_dir_all(path).expect("create repo");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.invalid"],
        &["config", "user.name", "Test"],
        &["config", "commit.gpgsign", "false"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(path)
            .reliable_output()
            .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
}

/// The world of one relaunch: an AH home whose managed Claude home holds the
/// lost execution's transcript under the lost working directory's key, and
/// the branched working directory the relaunch runs in.
struct Relaunch {
    _root: TempDir,
    claude_dir: PathBuf,
    lost_cwd: PathBuf,
    relaunch_cwd: PathBuf,
    observed: PathBuf,
}

/// A fresh Agent Harbor session id for one test's launches. Each test has
/// its own: launches of one session share per-session state (the request
/// capture directory, say), and the tests run concurrently.
fn new_session() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string()
}
/// The lost execution's own native session.
const LOST_ID: &str = "3f2b6a4e-0c1d-4e5f-8a9b-0c1d2e3f4a5b";
/// An unrelated native session in the same directory: older, longer.
const UNRELATED_ID: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// How the relaunch is set up.
#[derive(Clone, Copy)]
struct Setup {
    /// Name the lost execution's directory (`--resume-recover-cwd`).
    recover: bool,
    /// Attribute the lost transcript to the session in the
    /// execution-transcript record.
    attribute: bool,
    /// Launch with a prompt snapshot whose first turn has task fragments.
    snapshot: bool,
}

/// The task fragments the prompt snapshot puts in front of the first turn.
const TASK_FRAGMENTS: &str = "TASK FRAGMENTS OF THE SESSION";

fn prompt_snapshot(path: &Path) {
    let system_text = "The session's system text.";
    let snapshot = serde_json::json!({
        "format": ah_prompt_assembly::snapshot::PROMPT_SNAPSHOT_FORMAT,
        "role": "default",
        "tier": "full",
        "delivery": "append",
        "system_text": system_text,
        "system_sha256": ah_prompt_assembly::snapshot::sha256_hex(system_text),
        "task_text": TASK_FRAGMENTS,
        "base_reference": "",
        "role_reference": "",
    });
    std::fs::write(path, snapshot.to_string()).expect("write the prompt snapshot");
}

fn relaunch(log: &mut FailureLog, setup: Setup, passthrough: &[&str]) -> Relaunch {
    let session = new_session();
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let developer_home = base.join("developer-home");
    let ah_home = base.join("ah-home");
    let lost_cwd = base.join("lost-worktree");
    let relaunch_cwd = base.join("branched-worktree");
    for dir in [&developer_home, &ah_home, &lost_cwd] {
        std::fs::create_dir_all(dir).expect("create fixture dir");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    init_git_repo(&relaunch_cwd);
    let claude_dir = ah_home.join("agents/claude/.claude");
    let lost_project = claude_dir.join("projects").join(project_key(&lost_cwd));
    std::fs::create_dir_all(&lost_project).expect("lost project dir");
    let lost_path = lost_project.join(format!("{LOST_ID}.jsonl"));
    std::fs::write(&lost_path, lost_transcript(&lost_cwd, LOST_ID))
        .expect("write the lost transcript");
    // Another conversation in the same directory, older and longer: another
    // session's, or the user's own.
    let unrelated_path = lost_project.join(format!("{UNRELATED_ID}.jsonl"));
    let unrelated: String = (1..=6)
        .map(|n| {
            format!(
                "{}\n",
                serde_json::json!({"type": "user", "sessionId": UNRELATED_ID,
                    "cwd": lost_cwd.to_string_lossy(), "isSidechain": false,
                    "message": {"role": "user", "content": format!("UNRELATED TURN {n}")}})
            )
        })
        .collect();
    std::fs::write(&unrelated_path, unrelated).expect("write the unrelated transcript");
    std::fs::File::options()
        .write(true)
        .open(&unrelated_path)
        .and_then(|file| {
            file.set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_767_225_600),
            )
        })
        .expect("age the unrelated transcript");
    if setup.attribute {
        let record = serde_json::json!({"agent": "claude-code", "native_session_id": LOST_ID,
            "native_path": lost_path, "session_id": session,
            "recorded_at": "2026-11-28T00:00:00Z"});
        // Another session's attribution of the unrelated transcript is not
        // this session's.
        let other = serde_json::json!({"agent": "claude-code", "native_session_id": UNRELATED_ID,
            "native_path": unrelated_path, "session_id": "another-session",
            "recorded_at": "2026-11-28T00:00:01Z"});
        std::fs::write(
            ah_home.join("session-execution-transcripts.jsonl"),
            format!("{record}\n{other}\n"),
        )
        .expect("write the execution-transcript record");
    }
    let snapshot_path = base.join("prompt-snapshot.json");
    prompt_snapshot(&snapshot_path);
    let observed = base.join("observed");
    let agent = fake_agent(&base, &observed);

    let mut command = Command::new(ah_bin());
    for name in AMBIENT {
        command.env_remove(name);
    }
    command
        .args(["claude", "--no-record", "--non-interactive", "--no-sandbox"])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&relaunch_cwd);
    if setup.recover {
        command.arg("--resume-recover-cwd").arg(&lost_cwd);
    }
    if setup.snapshot {
        command.arg("--prompt-snapshot").arg(&snapshot_path);
    }
    command
        .arg("Call trace_info again.")
        .arg("--")
        .args(passthrough)
        .current_dir(&relaunch_cwd)
        .env("HOME", &developer_home)
        .env("AH_HOME", &ah_home)
        .env("AH_CACHE_HOME", ah_home.join("cache"))
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("AH_SESSION_ID", &session)
        // The launch owns the session id, as a recorder's or the daemon's
        // launch does, rather than starting a sub-session of an enclosing one.
        .env(
            "AH_LAUNCH_REPORTING_CONTEXT",
            serde_json::json!({"session_id": session, "reuse_prompt": true}).to_string(),
        )
        .env("AH_LOG_LEVEL", "error");
    let out = command.reliable_output().expect("run ah claude");
    log.output("relaunch", &out);
    assert!(
        out.status.success() && observed.join("args.txt").exists(),
        "the launch failed or the agent never ran:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Relaunch {
        _root: root,
        claude_dir,
        lost_cwd,
        relaunch_cwd,
        observed,
    }
}

fn args_of(relaunch: &Relaunch) -> Vec<String> {
    std::fs::read_to_string(relaunch.observed.join("args.txt"))
        .expect("the agent's arguments")
        .lines()
        .map(str::to_string)
        .collect()
}

fn resumed_records(world: &Relaunch) -> Option<Vec<serde_json::Value>> {
    let resumed = std::fs::read_to_string(world.observed.join("resumed.jsonl")).ok()?;
    Some(
        resumed
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON record"))
            .collect(),
    )
}

/// The history held no turn of the lost execution, so the relaunch has no
/// seed and no resume argument; the lost execution's own transcript is on
/// disk, attributed to the session, beside an older and longer unrelated
/// one. The agent resumes a copy of the lost execution's transcript under
/// the relaunch's own project key, with the relaunch's working directory and
/// the new session ID recorded; the unrelated one is not taken, and the
/// transcript it came from is left as it was.
///
/// Fails before the fix: the launcher refuses `--resume-recover-cwd`, and,
/// without it, the agent starts with no `--resume`, a new conversation.
///
/// @tag ah-cli
/// @tag integration
/// @tag session-lifecycle
#[test]
fn a_relaunch_with_an_empty_history_resumes_the_lost_executions_own_transcript() {
    let mut log = FailureLog::new(SUITE, "empty-history");
    let setup = Setup {
        recover: true,
        attribute: true,
        snapshot: false,
    };
    let world = relaunch(&mut log, setup, &[]);
    let args = args_of(&world);
    log.note(&format!("args: {args:?}"));
    let resumed_id = args
        .iter()
        .position(|arg| arg == "--resume")
        .and_then(|index| args.get(index + 1))
        .unwrap_or_else(|| panic!("the agent resumes a session: {args:?}"));
    uuid::Uuid::parse_str(resumed_id).expect("a session ID");
    assert_ne!(
        resumed_id, LOST_ID,
        "a copy under a fresh ID, not the lost transcript"
    );
    assert_eq!(
        args.iter().filter(|arg| *arg == "--resume").count(),
        1,
        "one resume: {args:?}"
    );
    let resumed_path = std::fs::read_to_string(world.observed.join("resumed-path.txt"))
        .expect("where the agent found the session it resumes");
    assert!(
        resumed_path.trim().starts_with(
            &world
                .claude_dir
                .join("projects")
                .join(project_key(&world.relaunch_cwd))
                .to_string_lossy()
                .into_owned()
        ),
        "under the relaunch's project key: {resumed_path}"
    );
    let records = resumed_records(&world).expect("the agent found the session it resumes");
    assert_eq!(records.len(), 4, "the whole lost transcript: {records:?}");
    for record in &records {
        assert_eq!(record["cwd"], world.relaunch_cwd.to_string_lossy().as_ref());
        assert_eq!(record["sessionId"], resumed_id.as_str());
    }
    let text = serde_json::to_string(&records).expect("serialize");
    assert!(
        text.contains("Read a.txt, then report.") && text.contains("toolu_0000"),
        "{text}"
    );
    assert!(
        !text.contains("UNRELATED TURN"),
        "the unrelated transcript is not taken: {text}"
    );
    let lost_project = world.claude_dir.join("projects").join(project_key(&world.lost_cwd));
    assert_eq!(
        std::fs::read_to_string(lost_project.join(format!("{LOST_ID}.jsonl"))).expect("lost"),
        lost_transcript(&world.lost_cwd, LOST_ID),
        "the lost transcript is not changed"
    );
}

/// The scenario of a review: the lost execution's transcript is not
/// attributed to the session, and an older but longer unrelated
/// conversation sits under the same project key. Nothing is recovered: the
/// relaunch is launched as it would be without the flag, and neither
/// transcript is resumed.
///
/// Fails before the attribution rule: the longer unrelated transcript was
/// resumed.
///
/// @tag ah-cli
/// @tag integration
/// @tag session-lifecycle
#[test]
fn an_unattributed_transcript_is_never_resumed() {
    let mut log = FailureLog::new(SUITE, "unattributed");
    let setup = Setup {
        recover: true,
        attribute: false,
        snapshot: false,
    };
    let world = relaunch(&mut log, setup, &[]);
    let args = args_of(&world);
    log.note(&format!("args: {args:?}"));
    assert!(
        !args.iter().any(|arg| arg == "--resume"),
        "nothing is resumed: {args:?}"
    );
    assert!(resumed_records(&world).is_none());
}

/// Without a lost execution to recover from, the relaunch is launched as
/// before: no resume is invented, and the arguments it was given are passed
/// through.
///
/// @tag ah-cli
/// @tag integration
/// @tag session-lifecycle
#[test]
fn a_relaunch_that_names_no_lost_execution_resumes_nothing() {
    let mut log = FailureLog::new(SUITE, "no-recovery");
    let setup = Setup {
        recover: false,
        attribute: true,
        snapshot: false,
    };
    let world = relaunch(&mut log, setup, &["--verbose"]);
    let args = args_of(&world);
    log.note(&format!("args: {args:?}"));
    assert!(!args.iter().any(|arg| arg == "--resume"), "{args:?}");
    assert!(args.iter().any(|arg| arg == "--verbose"), "{args:?}");
    assert!(resumed_records(&world).is_none());
}

/// The prompt the agent was given, from its argv or its stdin.
fn prompt_seen(world: &Relaunch) -> String {
    let args = args_of(world).join("\n");
    let stdin = std::fs::read_to_string(world.observed.join("stdin.txt")).unwrap_or_default();
    format!("{args}\n{stdin}")
}

/// A relaunch that names a lost execution but recovers nothing (no
/// attribution) is a fresh launch: its first turn is composed with the
/// session's task fragments, as any other launch's is. One that recovers is
/// a continuation, whose first turn is in the recovered conversation: its
/// prompt is the wake-up alone.
///
/// Fails before the review fix: naming a lost execution dropped the task
/// fragments whether or not anything was recovered.
///
/// @tag ah-cli
/// @tag integration
/// @tag session-lifecycle
#[test]
fn the_first_turn_is_composed_unless_a_recovery_happened() {
    let mut log = FailureLog::new(SUITE, "first-turn");
    let fresh = relaunch(
        &mut log,
        Setup {
            recover: true,
            attribute: false,
            snapshot: true,
        },
        &[],
    );
    let seen = prompt_seen(&fresh);
    log.note(&format!("fresh: {seen}"));
    assert!(seen.contains("Call trace_info again."), "{seen}");
    assert!(
        seen.contains(TASK_FRAGMENTS),
        "nothing recovered: the fragments are composed: {seen}"
    );

    let recovered = relaunch(
        &mut log,
        Setup {
            recover: true,
            attribute: true,
            snapshot: true,
        },
        &[],
    );
    let seen = prompt_seen(&recovered);
    log.note(&format!("recovered: {seen}"));
    assert!(resumed_records(&recovered).is_some(), "a recovery happened");
    assert!(seen.contains("Call trace_info again."), "{seen}");
    assert!(
        !seen.contains(TASK_FRAGMENTS),
        "a continuation: no composed first turn: {seen}"
    );
}

/// Where a launch of [`launch_in`] runs: the test's root and stand-in agent,
/// and the session it runs as.
struct World<'a> {
    base: &'a Path,
    agent: &'a Path,
    session: &'a str,
    /// The prompt of a foreign transcript the stand-in writes beside its own.
    foreign_prompt: Option<&'a str>,
}

/// Run `ah claude` in `cwd` for the world's session with `prompt` and `extra`
/// launcher arguments, against the stand-in agent; the agent's arguments.
fn launch_in(
    log: &mut FailureLog,
    world: &World<'_>,
    label: &str,
    prompt: &str,
    cwd: &Path,
    extra: &[&std::ffi::OsStr],
) -> Vec<String> {
    let World {
        base,
        agent,
        session,
        foreign_prompt,
    } = *world;
    let observed = base.join("observed");
    let _ = std::fs::remove_dir_all(&observed);
    let mut command = Command::new(ah_bin());
    for name in AMBIENT {
        command.env_remove(name);
    }
    command
        .args(["claude", "--no-record", "--non-interactive", "--no-sandbox"])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(cwd)
        .args(extra)
        .arg(prompt)
        .arg("--")
        .current_dir(cwd)
        .env("HOME", base.join("developer-home"))
        .env("AH_HOME", base.join("ah-home"))
        .env("AH_CACHE_HOME", base.join("ah-home/cache"))
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", agent)
        .env("AH_SESSION_ID", session)
        // The launch owns the session id, as a recorder's or the daemon's
        // launch does, rather than starting a sub-session of an enclosing one.
        .env(
            "AH_LAUNCH_REPORTING_CONTEXT",
            serde_json::json!({"session_id": session, "reuse_prompt": true}).to_string(),
        )
        .env("AH_LOG_LEVEL", "error");
    if let Some(foreign) = foreign_prompt {
        command.env("FAKE_FOREIGN_PROMPT", foreign);
    }
    let out = command.reliable_output().expect("run ah claude");
    log.output(label, &out);
    assert!(
        out.status.success(),
        "{label}: the launch failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read_to_string(observed.join("args.txt"))
        .unwrap_or_else(|error| panic!("{label}: the agent never ran: {error}"))
        .lines()
        .map(str::to_string)
        .collect()
}

/// The whole chain, with nothing written by hand but the stand-in agent: a
/// fresh launch of a session is given no `--session-id` (that flag is the
/// monitor bootstrap's alone), the agent names its conversation itself and
/// writes its transcript, opening with the prompt; the launcher attributes
/// that transcript to the session, and not an older, longer unrelated one
/// beside it. A relaunch in a branched directory that names the lost one
/// recovers it.
///
/// @tag ah-cli
/// @tag integration
/// @tag session-lifecycle
#[test]
fn a_launch_names_and_attributes_its_transcript_for_a_later_relaunch() {
    let mut log = FailureLog::new(SUITE, "named-launch");
    let session = new_session();
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    for dir in ["developer-home", "ah-home"] {
        std::fs::create_dir_all(base.join(dir)).expect("fixture dir");
    }
    std::fs::write(base.join("ah-home/config.toml"), "").expect("empty AH config");
    let first = base.join("first-worktree");
    let branched = base.join("branched-worktree");
    init_git_repo(&first);
    init_git_repo(&branched);
    let agent = fake_agent(&base, &base.join("observed"));
    let claude_dir = base.join("ah-home/agents/claude/.claude");
    let first_project = claude_dir.join("projects").join(project_key(&first));
    std::fs::create_dir_all(&first_project).expect("project");
    let unrelated: String = (1..=6)
        .map(|n| {
            format!(
                "{}\n",
                serde_json::json!({"type": "user", "sessionId": UNRELATED_ID,
                    "cwd": first.to_string_lossy(),
                    "message": {"role": "user", "content": format!("UNRELATED TURN {n}")}})
            )
        })
        .collect();
    std::fs::write(
        first_project.join(format!("{UNRELATED_ID}.jsonl")),
        unrelated,
    )
    .expect("unrelated");

    let world = World {
        base: &base,
        agent: &agent,
        session: &session,
        foreign_prompt: None,
    };
    let args = launch_in(
        &mut log,
        &world,
        "first launch",
        "FIRST LAUNCH PROMPT",
        &first,
        &[],
    );
    assert!(
        !args.iter().any(|arg| arg == "--session-id"),
        "the launcher adds no --session-id to an unarmed launch: {args:?}"
    );
    let named = std::fs::read_to_string(base.join("observed/conversation.txt"))
        .expect("the agent named its conversation")
        .trim()
        .to_string();
    let transcript = first_project.join(format!("{named}.jsonl"));
    assert!(transcript.is_file(), "the agent wrote its transcript");
    let record = std::fs::read_to_string(base.join("ah-home/session-execution-transcripts.jsonl"))
        .expect("the execution-transcript record");
    assert!(
        record.contains(&named) && record.contains(&session),
        "the named transcript is attributed to the session: {record}"
    );

    let args = launch_in(
        &mut log,
        &world,
        "relaunch",
        "Call trace_info again.",
        &branched,
        &[
            std::ffi::OsStr::new("--resume-recover-cwd"),
            first.as_os_str(),
        ],
    );
    let resumed = std::fs::read_to_string(base.join("observed/resumed.jsonl"))
        .unwrap_or_else(|_| panic!("the relaunch resumes a session: {args:?}"));
    assert!(
        resumed.contains("FIRST LAUNCH PROMPT") && resumed.contains("first result"),
        "{resumed}"
    );
    assert!(!resumed.contains("UNRELATED TURN"), "{resumed}");
}

/// A launch with a short prompt, while another session in the same
/// directory starts with a prompt that goes on past it and writes its
/// transcript first: the launcher attributes the launch's own transcript and
/// not the foreign one.
///
/// Fails on an attribution by containment: both transcripts contain the
/// prompt, so the launch's own was ambiguous and nothing was attributed.
///
/// @tag ah-cli
/// @tag integration
/// @tag session-lifecycle
#[test]
fn a_foreign_transcript_with_a_superset_prompt_is_not_attributed() {
    let mut log = FailureLog::new(SUITE, "superset-prompt");
    let session = new_session();
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    for dir in ["developer-home", "ah-home"] {
        std::fs::create_dir_all(base.join(dir)).expect("fixture dir");
    }
    std::fs::write(base.join("ah-home/config.toml"), "").expect("empty AH config");
    let cwd = base.join("worktree");
    init_git_repo(&cwd);
    let agent = fake_agent(&base, &base.join("observed"));
    let world = World {
        base: &base,
        agent: &agent,
        session: &session,
        foreign_prompt: Some("Wake up. Then refactor the parser."),
    };
    launch_in(&mut log, &world, "launch", "Wake up.", &cwd, &[]);
    let own = std::fs::read_to_string(base.join("observed/conversation.txt"))
        .expect("the agent named its conversation");
    let foreign = std::fs::read_to_string(base.join("observed/foreign.txt"))
        .expect("the foreign transcript was written");
    let record = std::fs::read_to_string(base.join("ah-home/session-execution-transcripts.jsonl"))
        .unwrap_or_default();
    log.note(&format!("record: {record}"));
    assert!(
        record.contains(own.trim()),
        "the launch's own transcript is attributed: {record}"
    );
    assert!(
        !record.contains(foreign.trim()),
        "the foreign one is not: {record}"
    );
}
