// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session-file audit`, the import dry run, over synthetic native stores
//! (`specs/Fleet-Session-Archive.md` §6, milestone FSA1 of
//! `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`).
//!
//! Each test builds a home directory holding a store of every format
//! `ah session-file` reads (Claude Code, Codex, Gemini CLI, Qwen Code, Grok,
//! Copilot, AntiGravity, Goose, OpenCode) and runs the real `ah` binary on it
//! with `--root`, so the audit runs its real discovery, its real worker
//! processes and the real converters, through all four import phases
//! (parse, provenance, AHR conversion, index text), against real files:
//!
//! - `clean_store_reports_every_format_and_no_failures` is the negative
//!   control: one well-formed session per format, every record converted,
//!   zero failures in every phase, and the counts (sessions, files, bytes,
//!   records) equal to what the fixture holds.
//! - `planted_faults_are_counted_per_file_and_never_leak_content` adds a
//!   malformed record (counted, not fatal), unknown record types, a
//!   converter panic and a worker abort (each caught per file: every other
//!   session is still audited), an empty transcript (empty, not failed), the
//!   test pollution an import excludes (Codex `mock-agent` and
//!   `mock-api-server` rollouts, a temporary working directory; counted
//!   apart, not as failures) and a file still being written (left out as
//!   `active`). A secret marker sits in record content, in a tool argument's
//!   nested `type`, in a working directory, in a project directory name, in
//!   the extension of a non-session store file, in a version field and in the
//!   planted panic's message; it must appear (in any letter case) in neither
//!   the text nor the JSON output, stdout or stderr, and neither may any
//!   store path. Record type values and field names that are plain
//!   identifiers are reported by design (they are the format's schema), so
//!   the marker is not planted there.
//! - `worker_crashes_are_classified_and_leave_no_crash_dump` crashes workers
//!   the ways a converter or the C code under it can (a hardware fault, a
//!   stack overflow, an abort, and on Windows a fault after the worker's own
//!   guards are gone): each costs its session only, is reported with how
//!   the worker died, and leaves no crash dump of the worker's memory.
//! - `parent_crash_while_planning_leaves_no_crash_dump` crashes the audit
//!   itself while discovery plans (a fault and an abort, as the SQLite code
//!   that lists a store's sessions could): the audit ends with the crash,
//!   through the same guards, and leaves no crash dump of its memory; an
//!   ordinary error is still reported as one.
//!
//! Fixtures are synthetic, written here from each format's documented record
//! shapes (the watchers' module docs in `crates/ah-agents/src/session_watchers/`);
//! the Goose and OpenCode SQLite stores are produced by `ah session-file
//! convert` from a Claude Code session outside the store, by Agent Harbor's
//! own writers.
//! No real transcript is read.
//!
//! Mock justification: the one stand-in is the panic trigger. No input is
//! known that makes a converter panic (finding and fixing those is what the
//! audit is for), so the test plants one through `AH_SESSION_AUDIT_FAULT`, a
//! fault-injection switch compiled into `ah` and inert unless set
//! (`session_audit::fault_injection`): `panic:<marker>` panics while auditing
//! a file containing `<marker>`, with a message quoting the record the way a
//! real slicing panic would, and `abort:<marker>` aborts the worker process
//! the way any panic does in a `panic = "abort"` release build. Everything
//! else is the production code path.

#[path = "common/cursor_fixture.rs"]
mod cursor_fixture;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use failure_log::FailureLog;
use serde_json::{Value, json};

/// Must never appear in any output.
const SECRET: &str = "SECRETMARKERzqxv";

const CLAUDE_VERSION: &str = "2.1.300";
const CODEX_VERSION: &str = "0.153.3";
const QWEN_VERSION: &str = "0.19.9";
const COPILOT_VERSION: &str = "1.0.40";

/// The Claude Code session converted into the SQLite stores.
const SOURCE_SESSION: &str = "0b0e2f8e-9999-4999-8999-000000000009";

const PANIC_TRIGGER: &str = "AUDITPANICTRIGGER";
const ABORT_TRIGGER: &str = "AUDITABORTTRIGGER";
const SEGFAULT_TRIGGER: &str = "AUDITSEGFAULTTRIGGER";
const STACK_TRIGGER: &str = "AUDITSTACKOVERFLOWTRIGGER";
const UNGUARDED_TRIGGER: &str = "AUDITUNGUARDEDTRIGGER";
const PLANNING_SEGFAULT_TRIGGER: &str = "AUDITPLANNINGSEGFAULTTRIGGER";
const PLANNING_ABORT_TRIGGER: &str = "AUDITPLANNINGABORTTRIGGER";

/// How long one `ah` run may take before the test fails.
const AH_TIMEOUT: Duration = Duration::from_secs(300);

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("ah").to_path_buf()
}

/// A synthetic home directory with native stores in it.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    /// An empty `HOME` for the `ah` process itself.
    process_home: PathBuf,
    /// Native record lines written per agent, for the expected counts.
    lines: std::collections::BTreeMap<&'static str, u64>,
    /// Bytes written per agent.
    bytes: std::collections::BTreeMap<&'static str, u64>,
    /// Sessions written per agent.
    sessions: std::collections::BTreeMap<&'static str, u64>,
}

fn jsonl(records: &[Value]) -> String {
    records.iter().map(|record| format!("{record}\n")).collect()
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("create fixture directory");
        let root = dir.path().join("store-home");
        let process_home = dir.path().join("process-home");
        std::fs::create_dir_all(&root).expect("create store home");
        std::fs::create_dir_all(&process_home).expect("create process home");
        Self {
            _dir: dir,
            root,
            process_home,
            lines: Default::default(),
            bytes: Default::default(),
            sessions: Default::default(),
        }
    }

    /// Write a session file of `agent` and count it.
    fn write(&mut self, agent: &'static str, relative: &str, content: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().expect("session file has a parent"))
            .expect("create session directory");
        std::fs::write(&path, content).expect("write session file");
        *self.lines.entry(agent).or_default() +=
            content.lines().filter(|line| !line.trim().is_empty()).count() as u64;
        *self.bytes.entry(agent).or_default() += content.len() as u64;
        *self.sessions.entry(agent).or_default() += 1;
        path
    }

    /// The `ah` process's temporary directory.
    fn process_tmp(&self) -> PathBuf {
        let tmp = self.process_home.join("tmp");
        std::fs::create_dir_all(&tmp).expect("create the process temporary directory");
        tmp
    }

    /// Run `ah` with an isolated environment and log its output.
    fn ah(&self, log: &mut FailureLog, label: &str, args: &[&str], fault: Option<&str>) -> Output {
        let mut command = Command::new(ah_bin());
        command
            .args(args)
            .current_dir(&self.process_home)
            .env("HOME", &self.process_home)
            // Its own temporary directory, to check the audit leaves nothing
            // behind there.
            .env("TMPDIR", self.process_tmp())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("COPILOT_HOME")
            .env_remove("GEMINI_DIR")
            .env_remove("AH_SESSION_AUDIT_FAULT");
        if let Some(fault) = fault {
            command.env("AH_SESSION_AUDIT_FAULT", fault);
        }
        // Started the way a PowerShell or Explorer user starts it, with the
        // default error mode: a child inherits its parent's, and Git Bash
        // (which runs the test recipes) starts its children with Windows
        // Error Reporting already off (`SEM_NOGPFAULTERRORBOX`), which
        // would hide a worker that leaves a crash dump.
        // https://learn.microsoft.com/windows/win32/procthread/process-creation-flags
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_DEFAULT_ERROR_MODE);
        }
        let output = run_bounded(command, AH_TIMEOUT);
        log.note(&format!("ah {}", args.join(" ")));
        log.output(label, &output);
        output
    }

    /// Backdate every file, so that none counts as still being written.
    fn settle(&self) {
        let past = SystemTime::now() - Duration::from_secs(3600);
        for entry in walk(&self.root) {
            let file =
                std::fs::File::options().write(true).open(&entry).expect("open fixture file");
            file.set_modified(past).expect("backdate fixture file");
        }
    }

    fn audit_json(&self, log: &mut FailureLog, fault: Option<&str>) -> (Output, Value) {
        self.audit_json_with(log, &[], fault)
    }

    /// `audit --json` with `extra` arguments.
    fn audit_json_with(
        &self,
        log: &mut FailureLog,
        extra: &[&str],
        fault: Option<&str>,
    ) -> (Output, Value) {
        let root = self.root.to_string_lossy().into_owned();
        let mut args = vec![
            "session-file",
            "audit",
            "--root",
            &root,
            "--jobs",
            "2",
            "--json",
        ];
        args.extend_from_slice(extra);
        let output = self.ah(log, "audit --json", &args, fault);
        assert!(
            output.status.success(),
            "audit --json failed; see the test log"
        );
        let report: Value =
            serde_json::from_slice(&output.stdout).expect("audit --json prints one JSON document");
        (output, report)
    }

    fn audit_text(&self, log: &mut FailureLog, fault: Option<&str>) -> Output {
        let root = self.root.to_string_lossy().into_owned();
        let output = self.ah(
            log,
            "audit",
            &["session-file", "audit", "--root", &root, "--jobs", "2"],
            fault,
        );
        assert!(output.status.success(), "audit failed; see the test log");
        output
    }

    /// The native session of each format, every record of which converts.
    fn add_clean_sessions(&mut self, log: &mut FailureLog) {
        self.add_claude(
            ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-000000000001.jsonl",
            "/work/proj",
            &[],
        );
        self.add_codex(
            ".codex/sessions/2026/10/01/rollout-2026-10-01T00-00-00-0b0e2f8e-2222-4222-8222-000000000002.jsonl",
            "codex_cli_rs",
        );
        self.write(
            "gemini",
            ".gemini/tmp/proj/chats/session-2026-10-01T00-00-0b0e2f8e.jsonl",
            &jsonl(&[
                json!({"sessionId": "0b0e2f8e-3333-4333-8333-000000000003", "projectHash": "h",
                       "startTime": "2026-10-01T00:00:00Z", "lastUpdated": "2026-10-01T00:01:00Z"}),
                json!({"id": "m1", "type": "user", "content": format!("list files {SECRET}"),
                       "timestamp": "2026-10-01T00:00:01Z"}),
                json!({"id": "m2", "type": "gemini", "content": "Listing.",
                       "toolCalls": [{"id": "c1", "name": "run_shell_command",
                                      "args": {"command": "ls", "type": SECRET},
                                      "result": format!("out {SECRET}"), "status": "success",
                                      "timestamp": "2026-10-01T00:00:02Z"}],
                       "timestamp": "2026-10-01T00:00:02Z"}),
            ]),
        );
        self.write(
            "qwen",
            ".qwen/projects/-work-proj/chats/0b0e2f8e-4444-4444-8444-000000000004.jsonl",
            &jsonl(&[
                json!({"uuid": "q1", "parentUuid": null, "sessionId": "0b0e2f8e-4444-4444-8444-000000000004",
                       "timestamp": "2026-10-01T00:00:01Z", "type": "user", "cwd": "/work/proj",
                       "version": QWEN_VERSION, "message": {"role": "user", "parts": [{"text": format!("hi {SECRET}")}]}}),
                json!({"uuid": "q2", "parentUuid": "q1", "sessionId": "0b0e2f8e-4444-4444-8444-000000000004",
                       "timestamp": "2026-10-01T00:00:02Z", "type": "assistant", "cwd": "/work/proj",
                       "version": QWEN_VERSION, "message": {"role": "model", "parts": [
                           {"text": "Running."},
                           {"functionCall": {"id": "f1", "name": "run_shell_command", "args": {"command": SECRET}}}]}}),
                json!({"uuid": "q3", "parentUuid": "q2", "sessionId": "0b0e2f8e-4444-4444-8444-000000000004",
                       "timestamp": "2026-10-01T00:00:03Z", "type": "tool_result", "cwd": "/work/proj",
                       "version": QWEN_VERSION, "message": {"role": "user", "parts": [
                           {"functionResponse": {"id": "f1", "name": "run_shell_command",
                                                 "response": {"output": SECRET}}}]}}),
            ]),
        );
        self.write(
            "grok",
            ".grok/sessions/%2Fwork%2Fproj/0b0e2f8e-5555-4555-8555-000000000005/chat_history.jsonl",
            &jsonl(&[
                json!({"type": "user", "content": [{"type": "text", "text": format!("hi {SECRET}")}]}),
                json!({"type": "assistant", "content": "Running.",
                       "tool_calls": [{"id": "t1", "name": "bash", "arguments": format!("{{\"command\":\"{SECRET}\"}}")}]}),
                json!({"type": "tool_result", "tool_call_id": "t1", "content": SECRET}),
            ]),
        );
        let session = "0b0e2f8e-6666-4666-8666-000000000006";
        self.write(
            "copilot",
            &format!(".copilot/session-state/{session}/events.jsonl"),
            &jsonl(&[
                json!({"type": "session.start", "id": "0b0e2f8e-6666-4666-8666-0000000000a1",
                       "timestamp": "2026-10-01T00:00:00Z", "parentId": null,
                       "data": {"sessionId": session, "version": 1, "producer": "copilot-agent",
                                "copilotVersion": COPILOT_VERSION, "startTime": "2026-10-01T00:00:00Z",
                                "context": {"cwd": "/work/proj"}}}),
                json!({"type": "user.message", "id": "0b0e2f8e-6666-4666-8666-0000000000a2",
                       "timestamp": "2026-10-01T00:00:01Z", "parentId": "0b0e2f8e-6666-4666-8666-0000000000a1",
                       "data": {"content": format!("hi {SECRET}")}}),
                json!({"type": "assistant.message", "id": "0b0e2f8e-6666-4666-8666-0000000000a3",
                       "timestamp": "2026-10-01T00:00:02Z", "parentId": "0b0e2f8e-6666-4666-8666-0000000000a2",
                       "data": {"messageId": "m1", "content": format!("ok {SECRET}")}}),
            ]),
        );
        self.write(
            "anti-gravity",
            ".gemini/antigravity/brain/0b0e2f8e-7777-4777-8777-000000000007/.system_generated/logs/transcript_full.jsonl",
            &jsonl(&[
                json!({"type": "USER_INPUT", "step_index": 0,
                       "content": format!("<USER_REQUEST>hi {SECRET}</USER_REQUEST>")}),
                json!({"type": "PLANNER_RESPONSE", "step_index": 1, "content": "Running.",
                       "tool_calls": [{"name": "run_command", "args": {"CommandLine": SECRET}}]}),
                json!({"type": "RUN_COMMAND", "step_index": 2, "content": SECRET}),
            ]),
        );
        // The SQLite formats, written by Agent Harbor's own writers from a
        // Claude Code session outside the audited home, with a tool call: a
        // round trip through each writer and reader keeps the call and its
        // result paired (FSA2 class 8: OpenCode's reader used to name a
        // result `<tool>:<call id>` and its call `<call id>`).
        let source = self.write_source_session(SOURCE_SESSION);
        // Goose's store is platform-specific (`%APPDATA%\Block\goose\data`
        // on Windows), and `--root` maps `%APPDATA%` to `<root>\AppData\Roaming`.
        let goose_store = ah_core::agent_paths::goose_sessions_dir_relative()
            .join(ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE);
        self.convert_into(log, &source, "goose", &goose_store.to_string_lossy());
        self.convert_into(
            log,
            &source,
            "opencode",
            ".local/share/opencode/opencode.db",
        );
    }

    /// A Claude Code session: user, tool call, tool result, answer, plus
    /// `extra` lines.
    fn add_claude(&mut self, relative: &str, cwd: &str, extra: &[String]) -> PathBuf {
        let session = Path::new(relative)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("session file stem")
            .to_string();
        let record = |uuid: &str, parent: Option<&str>, kind: &str, message: Value| {
            json!({"parentUuid": parent, "isSidechain": false, "userType": "external", "cwd": cwd,
                   "sessionId": session, "version": CLAUDE_VERSION, "type": kind, "message": message,
                   "uuid": uuid, "timestamp": "2026-10-01T00:00:00.000Z"})
            .to_string()
        };
        let mut lines = vec![
            record(
                "c1",
                None,
                "user",
                json!({"role": "user", "content": format!("fix it {SECRET}")}),
            ),
            record(
                "c2",
                Some("c1"),
                "assistant",
                json!({"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "Bash",
                 "input": {"command": SECRET, "type": SECRET}}]}),
            ),
            record(
                "c3",
                Some("c2"),
                "user",
                json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": SECRET}]}),
            ),
            record(
                "c4",
                Some("c3"),
                "assistant",
                json!({"role": "assistant", "content": [
                {"type": "text", "text": format!("done {SECRET}")}]}),
            ),
        ];
        lines.extend(extra.iter().cloned());
        let content: String = lines.iter().map(|line| format!("{line}\n")).collect();
        self.write("claude-code", relative, &content)
    }

    /// A Claude Code session `session` of a prompt and an answer, outside
    /// the audited home, to convert into the SQLite formats. Its working
    /// directory is absolute on this platform (`C:\work\proj` on Windows,
    /// where `/work/proj` is not), since OpenCode keys sessions by it and
    /// `convert --to opencode` refuses a relative one.
    fn write_source_session(&self, session: &str) -> PathBuf {
        let cwd = if cfg!(windows) {
            r"C:\work\proj"
        } else {
            "/work/proj"
        };
        let record = |uuid: &str, parent: Option<&str>, kind: &str, message: Value| {
            json!({"parentUuid": parent, "isSidechain": false, "userType": "external",
                   "cwd": cwd, "sessionId": session, "version": CLAUDE_VERSION,
                   "type": kind, "message": message, "uuid": uuid,
                   "timestamp": "2026-10-01T00:00:00.000Z"})
        };
        let path = self._dir.path().join(format!("sources/{session}.jsonl"));
        std::fs::create_dir_all(path.parent().expect("source dir")).expect("create source dir");
        std::fs::write(
            &path,
            jsonl(&[
                record(
                    "s1",
                    None,
                    "user",
                    json!({"role": "user", "content": format!("hi {SECRET}")}),
                ),
                record(
                    "s2",
                    Some("s1"),
                    "assistant",
                    json!({"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_src", "name": "Bash",
                     "input": {"command": SECRET}}]}),
                ),
                record(
                    "s3",
                    Some("s2"),
                    "user",
                    json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_src", "content": SECRET}]}),
                ),
                record(
                    "s4",
                    Some("s3"),
                    "assistant",
                    json!({"role": "assistant", "content": [
                    {"type": "text", "text": format!("hello {SECRET}")}]}),
                ),
            ]),
        )
        .expect("write source session");
        path
    }

    /// A Codex rollout: meta, prompt, call, output, answer.
    fn add_codex(&mut self, relative: &str, originator: &str) -> PathBuf {
        // `rollout-<timestamp>-<id>.jsonl`: the id is the stem's last 36 characters.
        let stem = Path::new(relative).file_stem().and_then(|stem| stem.to_str()).expect("stem");
        let id = stem[stem.len() - 36..].to_string();
        self.write(
            "codex",
            relative,
            &jsonl(&[
                json!({"timestamp": "2026-10-01T00:00:00Z", "type": "session_meta",
                       "payload": {"id": id, "cwd": "/work/proj",
                                   "originator": originator, "cli_version": CODEX_VERSION,
                                   "timestamp": "2026-10-01T00:00:00Z"}}),
                json!({"timestamp": "2026-10-01T00:00:01Z", "type": "response_item",
                       "payload": {"type": "message", "role": "user",
                                   "content": [{"type": "input_text", "text": format!("hi {SECRET}")}]}}),
                json!({"timestamp": "2026-10-01T00:00:02Z", "type": "response_item",
                       "payload": {"type": "function_call", "name": "shell", "call_id": "call_1",
                                   "arguments": format!("{{\"command\":[\"{SECRET}\"]}}")}}),
                json!({"timestamp": "2026-10-01T00:00:03Z", "type": "response_item",
                       "payload": {"type": "function_call_output", "call_id": "call_1", "output": SECRET}}),
                json!({"timestamp": "2026-10-01T00:00:04Z", "type": "response_item",
                       "payload": {"type": "message", "role": "assistant",
                                   "content": [{"type": "output_text", "text": format!("done {SECRET}")}]}}),
            ]),
        )
    }

    /// Convert `source` into a `to` store at `relative`, and count the
    /// entries the converter reads back from it as its records.
    fn convert_into(
        &mut self,
        log: &mut FailureLog,
        source: &Path,
        to: &'static str,
        relative: &str,
    ) {
        let output = self.root.join(relative);
        std::fs::create_dir_all(output.parent().expect("store has a parent"))
            .expect("create store dir");
        let run = self.ah(
            log,
            &format!("convert to {to}"),
            &[
                "session-file",
                "convert",
                &source.to_string_lossy(),
                "--from",
                "claude-code",
                "--to",
                to,
                "--allow-missing-cwd",
                "--output",
                &output.to_string_lossy(),
            ],
            None,
        );
        assert!(
            run.status.success(),
            "convert to {to} failed; see the test log"
        );
        let inspect = self.ah(
            log,
            &format!("inspect {to}"),
            &[
                "session-file",
                "inspect",
                &output.to_string_lossy(),
                "--agent",
                to,
                "--json",
            ],
            None,
        );
        assert!(
            inspect.status.success(),
            "inspect {to} failed; see the test log"
        );
        let summary: Value = serde_json::from_slice(&inspect.stdout).expect("inspect --json");
        let entries = summary["event_count"].as_u64().expect("event_count");
        assert!(entries > 0, "the {to} store holds no entries");
        *self.lines.entry(to).or_default() += entries;
        *self.bytes.entry(to).or_default() += std::fs::metadata(&output).expect("store").len();
        *self.sessions.entry(to).or_default() += 1;
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read fixture dir") {
            let path = entry.expect("fixture dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

/// `command.output()`, killed and failed when it outlives `timeout`.
fn run_bounded(mut command: Command, timeout: Duration) -> Output {
    use std::io::Read;
    use wait_timeout::ChildExt;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            buffer
        })
    };
    let stdout = drain(Box::new(child.stdout.take().expect("piped stdout")));
    let stderr = drain(Box::new(child.stderr.take().expect("piped stderr")));
    let status = match child.wait_timeout(timeout).expect("wait for ah") {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ah did not finish within {timeout:?}");
        }
    };
    Output {
        status,
        stdout: stdout.join().expect("stdout drain"),
        stderr: stderr.join().expect("stderr drain"),
    }
}

/// The report row of `agent` (summed over versions).
fn agent_counts(report: &Value, agent: &str) -> Value {
    let mut sum = serde_json::Map::new();
    for row in report["by_agent_version"].as_array().expect("rows") {
        if row["agent"] != agent {
            continue;
        }
        for (key, value) in row.as_object().expect("row object") {
            if let Some(number) = value.as_u64() {
                let total = sum.get(key).and_then(Value::as_u64).unwrap_or(0) + number;
                sum.insert(key.clone(), json!(total));
            }
        }
    }
    Value::Object(sum)
}

/// Neither the secret marker nor any path into the audited home (session
/// files are named after working directories) may appear in an audit's
/// output.
fn assert_no_content(output: &Output, what: &str, root: &Path) {
    let root = root.to_string_lossy();
    for (stream, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
        let text = String::from_utf8_lossy(bytes);
        // Case-insensitively: the store census lower-cases extensions.
        assert!(
            !text.to_ascii_lowercase().contains(&SECRET.to_ascii_lowercase()),
            "the secret marker appeared on the {stream} of {what}"
        );
        assert!(
            !text.contains(root.as_ref()),
            "a store path appeared on the {stream} of {what}"
        );
    }
}

const ALL_AGENTS: [&str; 9] = [
    "claude-code",
    "codex",
    "gemini",
    "qwen",
    "grok",
    "copilot",
    "anti-gravity",
    "goose",
    "opencode",
];

#[test]
fn clean_store_reports_every_format_and_no_failures() {
    let mut log = FailureLog::new("session_file_audit", "clean_store");
    let mut fixture = Fixture::new();
    fixture.add_clean_sessions(&mut log);
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(&output, "audit --json", &fixture.root);
    assert_eq!(report["schema"], "ah.session-file-audit.v1");
    assert_eq!(report["failures"], 0, "a clean store reports no failures");
    let totals = &report["totals"];
    for key in [
        "parse_failures",
        "record_parse_failures",
        "panics",
        "conversion_failures",
        "timeouts",
        "ahr_count_mismatches",
        "unknown_records",
        "no_event_records",
        "orphan_tool_results",
        "sessions_with_unaccounted_records",
        "provenance_failures",
        "index_failures",
        "sessions_without_index_text",
    ] {
        assert_eq!(totals[key], 0, "clean store: totals.{key}");
    }
    assert_eq!(report["classes"], json!([]), "a clean store has no classes");
    assert_eq!(report["excluded"], json!([]));
    assert!(
        totals["index_distinct_words"].as_u64().is_some_and(|words| words > 0),
        "the index-text phase ran"
    );
    // Every store's files are counted by extension, sessions or not.
    assert_eq!(report["store_files"]["grok"], json!({"jsonl": 1}));
    assert_eq!(report["store_files"]["opencode"]["db"], 1);
    for agent in ALL_AGENTS {
        let counts = agent_counts(&report, agent);
        assert_eq!(
            counts["sessions"], fixture.sessions[agent],
            "{agent} sessions"
        );
        assert_eq!(counts["files"], 1, "{agent} files");
        assert_eq!(counts["bytes"], fixture.bytes[agent], "{agent} bytes");
        assert_eq!(counts["records"], fixture.lines[agent], "{agent} records");
        assert_eq!(
            counts["converted_records"], fixture.lines[agent],
            "{agent} converted"
        );
        assert!(
            counts["ahr_events"].as_u64().is_some_and(|events| events > 0),
            "{agent} produced AHR events"
        );
    }
    // Every session whose records say when they were written has
    // timestamps, the SQLite stores' from their rows (Goose's message
    // `created_timestamp`, OpenCode's `time_created` / `time_updated`). The
    // Grok and AntiGravity fixtures record no time (Grok keeps it in a
    // `summary.json` this fixture does not write; `phases` and
    // `session_audit` unit tests cover both).
    for agent in [
        "claude-code",
        "codex",
        "gemini",
        "qwen",
        "copilot",
        "goose",
        "opencode",
    ] {
        assert_eq!(
            agent_counts(&report, agent)["sessions_without_timestamps"],
            0,
            "{agent} sessions without timestamps: {report:#}"
        );
    }
    let versions: Vec<(String, String)> = report["by_agent_version"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            (
                row["agent"].as_str().unwrap_or_default().to_string(),
                row["version"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    for (agent, version) in [
        ("claude-code", CLAUDE_VERSION),
        ("codex", CODEX_VERSION),
        ("qwen", QWEN_VERSION),
        ("copilot", COPILOT_VERSION),
        ("grok", "unrecorded"),
    ] {
        assert!(
            versions.contains(&(agent.to_string(), version.to_string())),
            "{agent} is reported under version {version}: {versions:?}"
        );
    }

    let text = fixture.audit_text(&mut log, None);
    assert_no_content(&text, "audit", &fixture.root);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("Failures: 0 "),
        "text report states zero failures"
    );
}

/// The XDG-default OpenCode store, relative to a home.
const OPENCODE_XDG_STORE: &str = ".local/share/opencode/opencode.db";

/// The OpenCode store of a Windows host whose `XDG_DATA_HOME` is
/// `%LOCALAPPDATA%`, relative to a home (`--root` maps `%LOCALAPPDATA%` to
/// `<root>\AppData\Local`).
const OPENCODE_LOCAL_APP_DATA_STORE: &str = "AppData/Local/opencode/opencode.db";

/// What one `audit --agents opencode` saw: sessions, `.db` files counted in
/// the store census, store directories found.
fn opencode_census(report: &Value) -> (u64, u64, u64) {
    (
        agent_counts(report, "opencode")["sessions"].as_u64().unwrap_or(0),
        report["store_files"]["opencode"]["db"].as_u64().unwrap_or(0),
        report["store_dirs_present"]["opencode"].as_u64().unwrap_or(0),
    )
}

/// FSA2w W1: OpenCode's Windows store was never discovered. OpenCode keeps
/// its data in `$XDG_DATA_HOME/opencode` on every platform (default
/// `~/.local/share/opencode`); a Windows host that sets `XDG_DATA_HOME` to
/// `%LOCALAPPDATA%` (eli-pc: 1,129 sessions) keeps `opencode.db` in
/// `%LOCALAPPDATA%\opencode`, and may still hold an older store in the XDG
/// default. The audit read only the XDG default.
///
/// A `--root` home holding both stores, each with its own session: on
/// Windows both are audited (two sessions, two store directories, two
/// `.db` files), with no failure. Elsewhere `AppData/Local` means nothing
/// and only the XDG store is read, which keeps the mapping platform-correct.
/// Then, on Windows, the `%LOCALAPPDATA%` directory is made a junction to
/// the XDG one: one store reached twice is audited once.
#[test]
fn opencode_stores_are_read_where_opencode_keeps_them() {
    let mut log = FailureLog::new("session_file_audit", "opencode_store_locations");
    let mut fixture = Fixture::new();
    let xdg_source = fixture.write_source_session(SOURCE_SESSION);
    fixture.convert_into(&mut log, &xdg_source, "opencode", OPENCODE_XDG_STORE);
    let windows_source = fixture.write_source_session("0b0e2f8e-aaaa-4aaa-8aaa-00000000000a");
    let windows_store = fixture.root.join(OPENCODE_LOCAL_APP_DATA_STORE);
    std::fs::create_dir_all(windows_store.parent().expect("store dir")).expect("create store dir");
    // Not through `convert_into`, which would count it as expected on every
    // platform.
    let converted = fixture.ah(
        &mut log,
        "convert to the Windows-layout opencode store",
        &[
            "session-file",
            "convert",
            &windows_source.to_string_lossy(),
            "--from",
            "claude-code",
            "--to",
            "opencode",
            "--allow-missing-cwd",
            "--output",
            &windows_store.to_string_lossy(),
        ],
        None,
    );
    assert!(
        converted.status.success(),
        "convert into the Windows-layout store failed; see the test log"
    );
    fixture.settle();

    let (output, report) = fixture.audit_json_with(&mut log, &["--agents", "opencode"], None);
    assert_no_content(&output, "audit --agents opencode --json", &fixture.root);
    assert_eq!(report["failures"], 0, "both stores audit without failures");
    let expected = if cfg!(windows) { (2, 2, 2) } else { (1, 1, 1) };
    assert_eq!(
        opencode_census(&report),
        expected,
        "(sessions, store .db files, store directories) of the two OpenCode layouts; \
         see the test log"
    );

    #[cfg(windows)]
    {
        use ah_process_output::ReliableOutput;
        // One store, reached through both candidate directories.
        let local_app_data_dir = windows_store.parent().expect("store dir").to_path_buf();
        std::fs::remove_dir_all(&local_app_data_dir).expect("remove the Windows-layout store");
        let xdg_dir = fixture.root.join(OPENCODE_XDG_STORE);
        let xdg_dir = xdg_dir.parent().expect("store dir");
        // `cmd` reads a `/` as the start of a switch.
        let backslashed = |path: &Path| path.to_string_lossy().replace('/', "\\");
        let junction = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(backslashed(&local_app_data_dir))
            .arg(backslashed(xdg_dir))
            .reliable_output()
            .expect("run mklink /J");
        log.output("mklink /J", &junction);
        assert!(
            junction.status.success(),
            "mklink /J failed; see the test log"
        );
        let (output, report) = fixture.audit_json_with(&mut log, &["--agents", "opencode"], None);
        assert_no_content(&output, "audit through a junction", &fixture.root);
        assert_eq!(
            opencode_census(&report),
            (1, 1, 1),
            "one store reached through two directories is audited once; see the test log"
        );
    }
}

#[test]
fn planted_faults_are_counted_per_file_and_never_leak_content() {
    let mut log = FailureLog::new("session_file_audit", "planted_faults");
    let mut fixture = Fixture::new();
    fixture.add_clean_sessions(&mut log);
    // A malformed record, a record the converter ignores by design and an
    // unknown record type in an otherwise good session, in a project
    // directory named after a secret working directory.
    let summary = json!({"type": "summary", "summary": SECRET, "leafUuid": "c4"}).to_string();
    let future = json!({"type": "a-future-record", "note": SECRET}).to_string();
    fixture.add_claude(
        &format!(".claude/projects/-work-{SECRET}/0b0e2f8e-1111-4111-8111-000000000011.jsonl"),
        &format!("/work/{SECRET}"),
        &[
            format!("{{\"type\":\"user\",\"message\":\"{SECRET} torn"),
            summary,
            future,
        ],
    );
    // A record type the AntiGravity converter does not know, carrying the
    // secret as a `type` inside tool arguments, where a record type could
    // be mistaken for one.
    fixture.write(
        "anti-gravity",
        ".gemini/antigravity/brain/0b0e2f8e-7777-4777-8777-000000000017/.system_generated/logs/transcript_full.jsonl",
        &jsonl(&[
            json!({"type": "USER_INPUT", "step_index": 0, "content": format!("<USER_REQUEST>{SECRET}</USER_REQUEST>")}),
            json!({"type": "NEW_STEP_KIND", "step_index": 1,
                   "tool_calls": [{"name": "run_command", "args": {"type": SECRET}}]}),
        ]),
    );
    // A converter panic and a worker abort, one file each.
    fixture.add_claude(
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-000000000012.jsonl",
        "/work/proj",
        &[json!({"type": "user", "message": {"role": "user", "content": format!("{PANIC_TRIGGER} {SECRET}")}}).to_string()],
    );
    fixture.add_claude(
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-000000000013.jsonl",
        "/work/proj",
        &[
            json!({"type": "user", "message": {"role": "user", "content": ABORT_TRIGGER}})
                .to_string(),
        ],
    );
    // Test pollution: a mock-agent rollout, and a session in a temporary
    // directory with a malformed record that must not count as a failure.
    fixture.add_codex(
        ".codex/archived_sessions/rollout-2026-10-02T00-00-00-0b0e2f8e-2222-4222-8222-000000000022.jsonl",
        "mock-agent",
    );
    fixture.add_claude(
        ".claude/projects/-tmp-ah-test/0b0e2f8e-1111-4111-8111-000000000014.jsonl",
        "/tmp/ah-test-1/repo",
        &["{not json".to_string()],
    );
    // A rollout of Agent Harbor's mock API server: test pollution too.
    fixture.add_codex(
        ".codex/sessions/2026/10/03/rollout-2026-10-03T00-00-00-0b0e2f8e-2222-4222-8222-000000000033.jsonl",
        "mock-api-server",
    );
    // An empty transcript: nothing to convert, and not a failure.
    fixture.write(
        "claude-code",
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-000000000016.jsonl",
        "",
    );
    // A file that is not a session, its extension the secret: the store
    // census counts it by extension, which must not name it.
    std::fs::write(
        fixture.root.join(format!(".claude/projects/-work-proj/notes.{SECRET}")),
        "x",
    )
    .expect("write a non-session store file");
    // A version field carrying the secret is no version: the session is
    // reported under `unrecorded`.
    fixture.write(
        "qwen",
        ".qwen/projects/-work-proj/chats/0b0e2f8e-4444-4444-8444-000000000044.jsonl",
        &jsonl(&[
            json!({"uuid": "q1", "parentUuid": null, "sessionId": "0b0e2f8e-4444-4444-8444-000000000044",
                   "timestamp": "2026-10-01T00:00:01Z", "type": "user", "cwd": "/work/proj",
                   "version": format!("0.1.{SECRET}"),
                   "message": {"role": "user", "parts": [{"text": "hi"}]}}),
        ]),
    );
    fixture.settle();
    // Still being written: left out as active.
    let mut active = fixture.root.clone();
    active.push(".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-000000000015.jsonl");
    std::fs::write(&active, "{\"type\":\"user\"}\n").expect("write active session");

    let fault = format!("panic:{PANIC_TRIGGER};abort:{ABORT_TRIGGER}");
    let (output, report) = fixture.audit_json(&mut log, Some(&fault));
    assert_no_content(&output, "audit --json with planted faults", &fixture.root);

    // Every session of every format was still audited despite the panic and
    // the abort. Claude Code: the clean session, the malformed one, the
    // panic, the abort and the empty one (the temporary-cwd one is excluded,
    // the active one skipped). Codex: the clean rollout (both mock ones are
    // excluded). Qwen and AntiGravity: the clean session and the planted one.
    for (agent, sessions) in [
        ("claude-code", 5),
        ("codex", 1),
        ("gemini", 1),
        ("qwen", 2),
        ("grok", 1),
        ("copilot", 1),
        ("anti-gravity", 2),
        ("goose", 1),
        ("opencode", 1),
    ] {
        assert_eq!(
            agent_counts(&report, agent)["sessions"],
            sessions,
            "{agent} sessions audited despite the planted faults"
        );
    }
    assert!(
        report["by_agent_version"]
            .as_array()
            .expect("rows")
            .iter()
            .any(|row| row["agent"] == "qwen" && row["version"] == "unrecorded"),
        "a version field that is no version is reported as unrecorded"
    );
    assert_eq!(
        report["store_files"]["claude-code"]["<other>"], 1,
        "an unknown extension is counted, not named"
    );
    let claude = agent_counts(&report, "claude-code");
    assert_eq!(
        claude["empty_sessions"], 1,
        "the empty transcript is empty, not failed"
    );
    assert_eq!(
        claude["panics"], 2,
        "one panic and one abort, each caught per file"
    );
    assert_eq!(
        claude["record_parse_failures"], 1,
        "the malformed record is counted"
    );
    assert_eq!(
        claude["parse_failures"], 0,
        "a malformed record is not fatal to its session"
    );
    assert_eq!(
        claude["unknown_records"], 1,
        "the record of a type Claude Code does not write is unknown"
    );
    assert_eq!(
        claude["ignored_records"], 1,
        "the summary record is ignored by design"
    );
    assert_eq!(report["failures"], 3, "panic + abort + malformed record");
    let codex = agent_counts(&report, "codex");
    assert_eq!(
        codex["sessions"], 1,
        "the mock-agent rollout is not counted as codex work"
    );

    let classes = report["classes"].as_array().expect("classes");
    let find = |kind: &str| {
        classes
            .iter()
            .filter(|class| class["kind"] == kind)
            .map(|class| class["signature"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(find("malformed"), vec!["malformed-json".to_string()]);
    let panics = find("panic");
    assert_eq!(panics.len(), 2, "two panic classes: {panics:?}");
    assert!(
        panics
            .iter()
            .any(|signature| signature.starts_with("session_file_audit/session_audit.rs:")),
        "the unwinding panic is located in the code: {panics:?}"
    );
    assert!(
        panics.iter().any(|signature| signature.starts_with("worker-exited:")),
        "the abort is reported as a dead worker: {panics:?}"
    );
    let unknown_of = |agent: &str| {
        classes
            .iter()
            .find(|class| class["kind"] == "unknown" && class["agent"] == agent)
            .unwrap_or_else(|| panic!("an unknown-record class for {agent}"))
    };
    let unknown = unknown_of("claude-code");
    assert_eq!(unknown["signature"], "type=a-future-record");
    assert_eq!(unknown["fields"], json!(["note", "type"]));
    assert_eq!(unknown["failure"], false);
    let ignored = classes
        .iter()
        .find(|class| class["kind"] == "ignored" && class["agent"] == "claude-code")
        .expect("an ignored class for claude-code");
    assert_eq!(ignored["signature"], "type=summary reason=session-metadata");
    assert_eq!(ignored["fields"], json!(["leafUuid", "summary", "type"]));
    assert_eq!(ignored["failure"], false);
    let agy_unknown = unknown_of("anti-gravity");
    assert_eq!(agy_unknown["signature"], "type=NEW_STEP_KIND");
    assert_eq!(
        agy_unknown["fields"],
        json!([
            "step_index",
            "tool_calls",
            "tool_calls[].args",
            "tool_calls[].name",
            "type"
        ])
    );

    let excluded = report["excluded"].as_array().expect("excluded");
    let reasons: Vec<(String, String, u64, u64)> = excluded
        .iter()
        .map(|row| {
            (
                row["agent"].as_str().unwrap_or_default().to_string(),
                row["reason"].as_str().unwrap_or_default().to_string(),
                row["sessions"].as_u64().unwrap_or_default(),
                row["sessions_with_failures"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        reasons,
        vec![
            ("claude-code".to_string(), "temporary-cwd".to_string(), 1, 1),
            (
                "codex".to_string(),
                "mock-agent-originator".to_string(),
                2,
                0
            ),
        ]
    );
    let skipped = report["skipped"].as_array().expect("skipped");
    assert_eq!(
        skipped,
        &vec![json!({"agent": "claude-code", "reason": "active", "files": 1})]
    );

    let text = fixture.audit_text(&mut log, Some(&fault));
    assert_no_content(&text, "audit with planted faults", &fixture.root);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("Failures: 3 "),
        "text report counts the planted failures"
    );
    assert!(
        text.contains("worker-exited:"),
        "text report names the abort's class"
    );
    // The aborted worker's scratch files went with the audit's.
    let leftovers: Vec<_> = std::fs::read_dir(fixture.process_tmp())
        .expect("read the process temporary directory")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert!(leftovers.is_empty(), "the audit left {leftovers:?} behind");
}

/// Files that Windows Error Reporting wrote for an `ah.exe` crash: dumps in
/// every folder `LocalDumps` names (HKLM, as documented, and HKCU, which
/// this Windows also reads; globally or for `ah.exe`) and in its default
/// `%LOCALAPPDATA%\CrashDumps`, and the reports queued or archived under
/// `%ProgramData%` and `%LOCALAPPDATA%`
/// (https://learn.microsoft.com/windows/win32/wer/collecting-user-mode-dumps).
/// Names only; a dump is never opened.
#[cfg(windows)]
fn wer_entries_for_ah() -> std::collections::BTreeSet<PathBuf> {
    let env_dir = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut dump_dirs: Vec<PathBuf> = env_dir("LOCALAPPDATA")
        .map(|local| local.join("CrashDumps"))
        .into_iter()
        .collect();
    for hive in ["HKLM", "HKCU"] {
        for app in ["", r"\ah.exe"] {
            let key = format!(
                r"{hive}\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps{app}"
            );
            if let Some(folder) = registry_string(&key, "DumpFolder") {
                dump_dirs.push(PathBuf::from(folder));
            }
        }
    }
    let mut report_dirs = Vec::new();
    for root in [env_dir("ProgramData"), env_dir("LOCALAPPDATA")].into_iter().flatten() {
        for queue in ["ReportQueue", "ReportArchive"] {
            report_dirs.push(root.join("Microsoft").join("Windows").join("WER").join(queue));
        }
    }
    let names = |dir: &Path| -> Vec<(PathBuf, String)> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| {
                        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                        (entry.path(), name)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut found = std::collections::BTreeSet::new();
    for dir in &dump_dirs {
        // `<image>.<pid>.dmp`.
        found.extend(
            names(dir)
                .into_iter()
                .filter(|(_, name)| name.starts_with("ah.exe."))
                .map(|(path, _)| path),
        );
    }
    for dir in &report_dirs {
        // `AppCrash_<image>_<hash>_<id>`, the image name cut short.
        found.extend(
            names(dir)
                .into_iter()
                .filter(|(_, name)| name.contains("_ah.exe_"))
                .map(|(path, _)| path),
        );
    }
    found
}

/// A string value of a registry key, `%VARIABLES%` expanded; `None` when
/// the key or the value is missing. Read with `reg query`, whose value
/// lines are `    <name>    <type>    <data>`.
#[cfg(windows)]
fn registry_string(key: &str, value: &str) -> Option<String> {
    use ah_process_output::ReliableOutput;
    let output = Command::new("reg").args(["query", key, "/v", value]).reliable_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let data = text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix(value)?;
        ["REG_EXPAND_SZ", "REG_SZ"]
            .iter()
            .find_map(|kind| rest.trim_start().strip_prefix(kind))
            .map(|data| data.trim().to_string())
    })?;
    // `%NAME%` expansion, as WER does for REG_EXPAND_SZ; an unknown or
    // unpaired `%` is kept as written.
    let mut expanded = String::new();
    let mut rest = data.as_str();
    while let Some(start) = rest.find('%') {
        expanded.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%').map(|end| (&after[..end], &after[end + 1..])) {
            Some((name, tail)) if std::env::var(name).is_ok() => {
                expanded.push_str(&std::env::var(name).unwrap_or_default());
                rest = tail;
            }
            _ => {
                expanded.push('%');
                rest = after;
            }
        }
    }
    expanded.push_str(rest);
    Some(expanded)
}

/// W4 (FSA2w, eli-pc): a worker that dies of a crash, not a panic, must not
/// leave its memory (the sessions it read) in a crash dump, and must be
/// reported as precisely as the platform allows. Before the fix, a Windows
/// worker had no guard at all: each of these crashes went to Windows Error
/// Reporting, which on a host with `LocalDumps` set wrote a full memory
/// dump of the worker, and the report said only `code--1073741819`.
///
/// Each crash is planted in its own Claude Code session, between two clean
/// ones; the audit must count all six, the four crashes as dead workers
/// (`worker-exited:<class>`), the clean ones without a failure, and leave
/// nothing in the temporary directory. On Windows the classes say which
/// guard ended the worker: `fault-*` is the worker's exception filter (so
/// WER never saw the exception), `fast-fail` an abort (stopped by the
/// worker's error mode, the only guard a fail-fast honours), and
/// `exception-access-violation` the parent's job object, after the worker
/// lost its own guards. And no WER dump or report naming `ah.exe` may
/// appear. That last check is only as strong as the host's WER
/// configuration (on eli-pc, `LocalDumps` writes full dumps to `C:\Dumps`);
/// the classes prove the mechanism on every host. On Unix the workers die
/// by signal with core dumps off, as before.
#[test]
fn worker_crashes_are_classified_and_leave_no_crash_dump() {
    let mut log = FailureLog::new("session_file_audit", "worker_crashes");
    let mut fixture = Fixture::new();
    let session = |n: u32| {
        format!(".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-0000000001{n:02}.jsonl")
    };
    let crash = |trigger: &str| {
        vec![
            json!({"type": "user", "message": {"role": "user", "content": format!("{trigger} {SECRET}")}})
                .to_string(),
        ]
    };
    fixture.add_claude(&session(1), "/work/proj", &[]);
    fixture.add_claude(&session(2), "/work/proj", &crash(SEGFAULT_TRIGGER));
    fixture.add_claude(&session(3), "/work/proj", &crash(STACK_TRIGGER));
    fixture.add_claude(&session(4), "/work/proj", &crash(ABORT_TRIGGER));
    fixture.add_claude(&session(5), "/work/proj", &crash(UNGUARDED_TRIGGER));
    fixture.add_claude(&session(6), "/work/proj", &[]);
    fixture.settle();

    #[cfg(windows)]
    let wer_before = wer_entries_for_ah();
    let fault = format!(
        "segfault:{SEGFAULT_TRIGGER};stack-overflow:{STACK_TRIGGER};abort:{ABORT_TRIGGER};unguarded-segfault:{UNGUARDED_TRIGGER}"
    );
    let (output, report) = fixture.audit_json(&mut log, Some(&fault));
    assert_no_content(&output, "audit --json with crashing workers", &fixture.root);
    // First, as it is the point: no dump of a worker.
    #[cfg(windows)]
    {
        // WER writes a dump before the crashed process may end, and the
        // parent waited for each worker's end; this covers a report queued
        // a moment later. Another `ah.exe` crashing on this host meanwhile
        // would fail this check too: the names say which process it was.
        std::thread::sleep(Duration::from_secs(3));
        let appeared: Vec<_> = wer_entries_for_ah().difference(&wer_before).cloned().collect();
        log.note(&format!(
            "WER entries for ah.exe that appeared: {appeared:?}"
        ));
        assert!(
            appeared.is_empty(),
            "Windows Error Reporting kept a crashed worker: {appeared:?}; see the test log"
        );
    }

    let claude = agent_counts(&report, "claude-code");
    assert_eq!(
        claude["sessions"], 6,
        "every session audited despite four dead workers; see the test log"
    );
    assert_eq!(
        claude["panics"], 4,
        "each crash costs its own session only; see the test log"
    );
    assert_eq!(
        report["failures"], 4,
        "the clean sessions around the crashes have no failure; see the test log"
    );

    let mut dead: std::collections::BTreeMap<String, u64> = Default::default();
    for class in report["classes"].as_array().expect("classes") {
        if class["kind"] == "panic" {
            let signature = class["signature"].as_str().unwrap_or_default().to_string();
            *dead.entry(signature).or_default() += class["sessions"].as_u64().unwrap_or_default();
        }
    }
    log.note(&format!("dead-worker classes: {dead:?}"));
    #[cfg(windows)]
    let expected: std::collections::BTreeMap<String, u64> = [
        "worker-exited:fault-access-violation",
        "worker-exited:fault-stack-overflow",
        "worker-exited:fast-fail",
        "worker-exited:exception-access-violation",
    ]
    .into_iter()
    .map(|signature| (signature.to_string(), 1))
    .collect();
    #[cfg(unix)]
    let expected: std::collections::BTreeMap<String, u64> = {
        // The Rust runtime's stack-overflow handler reports the overflow and
        // aborts (SIGABRT); a thread without its guard page dies of the
        // SIGSEGV itself. Either is a signal, with no core.
        let stack = if dead.get("worker-exited:signal-6") == Some(&2) {
            6
        } else {
            11
        };
        let mut expected = std::collections::BTreeMap::new();
        for signal in [11, stack, 6, 11] {
            *expected.entry(format!("worker-exited:signal-{signal}")).or_default() += 1;
        }
        expected
    };
    assert_eq!(dead, expected, "how each worker died; see the test log");

    // A dead worker's scratch files went with the audit's.
    let leftovers: Vec<_> = std::fs::read_dir(fixture.process_tmp())
        .expect("read the process temporary directory")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert!(leftovers.is_empty(), "the audit left {leftovers:?} behind");
}

/// FSA2w: the audit's parent process reads stores too (discovery lists the
/// sessions of SQLite stores and reads their rows), so a crash of the
/// parent must leave no dump of its memory either. Before the fix only the
/// workers were guarded: on Windows a parent fault went to Windows Error
/// Reporting (a full memory dump with `LocalDumps` set), on Unix it could
/// leave a core.
///
/// The parent is crashed while it plans, on a Claude Code session holding
/// the trigger (`planning-*` modes of `AH_SESSION_AUDIT_FAULT`). There is
/// no worker to report it, so the audit ends with the crash and prints no
/// report; what is checked is how it ended and what it left. On Windows the
/// fault must end it with the exception filter's code (`0xE0AE0005`, so WER
/// never saw the exception), and the abort with the fail-fast status, which
/// only the error mode keeps from WER; no WER dump or report naming
/// `ah.exe` may appear (as strong as the host's WER configuration, see
/// `worker_crashes_are_classified_and_leave_no_crash_dump`). The fault runs
/// first and its exit code is checked before the abort runs, so the abort,
/// which no in-process handler can stop, only ever runs once the guards are
/// known to be in place. On Unix both die by signal with core dumps off.
/// And an ordinary error is still reported as one: its message on stderr
/// and exit code 1.
#[test]
fn parent_crash_while_planning_leaves_no_crash_dump() {
    let mut log = FailureLog::new("session_file_audit", "parent_crash_while_planning");
    let mut fixture = Fixture::new();
    let session = |n: u32| {
        format!(".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-0000000002{n:02}.jsonl")
    };
    let crash = |trigger: &str| {
        vec![
            json!({"type": "user", "message": {"role": "user", "content": format!("{trigger} {SECRET}")}})
                .to_string(),
        ]
    };
    fixture.add_claude(&session(1), "/work/proj", &[]);
    fixture.add_claude(&session(2), "/work/proj", &crash(PLANNING_SEGFAULT_TRIGGER));
    fixture.add_claude(&session(3), "/work/proj", &crash(PLANNING_ABORT_TRIGGER));
    fixture.settle();
    let root = fixture.root.to_string_lossy().into_owned();
    let audit = [
        "session-file",
        "audit",
        "--root",
        &root,
        "--jobs",
        "2",
        "--json",
    ];

    #[cfg(windows)]
    let wer_before = wer_entries_for_ah();
    // (mode, trigger, Windows exit code, Unix signal)
    let crashes = [
        (
            "planning-segfault",
            PLANNING_SEGFAULT_TRIGGER,
            0xE0AE_0005_u32,
            11,
        ),
        ("planning-abort", PLANNING_ABORT_TRIGGER, 0xC000_0409_u32, 6),
    ];
    for (mode, trigger, windows_code, unix_signal) in crashes {
        let output = fixture.ah(&mut log, mode, &audit, Some(&format!("{mode}:{trigger}")));
        assert_no_content(&output, mode, &fixture.root);
        assert!(
            output.stdout.is_empty(),
            "{mode}: a parent that crashed while planning printed a report; see the test log"
        );
        #[cfg(windows)]
        {
            let _ = unix_signal;
            let code = output.status.code().map(|code| code as u32);
            log.note(&format!("{mode}: exit code {code:x?}"));
            assert_eq!(
                code,
                Some(windows_code),
                "{mode}: how the parent ended (0xE0AE0005 is the guard's exception filter); see the test log"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            let _ = windows_code;
            log.note(&format!("{mode}: {:?}", output.status));
            assert_eq!(
                output.status.signal(),
                Some(unix_signal),
                "{mode}: how the parent ended; see the test log"
            );
        }
    }
    #[cfg(windows)]
    {
        // As in `worker_crashes_are_classified_and_leave_no_crash_dump`:
        // this covers a report queued a moment after the process ended.
        std::thread::sleep(Duration::from_secs(3));
        let appeared: Vec<_> = wer_entries_for_ah().difference(&wer_before).cloned().collect();
        log.note(&format!(
            "WER entries for ah.exe that appeared: {appeared:?}"
        ));
        assert!(
            appeared.is_empty(),
            "Windows Error Reporting kept a crashed audit parent: {appeared:?}; see the test log"
        );
    }

    // The guards change nothing about an ordinary error.
    let output = fixture.ah(
        &mut log,
        "audit --jobs 0",
        &["session-file", "audit", "--root", &root, "--jobs", "0"],
        None,
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a rejected argument ends the audit with exit code 1; see the test log"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--jobs must be at least 1"),
        "the audit's error is printed; see the test log"
    );
}

/// FSA2 classes 1, 6 and 7 (Fleet-Session-Archive milestones, FSA1's
/// "Failure classes"), through the real audit: a Codex rollout with
/// `inter_agent_communication_metadata` (the fleet's only record-level parse
/// failure), prompts persisted both as `response_item` user messages and as
/// `event_msg/user_message`, an `<environment_context>` message, an empty
/// user message, a record type no Codex release writes yet, and a prompt's
/// UI copy whose `response_item` is missing (a lost prompt). Nothing
/// is rejected; every record the converter skips by design is reported with
/// its reason; each prompt's UI copy that follows its converted prompt says
/// `paired=yes`, and the orphan says `paired=no`; the unknown type is
/// reported as `unknown`, not as a failure.
#[test]
fn codex_record_shapes_from_the_fleet_read_without_parse_failures() {
    let mut log = FailureLog::new("session_file_audit", "codex_fleet_shapes");
    let mut fixture = Fixture::new();
    let id = "0b0e2f8e-2222-4222-8222-000000000044";
    let user = |text: String| {
        json!({"timestamp": "2026-10-01T00:00:01Z", "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": text}]}})
    };
    let prompt_event = |text: String| {
        json!({"timestamp": "2026-10-01T00:00:01Z", "type": "event_msg",
               "payload": {"type": "user_message", "message": text, "images": [],
                           "local_images": [], "text_elements": []}})
    };
    fixture.write(
        "codex",
        &format!(".codex/sessions/2026/10/01/rollout-2026-10-01T00-00-00-{id}.jsonl"),
        &jsonl(&[
            json!({"timestamp": "2026-10-01T00:00:00Z", "type": "session_meta",
                   "payload": {"id": id, "cwd": "/work/proj", "originator": "codex_cli_rs",
                               "cli_version": CODEX_VERSION, "timestamp": "2026-10-01T00:00:00Z"}}),
            user("<environment_context><cwd>/work/proj</cwd></environment_context>".to_string()),
            user(String::new()),
            user(format!("first {SECRET}")),
            prompt_event(format!("first {SECRET}")),
            json!({"timestamp": "2026-10-01T00:00:02Z", "ordinal": 5,
                   "type": "inter_agent_communication_metadata",
                   "payload": {"trigger_turn": true}}),
            json!({"timestamp": "2026-10-01T00:00:02Z", "ordinal": 6,
                   "type": "a_record_type_from_a_future_codex", "payload": {"x": SECRET}}),
            user(format!("second {SECRET}")),
            prompt_event(format!("second {SECRET}")),
            // No `response_item` since the previous prompt event: the prompt
            // this copies is lost. (Before the answer, so that the signature
            // is not also `position=after-last-read`.)
            prompt_event(format!("lost {SECRET}")),
            json!({"timestamp": "2026-10-01T00:00:03Z", "type": "response_item",
                   "payload": {"type": "message", "role": "assistant",
                               "content": [{"type": "output_text", "text": format!("done {SECRET}")}]}}),
        ]),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(&output, "audit --json of Codex fleet shapes", &fixture.root);
    let codex = agent_counts(&report, "codex");
    assert_eq!(codex["sessions"], 1);
    assert_eq!(codex["records"], 11);
    assert_eq!(
        codex["record_parse_failures"], 0,
        "no Codex record is rejected"
    );
    assert_eq!(report["failures"], 0, "the rollout reports no failure");
    // The header, both prompts and the answer.
    assert_eq!(codex["converted_records"], 4);
    assert_eq!(codex["unknown_records"], 1);
    // Skipped by design: `ignored`, with the converter's reason. Only the
    // prompt copy without its prompt may be a lost record: `no-event`.
    assert_eq!(codex["ignored_records"], 5);
    assert_eq!(codex["no_event_records"], 1);

    let classes = report["classes"].as_array().expect("classes");
    let mut signatures: Vec<(String, String, bool)> = classes
        .iter()
        .filter(|class| class["agent"] == "codex")
        .map(|class| {
            (
                class["kind"].as_str().unwrap_or_default().to_string(),
                class["signature"].as_str().unwrap_or_default().to_string(),
                class["failure"].as_bool().unwrap_or(true),
            )
        })
        .collect();
    signatures.sort();
    let user_message = "payload.content[].type=input_text payload.role=user \
                        payload.type=message type=response_item";
    assert_eq!(
        signatures,
        vec![
            (
                "ignored".to_string(),
                format!("{user_message} reason=empty-content"),
                false
            ),
            (
                "ignored".to_string(),
                format!("{user_message} reason=environment-context"),
                false
            ),
            (
                "ignored".to_string(),
                "payload.type=user_message type=event_msg reason=user-message-event paired=yes"
                    .to_string(),
                false
            ),
            (
                "ignored".to_string(),
                "type=inter_agent_communication_metadata reason=inter-agent-metadata".to_string(),
                false
            ),
            (
                "no-event".to_string(),
                "payload.type=user_message type=event_msg reason=user-message-event paired=no"
                    .to_string(),
                false
            ),
            (
                "unknown".to_string(),
                "type=a_record_type_from_a_future_codex".to_string(),
                false
            ),
        ]
    );
    let paired = classes
        .iter()
        .find(|class| {
            class["signature"]
                .as_str()
                .is_some_and(|signature| signature.ends_with("paired=yes"))
        })
        .expect("the paired prompt-event class");
    assert_eq!(paired["records"], 2, "both prompt events are paired");
    let unpaired = classes
        .iter()
        .find(|class| {
            class["signature"]
                .as_str()
                .is_some_and(|signature| signature.ends_with("paired=no"))
        })
        .expect("the orphan prompt-event class");
    assert_eq!(unpaired["records"], 1, "only the orphan is unpaired");
}

/// FSA2m class M10: the Codex response items that projected only to
/// `Unknown` on the macOS fleet (a freeform `apply_patch` call and its
/// output, a hosted web search, a multi-agent `agent_message`) convert, the
/// freeform call pairs with its output (no orphan tool result), and a
/// `ghost_snapshot` is a no-event record with its reason. The shapes are
/// synthetic reconstructions of Codex 0.159–0.160 records.
#[test]
fn codex_freeform_and_hosted_tool_items_convert_and_pair() {
    let mut log = FailureLog::new("session_file_audit", "codex_m10_response_items");
    let mut fixture = Fixture::new();
    let id = "0b0e2f8e-2222-4222-8222-0000000000a0";
    let item = |payload: Value| json!({"timestamp": "2026-10-01T00:00:02Z", "type": "response_item", "payload": payload});
    fixture.write(
        "codex",
        &format!(".codex/sessions/2026/10/01/rollout-2026-10-01T00-00-00-{id}.jsonl"),
        &jsonl(&[
            json!({"timestamp": "2026-10-01T00:00:00Z", "type": "session_meta",
                   "payload": {"id": id, "cwd": "/work/proj", "originator": "codex_cli_rs",
                               "cli_version": CODEX_VERSION, "timestamp": "2026-10-01T00:00:00Z"}}),
            item(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": format!("patch {SECRET}")}]})),
            item(json!({"type": "custom_tool_call", "status": "completed",
                        "call_id": "call_patch", "name": "apply_patch",
                        "input": format!("*** Begin Patch\n+{SECRET}\n*** End Patch\n")})),
            item(
                json!({"type": "custom_tool_call_output", "call_id": "call_patch",
                        "output": [{"type": "input_text", "text": format!("Success {SECRET}")}]}),
            ),
            item(json!({"type": "web_search_call", "status": "completed",
                        "action": {"type": "search", "query": format!("search {SECRET}")}})),
            item(
                json!({"type": "agent_message", "author": "/root", "recipient": "/root/child",
                        "content": [{"type": "input_text", "text": format!("task {SECRET}")}]}),
            ),
            // A sub-agent's final report, which Codex injects as a user-role
            // message; it converts to the sub-agent's message.
            item(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": format!(
                            "<subagent_notification>\n{}\n</subagent_notification>",
                            json!({"agent_path": "/root/child",
                                   "status": {"completed": format!("report {SECRET}")}}))}]})),
            item(json!({"type": "ghost_snapshot",
                        "ghost_commit": {"id": "0000000000000000000000000000000000000aaa",
                                         "parent": "0000000000000000000000000000000000000bbb",
                                         "preexisting_untracked_files": [],
                                         "preexisting_untracked_dirs": []}})),
            item(json!({"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": format!("done {SECRET}")}]})),
        ]),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of Codex M10 response items",
        &fixture.root,
    );
    let codex = agent_counts(&report, "codex");
    assert_eq!(codex["records"], 9);
    assert_eq!(report["failures"], 0, "the rollout reports no failure");
    // Header, prompt, patch call, patch output, web search, inter-agent
    // message, sub-agent notification and answer.
    assert_eq!(codex["converted_records"], 8, "{report:#}");
    assert_eq!(codex["unknown_records"], 0, "{report:#}");
    assert_eq!(codex["orphan_tool_results"], 0, "{report:#}");
    assert_eq!(codex["no_event_records"], 0, "{report:#}");
    assert_eq!(codex["ignored_records"], 1, "{report:#}");
    let signatures: Vec<&str> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "codex")
        .filter_map(|class| class["signature"].as_str())
        .collect();
    assert_eq!(
        signatures,
        vec!["payload.type=ghost_snapshot type=response_item reason=ghost-snapshot"],
        "{report:#}"
    );
}

/// FSA2 round F: Codex's code mode (0.156 on) writes each later output of a
/// running `exec` cell, its `notify`, as one more `custom_tool_call_output`
/// with the cell's call ID and `name: "exec"`. The fleet re-run found them
/// as `orphan-tool-result ... call=already-paired` (Codex 0.159.2 and
/// 0.162.1). Their call converted, so each is a further output of it and
/// converts; only a result whose call is in no record stays an orphan.
#[test]
fn codex_code_mode_exec_notifications_are_outputs_of_their_call() {
    let mut log = FailureLog::new("session_file_audit", "codex_exec_notifications");
    let mut fixture = Fixture::new();
    let id = "0b0e2f8e-2222-4222-8222-0000000000f0";
    let item = |payload: Value| json!({"timestamp": "2026-10-01T00:00:02Z", "type": "response_item", "payload": payload});
    let output = |text: String| {
        item(
            json!({"type": "custom_tool_call_output", "call_id": "call_cell", "name": "exec",
                    "output": [{"type": "input_text", "text": text}]}),
        )
    };
    fixture.write(
        "codex",
        &format!(".codex/sessions/2026/10/01/rollout-2026-10-01T00-00-00-{id}.jsonl"),
        &jsonl(&[
            json!({"timestamp": "2026-10-01T00:00:00Z", "type": "session_meta",
                   "payload": {"id": id, "cwd": "/work/proj", "originator": "codex_cli_rs",
                               "cli_version": CODEX_VERSION, "timestamp": "2026-10-01T00:00:00Z"}}),
            item(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": format!("run {SECRET}")}]})),
            item(json!({"type": "custom_tool_call", "status": "completed",
                        "call_id": "call_cell", "name": "exec",
                        "input": format!("notify({SECRET})")})),
            output(format!("started {SECRET}")),
            item(json!({"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": format!("waiting {SECRET}")}]})),
            output(format!("progress {SECRET}")),
            output(format!("finished {SECRET}")),
            item(json!({"type": "custom_tool_call_output", "call_id": "call_other_file",
                        "output": [{"type": "input_text", "text": format!("lost {SECRET}")}]})),
        ]),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of Codex exec notifications",
        &fixture.root,
    );
    let codex = agent_counts(&report, "codex");
    assert_eq!(codex["records"], 8);
    assert_eq!(report["failures"], 0, "{report:#}");
    // Header, prompt, call, its three outputs and the answer.
    assert_eq!(codex["converted_records"], 7, "{report:#}");
    assert_eq!(codex["orphan_tool_results"], 1, "{report:#}");
    assert_eq!(codex["ahr_count_mismatches"], 0, "{report:#}");
    let orphans: Vec<&str> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["kind"] == "orphan-tool-result")
        .filter_map(|class| class["signature"].as_str())
        .collect();
    assert_eq!(
        orphans,
        vec!["payload.type=custom_tool_call_output type=response_item call=absent"],
        "{report:#}"
    );
}

/// FSA2m classes M4, M5 and M9: an AntiGravity conversation is found
/// whichever artefact holds it — a transcript, a `conversations/<id>.db`
/// with no transcript, or the IDE's sealed `conversations/<id>.pb` — and is
/// audited once: a conversation with a transcript and a database is read
/// from the transcript, and the copies the IDE and its demo-mode backup hold
/// of the same conversation are counted as `duplicate-copy`. A `.pb` that
/// does not decrypt is a reported parse failure, never a silent omission.
/// Before the fix, discovery walked only `brain/`: the database-only and
/// `.pb` conversations were not audited at all.
#[test]
fn antigravity_trajectory_stores_are_discovered_once_and_convert() {
    use ah_agents::agy_session::trajectory::fixture::{
        FixtureStep, source, status, step_type, write_database, write_protobuf,
    };
    let mut log = FailureLog::new("session_file_audit", "agy_trajectory_stores");
    let mut fixture = Fixture::new();
    let gemini = fixture.root.join(".gemini");
    let s = |text: &str| text.to_string();
    let user = |created_at: i64| FixtureStep {
        step_type: step_type::USER_INPUT,
        status: status::DONE,
        source: source::USER_EXPLICIT,
        created_at,
        user_query: Some(format!("hi {SECRET}")),
        ..FixtureStep::default()
    };

    // A: only a database (M5).
    let a = "0b0e2f8e-7777-4777-8777-0000000000a1";
    write_database(
        &gemini.join("antigravity-cli/conversations").join(format!("{a}.db")),
        a,
        &[
            user(1_790_000_000),
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_790_000_001,
                planner: Some((
                    format!("Running {SECRET}"),
                    s(""),
                    vec![(s("call-a"), s("run_command"), s(r#"{"CommandLine":"ls"}"#))],
                )),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::RUN_COMMAND,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_790_000_002,
                answers: Some((s("call-a"), s("run_command"), s(r#"{"CommandLine":"ls"}"#))),
                run_command: Some((s("ls"), format!("out {SECRET}"), 0)),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::CONVERSATION_HISTORY,
                status: status::DONE,
                source: source::SYSTEM,
                created_at: 1_790_000_003,
                conversation_history: Some(format!("digest {SECRET}")),
                ..FixtureStep::default()
            },
        ],
    );

    // B: the IDE's sealed trajectory (M4), in the app's root, the IDE's
    // root and the IDE's demo-mode backup; its planner step was cleared and
    // only the tool step records the call (M9).
    let b = "0b0e2f8e-7777-4777-8777-0000000000b1";
    let b_steps = [
        user(1_790_000_100),
        FixtureStep {
            step_type: step_type::PLANNER_RESPONSE,
            status: status::CLEARED,
            source: source::MODEL,
            created_at: 1_790_000_101,
            ..FixtureStep::default()
        },
        FixtureStep {
            step_type: step_type::VIEW_FILE,
            status: status::DONE,
            source: source::MODEL,
            created_at: 1_790_000_102,
            answers: Some((s("call-b"), s("view_file"), s(r#"{"AbsolutePath":"/w/a"}"#))),
            view_file: Some((s("file:///w/a"), format!("body {SECRET}"))),
            ..FixtureStep::default()
        },
    ];
    for root in ["antigravity", "antigravity-ide", "antigravity-backup"] {
        write_protobuf(
            &gemini.join(root).join("conversations").join(format!("{b}.pb")),
            b,
            Some("file:///work/proj"),
            &b_steps,
        );
    }

    // C: a transcript and its database; read from the transcript.
    let c = "0b0e2f8e-7777-4777-8777-0000000000c1";
    fixture.write(
        "anti-gravity",
        &format!(".gemini/antigravity/brain/{c}/.system_generated/logs/transcript_full.jsonl"),
        &jsonl(&[
            json!({"type": "USER_INPUT", "step_index": 0, "created_at": "2026-10-01T00:00:00Z",
                   "content": format!("<USER_REQUEST>hi {SECRET}</USER_REQUEST>")}),
            json!({"type": "PLANNER_RESPONSE", "step_index": 1, "content": "Reading.",
                   "tool_calls": [{"name": "view_file", "args": {"AbsolutePath": "\"/w\""}}]}),
            json!({"type": "VIEW_FILE", "step_index": 2, "content": SECRET}),
        ]),
    );
    write_database(
        &gemini.join("antigravity/conversations").join(format!("{c}.db")),
        c,
        &[user(1_790_000_200)],
    );

    // D: a `.pb` that is not sealed with the language server's key.
    let d = "0b0e2f8e-7777-4777-8777-0000000000d1";
    let d_path = gemini.join("antigravity-ide/conversations").join(format!("{d}.pb"));
    std::fs::write(&d_path, [0x5a_u8; 96]).expect("write undecryptable trajectory");
    std::fs::create_dir_all(gemini.join("antigravity-ide/brain").join(d)).expect("brain dir");
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(&output, "audit --json of AntiGravity stores", &fixture.root);
    let agy = agent_counts(&report, "anti-gravity");
    assert_eq!(agy["sessions"], 4, "A, B, C and D, each once: {report:#}");
    assert_eq!(agy["parse_failures"], 1, "D is reported: {report:#}");
    // A: 4 steps, B: 3, C: 3 transcript lines.
    assert_eq!(agy["records"], 10, "{report:#}");
    assert_eq!(agy["converted_records"], 8, "{report:#}");
    // The cleared planner step and the prior-conversation digest: skipped
    // by design, with their reasons (FSA2 round E counts them as ignored).
    assert_eq!(agy["ignored_records"], 2, "{report:#}");
    assert_eq!(agy["no_event_records"], 0, "{report:#}");
    assert_eq!(agy["unknown_records"], 0, "{report:#}");
    assert_eq!(agy["orphan_tool_results"], 0, "{report:#}");
    assert_eq!(agy["sessions_without_timestamps"], 0, "{report:#}");
    let skipped: Vec<(String, u64)> = report["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .filter(|row| row["agent"] == "anti-gravity")
        .map(|row| {
            (
                row["reason"].as_str().unwrap_or_default().to_string(),
                row["files"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        skipped,
        vec![("duplicate-copy".to_string(), 2)],
        "B's IDE and backup copies: {report:#}"
    );
    let signatures: Vec<&str> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "anti-gravity")
        .filter_map(|class| class["signature"].as_str())
        .collect();
    for (kind, reason) in [
        (
            "type=CONVERSATION_HISTORY",
            "reason=prior-conversation-digest",
        ),
        ("type=PLANNER_RESPONSE", "reason=empty-step"),
    ] {
        assert!(
            signatures
                .iter()
                .any(|signature| signature.starts_with(kind) && signature.ends_with(reason)),
            "{kind} … {reason} in {signatures:?}"
        );
    }
    assert!(
        signatures.contains(&"store:undecryptable"),
        "{signatures:?}"
    );
    assert_eq!(report["store_files"]["anti-gravity"]["pb"], 4, "{report:#}");
}

/// FSA2w G2: an AntiGravity conversation whose database records no
/// workspace (eli-pc held two) has a working directory when every entry
/// `agy`'s prompt history (`history.jsonl`) keeps for it names the same one,
/// and the audit's provenance counts it; one whose entries disagree has
/// none. Before the fix the identity read only the database, and both were
/// counted among the sessions without a cwd.
#[test]
fn antigravity_workspace_recorded_only_in_the_prompt_history_is_a_cwd() {
    use ah_agents::agy_session::trajectory::fixture::{
        FixtureStep, source, status, step_type, write_database,
    };
    let mut log = FailureLog::new("session_file_audit", "agy_history_workspace");
    let fixture = Fixture::new();
    let root = fixture.root.join(".gemini/antigravity-cli");
    let agreeing = "0b0e2f8e-7777-4777-8777-0000000000e1";
    let disagreeing = "0b0e2f8e-7777-4777-8777-0000000000e2";
    for (id, created_at) in [(agreeing, 1_790_000_300), (disagreeing, 1_790_000_400)] {
        write_database(
            &root.join("conversations").join(format!("{id}.db")),
            id,
            &[FixtureStep {
                step_type: step_type::USER_INPUT,
                status: status::DONE,
                source: source::USER_EXPLICIT,
                created_at,
                user_query: Some(format!("hi {SECRET}")),
                ..FixtureStep::default()
            }],
        );
    }
    std::fs::write(
        root.join("history.jsonl"),
        jsonl(&[
            json!({"conversationId": agreeing, "display": "x", "timestamp": 1,
                   "workspace": "C:\\w\\p"}),
            json!({"conversationId": disagreeing, "display": "x", "timestamp": 2,
                   "workspace": "C:\\w\\p"}),
            json!({"conversationId": agreeing, "display": "y", "timestamp": 3,
                   "workspace": "C:\\w\\p"}),
            json!({"conversationId": disagreeing, "display": "y", "timestamp": 4,
                   "workspace": "C:\\w\\q"}),
        ]),
    )
    .expect("write prompt history");
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(&output, "audit --json of AntiGravity stores", &fixture.root);
    let agy = agent_counts(&report, "anti-gravity");
    assert_eq!(agy["sessions"], 2, "{report:#}");
    assert_eq!(agy["parse_failures"], 0, "{report:#}");
    assert_eq!(
        agy["sessions_without_cwd"], 1,
        "only the conversation whose history disagrees: {report:#}"
    );
}

/// The legacy Goose JSONL session (Goose 1.0-1.9, `sessions/<stem>.jsonl`) of
/// FSA2m class M8: a `SessionMetadata` header with no session id, and
/// messages whose tool request and response are wrapped in Goose's
/// `{"status","value"|"error"}` envelope, one of them the error variant.
fn goose_legacy_jsonl() -> String {
    jsonl(&[
        json!({"working_dir": format!("/work/{SECRET}"), "description": format!("legacy {SECRET}"),
               "schedule_id": null, "message_count": 5, "total_tokens": 120, "input_tokens": 100,
               "output_tokens": 20, "accumulated_total_tokens": 120,
               "accumulated_input_tokens": 100, "accumulated_output_tokens": 20}),
        json!({"role": "user", "created": 1_740_823_000,
               "content": [{"type": "text", "text": format!("show it {SECRET}")}]}),
        json!({"role": "assistant", "created": 1_740_823_001, "content": [
            {"type": "toolRequest", "id": "toolu_read", "toolCall": {"status": "success",
             "value": {"name": "developer__text_editor", "arguments": {"path": SECRET}}}}]}),
        json!({"role": "user", "created": 1_740_823_002, "content": [
            {"type": "toolResponse", "id": "toolu_read", "toolResult": {"status": "success",
             "value": [{"type": "text", "text": SECRET, "annotations": {"audience": ["assistant"]}},
                       {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png",
                        "annotations": {"priority": 0.0}}]}}]}),
        json!({"role": "assistant", "created": 1_740_823_003, "content": [
            {"type": "toolRequest", "id": "toolu_bad",
             "toolCall": {"status": "error", "error": format!("bad call {SECRET}")}}]}),
        json!({"role": "user", "created": 1_740_823_004, "content": [
            {"type": "toolResponse", "id": "toolu_bad",
             "toolResult": {"status": "error", "error": format!("no tool {SECRET}")}}]}),
        json!({"role": "assistant", "created": 1_740_823_005,
               "content": [{"type": "text", "text": format!("done {SECRET}")}]}),
    ])
}

/// FSA2m class M8: every record of a legacy Goose JSONL session converts
/// (before the fix the header and the tool request were rejected), and a
/// legacy file that Goose 1.10+ also imported into the `sessions.db` beside
/// it is audited once, from the store, the file counted as `duplicate-copy`.
#[test]
fn goose_legacy_jsonl_sessions_convert_and_are_audited_once() {
    let mut log = FailureLog::new("session_file_audit", "goose_legacy_jsonl");
    let stem = "20250301_101500";
    // Goose's store is platform-specific (`%APPDATA%\Block\goose\data` on
    // Windows); the legacy files lie beside `sessions.db`.
    let sessions_dir = ah_core::agent_paths::goose_sessions_dir_relative();
    let mut fixture = Fixture::new();
    let session_file = fixture.write(
        "goose",
        &sessions_dir.join(format!("{stem}.jsonl")).to_string_lossy(),
        &goose_legacy_jsonl(),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of a legacy Goose session",
        &fixture.root,
    );
    assert_eq!(report["failures"], 0, "{report:#}");
    let goose = agent_counts(&report, "goose");
    assert_eq!(goose["sessions"], 1, "{report:#}");
    assert_eq!(goose["records"], 7, "{report:#}");
    assert_eq!(
        goose["converted_records"], 7,
        "every record converts: {report:#}"
    );
    assert_eq!(goose["record_parse_failures"], 0, "{report:#}");
    assert_eq!(goose["no_event_records"], 0, "{report:#}");
    assert_eq!(goose["unknown_records"], 0, "{report:#}");
    assert_eq!(
        goose["orphan_tool_results"], 0,
        "both calls pair: {report:#}"
    );
    assert_eq!(goose["provenance_failures"], 0, "{report:#}");

    // Goose 1.10+ imported it into `sessions.db` under its stem: a store of
    // Goose's schema (written by the Goose converter), whose session of that
    // id then holds one row per message line, of the line's role and
    // creation time, as `SessionStorage::import_legacy` writes them.
    let source = fixture.write_source_session(SOURCE_SESSION);
    let store = fixture
        .root
        .join(&sessions_dir)
        .join(ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE);
    let run = fixture.ah(
        &mut log,
        "convert to goose under the legacy id",
        &[
            "session-file",
            "convert",
            &source.to_string_lossy(),
            "--from",
            "claude-code",
            "--to",
            "goose",
            "--allow-missing-cwd",
            "--session-id",
            stem,
            "--output",
            &store.to_string_lossy(),
        ],
        None,
    );
    assert!(
        run.status.success(),
        "convert to goose failed; see the test log"
    );
    let import_legacy_messages = || {
        let conn = rusqlite::Connection::open(&store).expect("open the Goose store");
        conn.execute("DELETE FROM messages WHERE session_id = ?1", [stem])
            .expect("clear the converted messages");
        let text = std::fs::read_to_string(&session_file).expect("read the legacy file");
        for line in text.lines().skip(1) {
            let message: Value = serde_json::from_str(line).expect("legacy message");
            conn.execute(
                "INSERT INTO messages (session_id, role, content_json, created_timestamp) \
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    stem,
                    message["role"].as_str().expect("role"),
                    message["content"].to_string(),
                    message["created"].as_i64().expect("created"),
                ],
            )
            .expect("import a legacy message");
        }
    };
    import_legacy_messages();
    fixture.settle();

    let skipped_rows = |report: &Value| -> Vec<(String, String, u64)> {
        report["skipped"]
            .as_array()
            .expect("skipped")
            .iter()
            .filter(|row| row["agent"] == "goose")
            .map(|row| {
                (
                    row["agent"].as_str().unwrap_or_default().to_string(),
                    row["reason"].as_str().unwrap_or_default().to_string(),
                    row["files"].as_u64().unwrap_or_default(),
                )
            })
            .collect()
    };
    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of an imported legacy Goose session",
        &fixture.root,
    );
    let goose = agent_counts(&report, "goose");
    assert_eq!(goose["sessions"], 1, "the store's copy only: {report:#}");
    assert_eq!(goose["parse_failures"], 0, "{report:#}");
    assert_eq!(
        skipped_rows(&report),
        vec![("goose".to_string(), "duplicate-copy".to_string(), 1)],
        "the legacy file is counted as a copy: {report:#}"
    );

    // A Goose 1.9 or older that kept writing to the file after the import
    // appended a message the store does not hold: the file is a session of
    // its own again, so that message is not left unread.
    let mut text = std::fs::read_to_string(&session_file).expect("read the legacy file");
    text.push_str(&jsonl(&[json!({"role": "user", "created": 1_740_823_100,
        "content": [{"type": "text", "text": format!("later {SECRET}")}]})]));
    std::fs::write(&session_file, text).expect("append to the legacy file");
    fixture.settle();
    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of a legacy Goose session written after its import",
        &fixture.root,
    );
    let goose = agent_counts(&report, "goose");
    assert_eq!(
        goose["sessions"], 2,
        "the store's session and the file, which holds more: {report:#}"
    );
    assert_eq!(goose["parse_failures"], 0, "{report:#}");
    assert_eq!(skipped_rows(&report), Vec::new(), "{report:#}");
}

/// FSA2 round D, FSA1 classes 9 and 11 (Fleet-Session-Archive milestones,
/// FSA1's "Failure classes"): store files that are no session transcripts
/// are classified, never read as sessions and never counted as failures.
///
/// - Class 9: Claude Code's workflow tool keeps a journal
///   (`<project>/<session>/subagents/workflows/<workflow>/journal.jsonl`,
///   records `launched`, `started`, `result`) beside the sub-agent
///   transcripts it starts. The journal was read as a session and refused
///   (`read:no-events`); the transcript beside it is a session.
/// - Class 11, Grok: a session directory holding only `summary.json`, whose
///   message counts are zero, is an empty session; `session_search.sqlite`
///   is Grok's own search index.
/// - Class 11, Gemini CLI: a project directory holding only `.project_root`
///   holds no session.
///
/// The shapes are those of the fleet's stores, counted structurally
/// (read-only, file layouts and key names only); the content here is
/// synthetic, with the secret marker in the journal's label and result, the
/// Grok summary and the Gemini project root, none of which may appear in the
/// report.
#[test]
fn store_files_that_are_not_sessions_are_classified_not_failed() {
    let mut log = FailureLog::new("session_file_audit", "non_session_store_files");
    let mut fixture = Fixture::new();
    let session = "0b0e2f8e-1111-4111-8111-0000000000d1";
    fixture.add_claude(
        &format!(".claude/projects/-work-proj/{session}.jsonl"),
        "/work/proj",
        &[],
    );
    let workflow =
        format!(".claude/projects/-work-proj/{session}/subagents/workflows/wf_0b0e2f8e-d01");
    fixture.add_claude(
        &format!("{workflow}/agent-a0b0e2f8e00d1.jsonl"),
        "/work/proj",
        &[],
    );
    let raw = |relative: &str, content: &str| {
        let path = fixture.root.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write store file");
    };
    raw(
        &format!("{workflow}/journal.jsonl"),
        &jsonl(&[
            json!({"type": "launched"}),
            json!({"type": "started", "agentId": "a0b0e2f8e00d1", "key": "review-1",
                   "label": format!("review {SECRET}"), "phase": "review"}),
            json!({"type": "result", "agentId": "a0b0e2f8e00d1", "key": "review-1",
                   "result": format!("verdict {SECRET}")}),
        ]),
    );
    raw(
        ".grok/sessions/%2Fwork%2Fproj/0b0e2f8e-5555-4555-8555-0000000000d1/summary.json",
        &json!({"info": {"id": "0b0e2f8e-5555-4555-8555-0000000000d1", "cwd": "/work/proj"},
                "session_summary": format!("summary {SECRET}"),
                "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:01Z",
                "num_messages": 0, "num_chat_messages": 0, "current_model_id": "grok-build",
                "chat_format_version": 1})
        .to_string(),
    );
    // Never opened: only its name and place make it Grok's search index.
    raw(".grok/sessions/session_search.sqlite", "SQLite format 3\0");
    raw(
        ".gemini/tmp/0b0e2f8e/.project_root",
        &format!("/work/{SECRET}"),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of non-session store files",
        &fixture.root,
    );
    assert_eq!(
        report["failures"], 0,
        "no store file is a failure: {report:#}"
    );
    let claude = agent_counts(&report, "claude-code");
    assert_eq!(
        claude["sessions"], 2,
        "the session and the workflow's sub-agent transcript, not the journal: {report:#}"
    );
    assert_eq!(claude["parse_failures"], 0, "{report:#}");
    let grok = agent_counts(&report, "grok");
    assert_eq!(
        grok["sessions"], 1,
        "the summary-only session directory is a session: {report:#}"
    );
    assert_eq!(grok["empty_sessions"], 1, "with no messages: {report:#}");
    assert_eq!(grok["parse_failures"], 0, "{report:#}");
    assert!(
        agent_counts(&report, "gemini").get("sessions").is_none(),
        "a project directory with only `.project_root` holds no session: {report:#}"
    );
    let mut skipped: Vec<(String, String, u64)> = report["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .map(|row| {
            (
                row["agent"].as_str().unwrap_or_default().to_string(),
                row["reason"].as_str().unwrap_or_default().to_string(),
                row["files"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    skipped.sort();
    assert_eq!(
        skipped,
        vec![
            (
                "claude-code".to_string(),
                "not-a-session:workflow-journal".to_string(),
                1
            ),
            (
                "gemini".to_string(),
                "not-a-session:project-root-marker".to_string(),
                1
            ),
            (
                "grok".to_string(),
                "not-a-session:search-index".to_string(),
                1
            ),
        ],
        "each non-session file is counted under its reason"
    );

    let text = fixture.audit_text(&mut log, None);
    assert_no_content(&text, "audit of non-session store files", &fixture.root);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("not-a-session:workflow-journal"),
        "the text report names the reason"
    );
}

/// FSA2m class M11: a Gemini CLI 0.6x session file's bookkeeping records
/// (`$set` metadata updates, which the fleet audit reported as a "hash-keyed"
/// object, a `$patch` history rewrite, a `$rewindTo`), its notices
/// (`info`, `warning`, `error`) and a message appended again under its id
/// each convert to no event for a documented reason (counted `ignored`), and
/// the appended message's tool call converts once. A pre-0.4x `session-*.json` document is
/// a session too, one that a later Gemini CLI migrated to the `.jsonl` beside
/// it is a `duplicate-copy`, and the project's prompt log and saved chat are
/// classified as no sessions.
#[test]
fn gemini_bookkeeping_records_legacy_documents_and_project_files_are_settled() {
    let mut log = FailureLog::new("session_file_audit", "gemini_records_and_layout");
    let mut fixture = Fixture::new();
    let header = |id: &str| {
        json!({"sessionId": id, "projectHash": "0b0e2f8e", "startTime": "2026-05-13T18:59:00.000Z",
               "lastUpdated": "2026-05-13T18:59:00.000Z", "kind": "main"})
    };
    let set = || json!({"$set": {"lastUpdated": "2026-05-13T19:00:00.000Z"}});
    let call = json!({"id": "call_1", "name": "run_shell_command", "args": {"command": SECRET},
                      "result": [{"text": SECRET}], "status": "success",
                      "timestamp": "2026-05-13T18:59:03.000Z"});
    let answer = json!({"id": "m2", "timestamp": "2026-05-13T18:59:02.000Z", "type": "gemini",
                        "content": format!("on it {SECRET}"), "thoughts": [], "model": "gemini-x"});
    let mut answer_with_call = answer.clone();
    answer_with_call["toolCalls"] = json!([call]);
    let mut answer_with_tokens = answer_with_call.clone();
    answer_with_tokens["tokens"] =
        json!({"input": 1, "output": 1, "cached": 0, "thoughts": 0, "tool": 0, "total": 2});
    let notice = |kind: &str| {
        json!({"id": format!("n-{kind}"), "timestamp": "2026-05-13T18:59:05.000Z", "type": kind,
               "content": format!("{kind} {SECRET}")})
    };
    fixture.write(
        "gemini",
        ".gemini/tmp/0b0e2f8e/chats/session-2026-05-13T18-59-0b0e2f8e.jsonl",
        &jsonl(&[
            header("0b0e2f8e-1111-4111-8111-0000000000e1"),
            json!({"id": "m1", "timestamp": "2026-05-13T18:59:01.000Z", "type": "user",
                   "content": [{"text": format!("list {SECRET}")}]}),
            set(),
            answer,
            answer_with_call,
            answer_with_tokens,
            set(),
            notice("info"),
            notice("warning"),
            notice("error"),
            json!({"$patch": {"updates": [{"id": "m2", "content": "masked"}]}}),
            json!({"$rewindTo": "m2"}),
        ]),
    );
    // A pre-0.4x session: one document.
    let legacy = json!({
    "sessionId": "0b0e2f8e-1111-4111-8111-0000000000e2", "projectHash": "0b0e2f8f",
    "startTime": "2025-11-26T13:00:00.000Z", "lastUpdated": "2025-11-26T13:00:09.000Z",
    "messages": [
        {"id": "u1", "timestamp": "2025-11-26T13:00:01.000Z", "type": "user",
         "content": format!("hello {SECRET}")},
        {"id": "g1", "timestamp": "2025-11-26T13:00:02.000Z", "type": "gemini",
         "content": format!("hi {SECRET}"), "toolCalls": [call],
         "thoughts": [{"subject": "s", "description": SECRET,
                       "timestamp": "2025-11-26T13:00:02.000Z"}],
         "tokens": {"input": 1, "output": 1, "cached": 0, "thoughts": 0, "tool": 0, "total": 2},
         "model": "gemini-x"}
    ]});
    let legacy_text = serde_json::to_string_pretty(&legacy).expect("render legacy document");
    fixture.write(
        "gemini",
        ".gemini/tmp/0b0e2f8f/chats/session-2025-11-26T13-00-0b0e2f8e.json",
        &legacy_text,
    );
    // A legacy document a later Gemini CLI migrated to the JSONL beside it.
    let root = fixture.root.clone();
    let raw = |relative: &str, content: &str| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write store file");
    };
    raw(
        ".gemini/tmp/0b0e2f8f/chats/session-2025-11-27T15-51-0b0e2f8f.json",
        &legacy_text,
    );
    fixture.write(
        "gemini",
        ".gemini/tmp/0b0e2f8f/chats/session-2025-11-27T15-51-0b0e2f8f.jsonl",
        &jsonl(&[
            header("0b0e2f8e-1111-4111-8111-0000000000e3"),
            json!({"id": "u1", "timestamp": "2025-11-27T15:51:01.000Z", "type": "user",
                   "content": format!("hello {SECRET}")}),
        ]),
    );
    raw(
        ".gemini/tmp/0b0e2f8f/logs.json",
        &json!([{"sessionId": "0b0e2f8e-1111-4111-8111-0000000000e2", "messageId": 0,
                 "type": "user", "message": SECRET, "timestamp": "2025-11-26T13:00:01.000Z"}])
        .to_string(),
    );
    raw(
        ".gemini/tmp/0b0e2f8f/checkpoint-review.json",
        &json!([{"role": "user", "parts": [{"text": SECRET}]}]).to_string(),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(&output, "audit --json of Gemini CLI stores", &fixture.root);
    assert_eq!(report["failures"], 0, "{report:#}");
    let gemini = agent_counts(&report, "gemini");
    assert_eq!(
        gemini["sessions"], 3,
        "the 0.6x file, the legacy document and the migrated file: {report:#}"
    );
    assert_eq!(gemini["parse_failures"], 0, "{report:#}");
    assert_eq!(gemini["unknown_records"], 0, "{report:#}");
    assert_eq!(gemini["orphan_tool_results"], 0, "{report:#}");
    assert_eq!(
        gemini["no_event_records"], 0,
        "every record not converted is ignored for a reason: {report:#}"
    );
    assert_eq!(gemini["ignored_records"], 8, "{report:#}");
    // 0.6x file: header, user, the answer's first and second records;
    // legacy document: header and two messages; migrated file: 2.
    assert_eq!(gemini["converted_records"], 9, "{report:#}");
    let mut no_event: Vec<(String, u64)> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "gemini" && class["kind"] == "ignored")
        .map(|class| {
            (
                class["signature"].as_str().unwrap_or_default().to_string(),
                class["records"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    no_event.sort();
    let reasons: Vec<(String, u64)> = no_event
        .iter()
        .map(|(signature, records)| {
            let reason = signature
                .split_whitespace()
                .find_map(|part| part.strip_prefix("reason="))
                .unwrap_or("<none>")
                .to_string();
            (reason, *records)
        })
        .fold(
            Vec::new(),
            |mut sums: Vec<(String, u64)>, (reason, records)| {
                match sums.iter_mut().find(|(known, _)| *known == reason) {
                    Some((_, sum)) => *sum += records,
                    None => sums.push((reason, records)),
                }
                sums
            },
        );
    let mut reasons = reasons;
    reasons.sort();
    assert_eq!(
        reasons,
        vec![
            ("history-rewrite".to_string(), 1),
            ("message-update".to_string(), 1),
            ("metadata-update".to_string(), 2),
            ("notice".to_string(), 3),
            ("rewind".to_string(), 1),
        ],
        "every ignored record has its documented reason: {no_event:?} {report:#}"
    );
    let mut skipped: Vec<(String, String, u64)> = report["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .map(|row| {
            (
                row["agent"].as_str().unwrap_or_default().to_string(),
                row["reason"].as_str().unwrap_or_default().to_string(),
                row["files"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    skipped.sort();
    assert_eq!(
        skipped,
        vec![
            ("gemini".to_string(), "duplicate-copy".to_string(), 1),
            (
                "gemini".to_string(),
                "not-a-session:chat-checkpoint".to_string(),
                1
            ),
            (
                "gemini".to_string(),
                "not-a-session:prompt-log".to_string(),
                1
            ),
        ],
        "{report:#}"
    );
}

/// FSA2m residual: a conversation with only the lossy `transcript.jsonl`
/// and a trajectory store is read from the store, which the reader fills
/// from that transcript where `agy` cleared it, so it is no lossy input;
/// one with the lossy transcript alone still is. Before the fix, both were
/// read from the lossy transcript and reported as lossy inputs.
#[test]
fn antigravity_lossy_transcript_yields_to_its_store() {
    use ah_agents::agy_session::trajectory::fixture::{
        FixtureStep, source, status, step_type, write_database,
    };
    let mut log = FailureLog::new("session_file_audit", "agy_lossy_transcript_yields_to_store");
    let fixture = Fixture::new();
    let gemini = fixture.root.join(".gemini");
    let lossy_transcript = |id: &str, records: &[Value]| {
        let path = gemini
            .join("antigravity/brain")
            .join(id)
            .join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("logs dir");
        std::fs::write(&path, jsonl(records)).expect("write lossy transcript");
    };
    let cleared = |step_type: i32, created_at: i64| FixtureStep {
        step_type,
        status: status::CLEARED,
        source: source::MODEL,
        created_at,
        ..FixtureStep::default()
    };

    // E: the lossy transcript and a store whose prompt, planner step and
    // file read were cleared; the read still names its call.
    let e = "0b0e2f8e-7777-4777-8777-0000000000e1";
    lossy_transcript(
        e,
        &[
            json!({"type": "USER_INPUT", "step_index": 0, "source": "USER_EXPLICIT",
                   "content": format!("<USER_REQUEST>hi {SECRET}</USER_REQUEST>")}),
            json!({"type": "PLANNER_RESPONSE", "step_index": 1, "thinking": "Reading.",
                   "tool_calls": [{"name": "view_file", "args": {"AbsolutePath": "\"/w\""}}]}),
            json!({"type": "VIEW_FILE", "step_index": 2, "content": SECRET,
                   "truncated_fields": ["content"]}),
        ],
    );
    write_database(
        &gemini.join("antigravity/conversations").join(format!("{e}.db")),
        e,
        &[
            FixtureStep {
                source: source::USER_EXPLICIT,
                ..cleared(step_type::USER_INPUT, 1_790_000_300)
            },
            cleared(step_type::PLANNER_RESPONSE, 1_790_000_301),
            FixtureStep {
                answers: Some((
                    "call-e".to_string(),
                    "view_file".to_string(),
                    r#"{"AbsolutePath":"/w"}"#.to_string(),
                )),
                ..cleared(step_type::VIEW_FILE, 1_790_000_302)
            },
        ],
    );

    // F: the lossy transcript alone.
    let f = "0b0e2f8e-7777-4777-8777-0000000000f1";
    lossy_transcript(
        f,
        &[
            json!({"type": "USER_INPUT", "step_index": 0, "created_at": "2026-10-01T00:00:00Z",
                   "content": format!("<USER_REQUEST>hi {SECRET}</USER_REQUEST>")}),
            json!({"type": "PLANNER_RESPONSE", "step_index": 1, "content": "Hello."}),
        ],
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of a lossy transcript and its store",
        &fixture.root,
    );
    let agy = agent_counts(&report, "anti-gravity");
    assert_eq!(agy["sessions"], 2, "E and F, each once: {report:#}");
    assert_eq!(agy["lossy_inputs"], 1, "only F: {report:#}");
    assert_eq!(agy["parse_failures"], 0, "{report:#}");
    // E: 3 store steps, every one converted with what it lost filled; F: 2.
    assert_eq!(agy["records"], 5, "{report:#}");
    assert_eq!(agy["converted_records"], 5, "{report:#}");
    assert_eq!(agy["no_event_records"], 0, "{report:#}");
    assert_eq!(agy["unknown_records"], 0, "{report:#}");
    assert_eq!(agy["orphan_tool_results"], 0, "{report:#}");
    assert_eq!(agy["sessions_without_timestamps"], 0, "{report:#}");
    assert_eq!(report["store_files"]["anti-gravity"]["db"], 1, "{report:#}");
}

/// FSA2 round E (FSA1 class 10), through the real audit: records each
/// reader knows and deliberately does not convert are counted as `ignored`,
/// each class under the reader's documented reason, and not as `unknown` or
/// `no-event`; a record type, `system` subtype or attachment kind the reader
/// does not know stays `unknown`. The shapes this round converts (a Claude
/// Code `queued_command` prompt and `pr-link`, a Grok server-side web
/// search) are `converted`. Every planted value, the secret marker included, stays out
/// of the report.
#[test]
fn class10_records_not_converted_by_design_are_ignored_by_reason() {
    let mut log = FailureLog::new("session_file_audit", "class10_ignored");
    let mut fixture = Fixture::new();
    let attachment = |kind: &str, extra: Value| {
        let mut body = json!({"type": kind, "content": SECRET});
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            body.extend(extra.clone());
        }
        json!({"type": "attachment", "attachment": body, "uuid": format!("a-{kind}"),
               "parentUuid": "c4", "timestamp": "2026-10-01T00:00:05.000Z"})
        .to_string()
    };
    fixture.add_claude(
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-0000000000e1.jsonl",
        "/work/proj",
        &[
            json!({"type": "pr-link", "prNumber": 7, "prUrl": format!("https://example.invalid/{SECRET}/pull/7"),
                   "prRepository": SECRET, "sessionId": "s"})
            .to_string(),
            json!({"type": "queue-operation", "operation": "enqueue", "content": SECRET}).to_string(),
            json!({"type": "last-prompt", "lastPrompt": SECRET}).to_string(),
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 1, "uuid": "s1",
                   "parentUuid": "c4"})
            .to_string(),
            attachment("total_tokens_reminder", json!({})),
            attachment("hook_success", json!({"stdout": SECRET})),
            attachment("queued_command", json!({"prompt": format!("queued {SECRET}"),
                                                "commandMode": "prompt", "origin": {"kind": "human"}})),
            json!({"type": "a-future-record", "note": SECRET}).to_string(),
            attachment("a_future_attachment", json!({})),
        ],
    );
    fixture.write(
        "grok",
        ".grok/sessions/%2Fwork%2Fproj/0b0e2f8e-5555-4555-8555-0000000000e5/chat_history.jsonl",
        &jsonl(&[
            json!({"type": "system", "content": SECRET}),
            json!({"type": "user", "content": [{"type": "text", "text": format!("search {SECRET}")}]}),
            json!({"type": "backend_tool_call", "kind": {"tool_type": "web_search", "id": "ws_1",
                   "status": "completed", "action": {"type": "search", "query": SECRET,
                   "sources": [{"type": "url", "url": format!("https://example.invalid/{SECRET}")}]}}}),
            json!({"type": "assistant", "content": format!("found {SECRET}")}),
        ]),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(&output, "audit --json of class 10 records", &fixture.root);
    assert_eq!(report["failures"], 0, "{report:#}");
    let claude = agent_counts(&report, "claude-code");
    // The base session's four records, the queued prompt and the PR link
    // (a metadata-only `SessionInfo`, whose URL is the session's one URL in
    // the index text).
    assert_eq!(claude["converted_records"], 6, "{report:#}");
    assert_eq!(claude["ignored_records"], 5, "{report:#}");
    assert_eq!(claude["index_urls"], 1, "{report:#}");
    assert_eq!(claude["ahr_count_mismatches"], 0, "{report:#}");
    assert_eq!(claude["unknown_records"], 2, "{report:#}");
    assert_eq!(claude["no_event_records"], 0, "{report:#}");
    let grok = agent_counts(&report, "grok");
    assert_eq!(grok["converted_records"], 3, "{report:#}");
    assert_eq!(grok["ignored_records"], 1, "{report:#}");
    assert_eq!(grok["unknown_records"], 0, "{report:#}");
    assert_eq!(grok["orphan_tool_results"], 0, "{report:#}");

    let mut classes: Vec<(String, String, String)> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .map(|class| {
            (
                class["agent"].as_str().unwrap_or_default().to_string(),
                class["kind"].as_str().unwrap_or_default().to_string(),
                class["signature"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    classes.sort();
    let class = |agent: &str, kind: &str, signature: &str| {
        (agent.to_string(), kind.to_string(), signature.to_string())
    };
    assert_eq!(
        classes,
        vec![
            class(
                "claude-code",
                "ignored",
                "attachment.type=hook_success type=attachment reason=injected-context"
            ),
            class(
                "claude-code",
                "ignored",
                "attachment.type=total_tokens_reminder type=attachment reason=runtime-state"
            ),
            class(
                "claude-code",
                "ignored",
                "subtype=turn_duration type=system reason=ui-notice"
            ),
            class(
                "claude-code",
                "ignored",
                "type=last-prompt reason=session-metadata"
            ),
            class(
                "claude-code",
                "ignored",
                "type=queue-operation reason=queue-log"
            ),
            class(
                "claude-code",
                "unknown",
                "attachment.type=a_future_attachment type=attachment"
            ),
            class("claude-code", "unknown", "type=a-future-record"),
            class("grok", "ignored", "type=system reason=instructions"),
        ],
        "{report:#}"
    );

    let text = fixture.audit_text(&mut log, None);
    assert_no_content(&text, "audit of class 10 records", &fixture.root);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("Records not converted by design (ignored), by reason:")
            && text.contains("reason=queue-log"),
        "the text report lists the ignored classes apart"
    );
}

/// Claude Code 2.1 sometimes writes a transcript record a second time,
/// whole (the same `uuid` and `parentUuid`), far after the first copy
/// (issue 2026-10-22, "A re-appended Claude Code record converts twice").
/// It is the same message, so the record converts once, at its first place,
/// and the audit counts the copy as `ignored` under `duplicate-record`.
/// Before the fix the copies converted again: the result copy as a further
/// output of its call (the fleet's `call=already-paired`) and the call copy
/// as a second call, so the AHR held both twice.
#[test]
fn a_re_appended_claude_record_is_ignored_as_a_duplicate() {
    let mut log = FailureLog::new("session_file_audit", "claude_duplicate_record");
    let mut fixture = Fixture::new();
    let path = fixture.add_claude(
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-0000000000d1.jsonl",
        "/work/proj",
        &[],
    );
    // Append the call record (c2) and the result record (c3) again, whole,
    // result first, as the fleet's copies come.
    let written = std::fs::read_to_string(&path).expect("read the transcript");
    let lines: Vec<&str> = written.lines().collect();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open the transcript");
    std::io::Write::write_all(
        &mut file,
        format!("{}\n{}\n", lines[2], lines[1]).as_bytes(),
    )
    .expect("append the copies");
    drop(file);
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of a re-appended record",
        &fixture.root,
    );
    assert_eq!(report["failures"], 0, "{report:#}");
    let claude = agent_counts(&report, "claude-code");
    assert_eq!(claude["records"], 6, "{report:#}");
    assert_eq!(claude["converted_records"], 4, "{report:#}");
    assert_eq!(claude["ignored_records"], 2, "{report:#}");
    assert_eq!(claude["orphan_tool_results"], 0, "{report:#}");
    assert_eq!(claude["unknown_records"], 0, "{report:#}");
    assert_eq!(claude["ahr_count_mismatches"], 0, "{report:#}");
    let ignored: Vec<&str> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "claude-code" && class["kind"] == "ignored")
        .filter_map(|class| class["signature"].as_str())
        .collect();
    assert!(
        !ignored.is_empty()
            && ignored.iter().all(|signature| signature.ends_with(" reason=duplicate-record")),
        "{ignored:?} {report:#}"
    );
}

/// FSA2m residuals of the m4 audit (2026-10-23), as synthetic shapes:
/// - Claude Code 2.1.198–2.1.280 artifact-panel records (`frame-link`,
///   `artifact-autoreact-ledger`, `artifact-comment-monitor`) and the
///   `plan_mode`, `plan_mode_exit`, `plan_file_reference` and `diagnostics`
///   attachments were `unknown` without a reason;
/// - a Claude Code sub-agent tool result whose call record (named by
///   `sourceToolAssistantUUID`) is in no file was an `orphan-tool-result`;
/// - a Qwen Code 0.10.5 `system/ui_telemetry` record, the session's last,
///   was `no-event` with `position=after-last-read`.
///
/// Each is now accounted for: the records are `ignored` under their reason,
/// and the result is kept with its call's provenance and counted as
/// `result-call-outside-file`, apart from the orphans. Nothing of the
/// content reaches the report.
#[test]
fn fsa2m_residual_claude_and_qwen_records_are_accounted_for() {
    let mut log = FailureLog::new("session_file_audit", "fsa2m_residuals");
    let mut fixture = Fixture::new();
    let session = "0b0e2f8e-1111-4111-8111-0000000000f1";
    let attachment = |uuid: &str, body: Value| {
        json!({"type": "attachment", "attachment": body, "uuid": uuid, "parentUuid": "c4",
               "isSidechain": false, "sessionId": session, "version": "2.1.220",
               "timestamp": "2026-10-01T00:00:05.000Z"})
        .to_string()
    };
    fixture.add_claude(
        &format!(".claude/projects/-work-proj/{session}.jsonl"),
        "/work/proj",
        &[
            attachment(
                "p1",
                json!({"type": "plan_mode", "reminderType": "full", "isSubAgent": false,
                       "planFilePath": format!("/plans/{SECRET}.md"), "planExists": false}),
            ),
            attachment(
                "p2",
                json!({"type": "plan_mode_exit", "planFilePath": format!("/plans/{SECRET}.md"),
                       "planExists": true}),
            ),
            attachment(
                "p3",
                json!({"type": "plan_file_reference", "planFilePath": format!("/plans/{SECRET}.md"),
                       "planContent": SECRET}),
            ),
            attachment(
                "p4",
                json!({"type": "diagnostics", "isNew": true, "files": [{"uri": SECRET,
                       "diagnostics": [{"message": SECRET, "severity": "Warning", "code": "c",
                                        "source": "lsp", "range": {}}]}]}),
            ),
            json!({"type": "frame-link", "artifactCount": 1, "frameUrl": format!("https://example.invalid/{SECRET}"),
                   "path": SECRET, "title": SECRET, "sessionId": session,
                   "timestamp": "2026-10-01T00:00:06.000Z"})
            .to_string(),
            json!({"type": "artifact-autoreact-ledger", "v": 1, "accountUuid": SECRET, "artifacts": {},
                   "sessionId": session})
            .to_string(),
            json!({"type": "artifact-comment-monitor", "v": 1, "artifacts": {}, "sessionId": session})
                .to_string(),
        ],
    );
    let subagent = |uuid: &str, parent: Option<&str>, kind: &str, message: Value, extra: Value| {
        let mut record = json!({"parentUuid": parent, "isSidechain": true, "agentId": "a1",
                                "userType": "external", "cwd": "/work/proj", "sessionId": session,
                                "version": "2.1.220", "type": kind, "message": message, "uuid": uuid,
                                "timestamp": "2026-10-01T00:00:07.000Z"});
        if let (Some(record), Some(extra)) = (record.as_object_mut(), extra.as_object()) {
            record.extend(extra.clone());
        }
        record
    };
    fixture.write(
        "claude-code",
        &format!(".claude/projects/-work-proj/{session}/subagents/agent-a1.jsonl"),
        &jsonl(&[
            subagent(
                "s1",
                None,
                "user",
                json!({"role": "user", "content": format!("check {SECRET}")}),
                json!({}),
            ),
            subagent(
                "s2",
                Some("s-retracted"),
                "user",
                json!({"role": "user", "content": [{"type": "tool_result",
                       "tool_use_id": "toolu_retracted", "content": SECRET, "is_error": true}]}),
                json!({"sourceToolAssistantUUID": "s-retracted", "toolUseResult": SECRET}),
            ),
            subagent(
                "s3",
                Some("s2"),
                "assistant",
                json!({"role": "assistant", "content": [{"type": "text", "text": SECRET}]}),
                json!({}),
            ),
        ]),
    );
    let qwen = "0b0e2f8e-4444-4444-8444-0000000000f4";
    let qwen_record = |uuid: &str, parent: Option<&str>, kind: &str, extra: Value| {
        let mut record = json!({"uuid": uuid, "parentUuid": parent, "sessionId": qwen,
                                "timestamp": "2026-10-01T00:00:01Z", "type": kind,
                                "cwd": "/work/proj", "version": "0.10.5"});
        if let (Some(record), Some(extra)) = (record.as_object_mut(), extra.as_object()) {
            record.extend(extra.clone());
        }
        record
    };
    fixture.write(
        "qwen",
        &format!(".qwen/projects/-work-proj/chats/{qwen}.jsonl"),
        &jsonl(&[
            qwen_record(
                "q1",
                None,
                "user",
                json!({"message": {"role": "user", "parts": [{"text": SECRET}]}}),
            ),
            qwen_record(
                "q2",
                Some("q1"),
                "system",
                json!({"subtype": "attribution_snapshot", "systemPayload": {"snapshot": {
                       "version": 1, "fileStates": {}, "promptCount": 1,
                       "promptCountAtLastCommit": 0}}}),
            ),
            qwen_record(
                "q3",
                Some("q2"),
                "assistant",
                json!({"message": {"role": "model", "parts": [{"text": SECRET}]}}),
            ),
            qwen_record(
                "q4",
                Some("q3"),
                "system",
                json!({"subtype": "ui_telemetry", "systemPayload": {"uiEvent": {
                       "event.name": "qwen-code.api_response", "model": "m", "duration_ms": 1,
                       "input_token_count": 1, "output_token_count": 1, "response_text": SECRET}}}),
            ),
        ]),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of the FSA2m residuals",
        &fixture.root,
    );
    assert_eq!(report["failures"], 0, "{report:#}");
    let claude = agent_counts(&report, "claude-code");
    for key in [
        "unknown_records",
        "no_event_records",
        "orphan_tool_results",
        "sessions_with_unaccounted_records",
        "ahr_count_mismatches",
    ] {
        assert_eq!(claude[key], 0, "claude-code {key}: {report:#}");
    }
    assert_eq!(claude["ignored_records"], 7, "{report:#}");
    assert_eq!(claude["results_with_call_outside_file"], 1, "{report:#}");
    // The base session's four records, and the sub-agent's prompt and answer.
    assert_eq!(claude["converted_records"], 6, "{report:#}");
    let qwen_counts = agent_counts(&report, "qwen");
    assert_eq!(qwen_counts["no_event_records"], 0, "{report:#}");
    assert_eq!(qwen_counts["unknown_records"], 0, "{report:#}");
    assert_eq!(qwen_counts["ignored_records"], 2, "{report:#}");
    assert_eq!(qwen_counts["converted_records"], 2, "{report:#}");
    assert_eq!(
        report["totals"]["results_with_call_outside_file"], 1,
        "{report:#}"
    );

    let classes: Vec<(String, String, String)> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .map(|class| {
            (
                class["agent"].as_str().unwrap_or_default().to_string(),
                class["kind"].as_str().unwrap_or_default().to_string(),
                class["signature"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let has = |agent: &str, kind: &str, needle: &str| {
        classes
            .iter()
            .any(|(a, k, signature)| a == agent && k == kind && signature.contains(needle))
    };
    for (needle, reason) in [
        ("attachment.type=plan_mode type=attachment", "runtime-state"),
        (
            "attachment.type=plan_mode_exit type=attachment",
            "runtime-state",
        ),
        (
            "attachment.type=plan_file_reference type=attachment",
            "injected-context",
        ),
        (
            "attachment.type=diagnostics type=attachment",
            "injected-context",
        ),
        ("type=frame-link", "session-metadata"),
        ("type=artifact-autoreact-ledger", "session-metadata"),
        ("type=artifact-comment-monitor", "session-metadata"),
    ] {
        assert!(
            has(
                "claude-code",
                "ignored",
                &format!("{needle} reason={reason}")
            ),
            "{needle} is ignored as {reason}: {classes:#?}"
        );
    }
    assert!(
        has(
            "claude-code",
            "result-call-outside-file",
            "type=user parentUuid-chain=broken call=outside-file"
        ),
        "{classes:#?}"
    );
    assert!(
        has(
            "qwen",
            "ignored",
            "subtype=ui_telemetry type=system position=after-last-read reason=telemetry"
        ),
        "{classes:#?}"
    );
    assert!(
        has(
            "qwen",
            "ignored",
            "subtype=attribution_snapshot type=system reason=file-history"
        ),
        "{classes:#?}"
    );

    let text = fixture.audit_text(&mut log, None);
    assert_no_content(&text, "audit of the FSA2m residuals", &fixture.root);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("tool results whose call is outside their file: 1"),
        "the text report counts them apart: {text}"
    );
}

/// FSA2m, OpenCode `type=file` (1.0.105, reported `unknown`): a prompt that
/// mentions a file holds its text part, the `file` part (the attachment) and
/// the two `synthetic` text parts that carry the file's content. Every part
/// converts; the attachment becomes a reference to the file, without the
/// bytes of a pasted image's `data:` URL.
#[test]
fn opencode_file_parts_convert_as_attachments() {
    let mut log = FailureLog::new("session_file_audit", "opencode_file_parts");
    let fixture = Fixture::new();
    let storage = ".local/share/opencode/storage";
    let session = "ses_0b0e2f8e0000file";
    let raw = |relative: &str, value: Value| {
        let path = fixture.root.join(format!("{storage}/{relative}"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, value.to_string()).expect("write storage file");
    };
    raw(
        &format!("session/0b0e2f8e/{session}.json"),
        json!({"id": session, "version": "1.0.105", "projectID": "0b0e2f8e",
               "directory": "/work/proj", "title": "t",
               "time": {"created": 1_770_000_000_000_u64, "updated": 1_770_000_001_000_u64}}),
    );
    let message = |id: &str, role: &str, created: u64| {
        raw(
            &format!("message/{session}/{id}.json"),
            json!({"id": id, "sessionID": session, "role": role, "time": {"created": created}}),
        );
    };
    message("msg_0001", "user", 1_770_000_000_100);
    message("msg_0002", "assistant", 1_770_000_000_200);
    let part = |message: &str, id: &str, value: Value| {
        let mut value = value;
        value["id"] = json!(id);
        value["sessionID"] = json!(session);
        value["messageID"] = json!(message);
        raw(&format!("part/{message}/{id}.json"), value);
    };
    part(
        "msg_0001",
        "prt_0001",
        json!({"type": "text", "text": format!("explain @README {SECRET}")}),
    );
    part(
        "msg_0001",
        "prt_0002",
        json!({"type": "file", "mime": "text/plain", "filename": "README",
               "url": format!("file:///work/{SECRET}/README"),
               "source": {"type": "file", "path": format!("/work/{SECRET}/README"),
                          "text": {"value": "@README", "start": 8, "end": 15}}}),
    );
    part(
        "msg_0001",
        "prt_0003",
        json!({"type": "text", "synthetic": true,
               "text": "Called the Read tool with the following input: {\"filePath\":\"README\"}"}),
    );
    part(
        "msg_0001",
        "prt_0004",
        json!({"type": "text", "synthetic": true, "text": format!("readme {SECRET}")}),
    );
    part(
        "msg_0001",
        "prt_0005",
        json!({"type": "file", "mime": "image/png", "filename": "shot.png",
               "url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg=="}),
    );
    part(
        "msg_0002",
        "prt_0006",
        json!({"type": "text", "text": format!("it says {SECRET}")}),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of OpenCode file parts",
        &fixture.root,
    );
    assert_eq!(report["failures"], 0, "{report:#}");
    let opencode = agent_counts(&report, "opencode");
    assert_eq!(opencode["sessions"], 1, "{report:#}");
    assert_eq!(opencode["parse_failures"], 0, "{report:#}");
    assert_eq!(
        opencode["unknown_records"], 0,
        "the file parts convert: {report:#}"
    );
    // The six parts, and the session itself, which the watcher reads as its
    // header (the native session id, `specs/LLM-Request-Capture.md`
    // LRC-AREQ2).
    assert_eq!(opencode["records"], 7, "{report:#}");
    assert_eq!(opencode["converted_records"], 7, "{report:#}");
}

/// FSA2m class M6, through the real audit: Cursor's three stores (the CLI's
/// `chats/<md5>/<id>/store.db`, the agent transcripts, and the IDE's
/// `state.vscdb`) are discovered, each conversation once (a transcript
/// Cursor wrote from a store it holds is a duplicate copy), and every record
/// of each is accounted for: converted, or ignored under its documented
/// reason (Cursor's instructions, injected context, a compaction summary
/// whose archived messages are read instead, encrypted-only reasoning, the
/// sub-agent marker, a superseded message), with none unknown, lost or
/// orphaned, and nothing of the content in the report. Before Cursor had a
/// reader, `--agents cursor` was refused and none of these stores was read.
#[test]
fn cursor_stores_are_discovered_once_and_every_record_is_accounted() {
    use cursor_fixture::{STORE_CWD, STORE_CWD_MD5, TRANSCRIPT_CWD, write_sample};
    let mut log = FailureLog::new("session_file_audit", "cursor_stores");
    let fixture = Fixture::new();
    let sample = write_sample(
        &fixture.root,
        STORE_CWD,
        STORE_CWD_MD5,
        TRANSCRIPT_CWD,
        SECRET,
    );
    fixture.settle();

    let (output, report) = fixture.audit_json_with(&mut log, &["--agents", "cursor"], None);
    assert_no_content(&output, "audit --json of Cursor stores", &fixture.root);
    assert_eq!(report["failures"], 0, "{report:#}");
    let cursor = agent_counts(&report, "cursor");
    // The store, the transcript-only conversation, and the IDE's two
    // conversations (the draft is empty).
    assert_eq!(cursor["sessions"], 4, "{report:#}");
    assert_eq!(cursor["empty_sessions"], 1, "{report:#}");
    let records = sample.store_records + sample.transcript_records + sample.ide_records;
    let ignored = sample.store_ignored + sample.transcript_ignored;
    assert_eq!(cursor["records"], records, "{report:#}");
    assert_eq!(cursor["converted_records"], records - ignored, "{report:#}");
    assert_eq!(cursor["ignored_records"], ignored, "{report:#}");
    for key in [
        "parse_failures",
        "record_parse_failures",
        "unknown_records",
        "no_event_records",
        "orphan_tool_results",
        "sessions_with_unaccounted_records",
        "ahr_count_mismatches",
        "conversion_failures",
        "panics",
        "timeouts",
        "provenance_failures",
        "index_failures",
        "sessions_without_cwd",
    ] {
        assert_eq!(cursor[key], 0, "cursor {key}: {report:#}");
    }
    assert!(
        cursor["index_urls"].as_u64().is_some_and(|urls| urls >= 1),
        "the tool result's URL reaches the index text: {report:#}"
    );
    assert!(
        report["skipped"]
            .as_array()
            .expect("skipped")
            .contains(&json!({"agent": "cursor", "reason": "duplicate-copy", "files": 1})),
        "the store's own transcript is a duplicate copy: {report:#}"
    );
    let mut reasons: Vec<String> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "cursor")
        .map(|class| {
            assert_eq!(class["kind"], "ignored", "only ignored classes: {report:#}");
            class["signature"]
                .as_str()
                .and_then(|signature| signature.split(" reason=").nth(1))
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    reasons.sort();
    reasons.dedup();
    assert_eq!(
        reasons,
        [
            "compaction-summary",
            "injected-context",
            "instructions",
            "session-metadata",
            "superseded",
            "turn-boundary",
            "unreadable-reasoning",
        ],
        "{report:#}"
    );
    log.note(&format!("store files: {}", report["store_files"]["cursor"]));
}

/// FSA2m class M7, through the real audit: the macOS IDE chat stores are
/// discovered and accounted for. VS Code Copilot Chat sessions (a window's
/// `chatSessions/<id>.json` and the `.jsonl` log beside it, one session; an
/// empty-window session with no request) are read once each, every record
/// converted, ignored under its documented reason, or (a response part of a
/// kind the reader does not know) counted as unknown, and the editing state
/// beside them counted as no session. A Windsurf Cascade
/// (`~/.codeium/windsurf/cascade/<id>.pb`) converts as the AntiGravity
/// trajectory it is, and the implicit trajectory is counted as no session.
/// Zed's threads, which are not converted, are counted as skipped under
/// `unsupported-format:<kind>` rather than not at all. Before this change,
/// `--agents copilot-chat`, `windsurf` and `zed` were refused and none of
/// these stores was read.
#[test]
fn ide_chat_stores_are_discovered_and_every_record_is_accounted() {
    use ah_agents::agy_session::trajectory::fixture::{FixtureStep, step_type, write_protobuf};
    use ah_agents::copilot_chat_session::fixture as copilot_chat;
    use ah_agents::zed_session::fixture as zed;

    let mut log = FailureLog::new("session_file_audit", "ide_chat_stores");
    let fixture = Fixture::new();
    let code = copilot_chat::user_dir(&fixture.root, "Code");
    copilot_chat::write_workspace_session(&code, "w1", false);
    copilot_chat::write_workspace_session(&code, "w1", true);
    copilot_chat::write_editing_state(&code, "w1");
    let insiders = copilot_chat::user_dir(&fixture.root, "Code - Insiders");
    copilot_chat::write_empty_window_session(&insiders, "0c0ffee0-0000-4000-8000-000000000002");

    let windsurf = fixture.root.join(".codeium/windsurf");
    let cascade_id = "5f0c3a52-0000-4000-8000-0000000000aa";
    let call = (
        "call-1".to_string(),
        "view_file".to_string(),
        r#"{"AbsolutePath":"/synthetic/workspace/lib.rs"}"#.to_string(),
    );
    let steps = [
        FixtureStep {
            step_type: step_type::USER_INPUT,
            status: 3,
            source: 4,
            created_at: 1_767_225_600,
            user_query: Some(format!("Explain lib.rs {SECRET}")),
            ..FixtureStep::default()
        },
        FixtureStep {
            step_type: step_type::PLANNER_RESPONSE,
            status: 3,
            source: 2,
            created_at: 1_767_225_601,
            planner: Some(("Reading it.".to_string(), String::new(), vec![call.clone()])),
            ..FixtureStep::default()
        },
        FixtureStep {
            step_type: step_type::VIEW_FILE,
            status: 3,
            source: 2,
            created_at: 1_767_225_602,
            answers: Some(call),
            view_file: Some((
                "file:///synthetic/workspace/lib.rs".to_string(),
                format!("fn helper() {{}} // {SECRET}"),
            )),
            ..FixtureStep::default()
        },
        FixtureStep {
            step_type: step_type::EPHEMERAL_MESSAGE,
            status: 3,
            source: 5,
            created_at: 1_767_225_603,
            ephemeral: Some("Synthetic reminder".to_string()),
            ..FixtureStep::default()
        },
    ];
    write_protobuf(
        &windsurf.join(format!("cascade/{cascade_id}.pb")),
        cascade_id,
        Some("file:///synthetic/workspace"),
        &steps,
    );
    write_protobuf(
        &windsurf.join(format!("implicit/{cascade_id}.pb")),
        cascade_id,
        None,
        &steps,
    );

    // Zed: `threads.db` (a current thread, a plain-JSON legacy one and an
    // empty one), the legacy LMDB store (a thread no Zed migrated, and the
    // original of the legacy one, which `threads.db` holds), the abandoned
    // bincode store, a text thread and an empty one.
    let zed_threads = fixture.root.join("Library/Application Support/Zed/threads");
    let zed_db = zed::write_threads_db(&zed_threads);
    {
        // The current thread carries the secret marker, which no report
        // may show.
        let mut thread = zed::db_thread();
        thread["messages"][0]["User"]["content"][0]["Text"] =
            serde_json::json!(format!("Rename the synthetic helper {SECRET}"));
        let conn = rusqlite::Connection::open(&zed_db).expect("open threads.db");
        conn.execute(
            "UPDATE threads SET data = ?1 WHERE id = ?2",
            rusqlite::params![zed::zstd_json(&thread), zed::THREAD_ID],
        )
        .expect("mark the Zed thread");
    }
    zed::write_lmdb_store(&zed_threads);
    zed::write_lmdb(
        &zed_threads.join("threads-db.0.mdb/data.mdb"),
        4096,
        Some("threads"),
        &[(zed::bincode_key("bincode-thread"), vec![1, 2, 3])],
    );
    let conversations = fixture.root.join(".config/zed/conversations");
    zed::write_text_thread(&conversations, "Synthetic - 1", &zed::text_thread());
    zed::write_text_thread(
        &conversations,
        "Empty - 2",
        &serde_json::json!({"id": null, "zed": "context", "version": "0.4.0", "text": "",
                            "messages": [], "summary": "", "slash_command_output_sections": []}),
    );
    fixture.settle();

    let (output, report) =
        fixture.audit_json_with(&mut log, &["--agents", "copilot-chat,windsurf,zed"], None);
    assert_no_content(&output, "audit --json of IDE chat stores", &fixture.root);
    assert_eq!(report["failures"], 0, "{report:#}");
    let skipped = report["skipped"].as_array().expect("skipped");
    let skipped_files = |agent: &str, reason: &str| {
        skipped
            .iter()
            .find(|row| row["agent"] == agent && row["reason"] == reason)
            .and_then(|row| row["files"].as_u64())
            .unwrap_or(0)
    };
    let zero_keys = [
        "parse_failures",
        "record_parse_failures",
        "no_event_records",
        "orphan_tool_results",
        "sessions_with_unaccounted_records",
        "ahr_count_mismatches",
        "conversion_failures",
        "panics",
        "timeouts",
        "provenance_failures",
        "index_failures",
        "sessions_without_cwd",
    ];

    // Copilot Chat: the log and the empty-window session; the flat copy of
    // the logged session is a duplicate, the editing state no session.
    let copilot = agent_counts(&report, "copilot-chat");
    assert_eq!(copilot["sessions"], 2, "{report:#}");
    assert_eq!(copilot["empty_sessions"], 1, "{report:#}");
    // The session record; request 1: its request, two markdown runs, the
    // reasoning, the tool call, `prepareToolInvocation`, `textEditGroup`,
    // `codeblockUri`, `undoStop` and the references; request 2: its
    // request, the tool call, the warning, the unknown part and the error.
    assert_eq!(copilot["records"], 16, "{report:#}");
    assert_eq!(copilot["converted_records"], 8, "{report:#}");
    assert_eq!(copilot["ignored_records"], 7, "{report:#}");
    assert_eq!(
        copilot["unknown_records"], 1,
        "a part of a kind the reader does not know is counted, not dropped: {report:#}"
    );
    // That unknown record leaves its session with an unaccounted record.
    assert_eq!(
        copilot["sessions_with_unaccounted_records"], 1,
        "{report:#}"
    );
    for key in zero_keys.iter().filter(|key| **key != "sessions_with_unaccounted_records") {
        assert_eq!(copilot[*key], 0, "copilot-chat {key}: {report:#}");
    }
    assert_eq!(
        skipped_files("copilot-chat", "duplicate-copy"),
        1,
        "{report:#}"
    );
    assert_eq!(
        skipped_files("copilot-chat", "not-a-session:chat-editing-state"),
        2,
        "{report:#}"
    );

    // Windsurf: the cascade converts, the implicit trajectory is no session.
    let windsurf = agent_counts(&report, "windsurf");
    assert_eq!(windsurf["sessions"], 1, "{report:#}");
    assert_eq!(windsurf["records"], 4, "{report:#}");
    assert_eq!(windsurf["converted_records"], 3, "{report:#}");
    assert_eq!(windsurf["ignored_records"], 1, "{report:#}");
    assert_eq!(windsurf["unknown_records"], 0, "{report:#}");
    for key in zero_keys {
        assert_eq!(windsurf[key], 0, "windsurf {key}: {report:#}");
    }
    assert_eq!(
        skipped_files("windsurf", "not-a-session:implicit-trajectory"),
        1,
        "{report:#}"
    );

    // Zed: the current thread (13 records: its header, the user message,
    // the agent message's thinking, redacted thinking, text, two tool calls
    // and unknown part, the result whose call is in no message, the resume,
    // the compaction, the second agent message and the unknown message),
    // the legacy thread of `threads.db` and the LMDB thread no Zed migrated
    // (7 each: header, system prompt, question, thinking, redacted thinking,
    // answer, tool call) and the text thread (6: header, question, slash
    // command output, thinking, answer, system note). The empty thread and
    // text thread are empty sessions.
    let zed_counts = agent_counts(&report, "zed");
    assert_eq!(zed_counts["sessions"], 6, "{report:#}");
    assert_eq!(zed_counts["empty_sessions"], 2, "{report:#}");
    assert_eq!(zed_counts["records"], 33, "{report:#}");
    // The result whose call is in no message is counted as an orphan tool
    // result, not as converted.
    assert_eq!(zed_counts["converted_records"], 21, "{report:#}");
    assert_eq!(zed_counts["ignored_records"], 9, "{report:#}");
    assert_eq!(
        zed_counts["unknown_records"], 2,
        "a message and a content variant the reader does not know are counted: {report:#}"
    );
    assert_eq!(
        zed_counts["sessions_with_unaccounted_records"], 1,
        "{report:#}"
    );
    assert_eq!(
        zed_counts["orphan_tool_results"], 1,
        "a result whose call is in no message is kept, and counted: {report:#}"
    );
    assert_eq!(
        zed_counts["sessions_without_cwd"], 1,
        "a text thread records no project: {report:#}"
    );
    for key in zero_keys.iter().filter(|key| {
        !matches!(
            **key,
            "sessions_with_unaccounted_records" | "orphan_tool_results" | "sessions_without_cwd"
        )
    }) {
        assert_eq!(zed_counts[*key], 0, "zed {key}: {report:#}");
    }
    assert_eq!(
        skipped_files("zed", "duplicate-copy"),
        1,
        "the LMDB original of a migrated thread: {report:#}"
    );
    assert_eq!(
        skipped_files("zed", "unsupported-format:zed-bincode-thread"),
        1,
        "{report:#}"
    );
    for gone in [
        "unsupported-format:zed-agent-thread",
        "unsupported-format:zed-lmdb-thread-store",
        "unsupported-format:zed-text-thread",
    ] {
        assert_eq!(skipped_files("zed", gone), 0, "{gone}: {report:#}");
    }

    let mut reasons: Vec<String> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "copilot-chat" && class["kind"] == "ignored")
        .filter_map(|class| {
            class["signature"]
                .as_str()
                .and_then(|signature| signature.split(" reason=").nth(1))
                .map(str::to_string)
        })
        .collect();
    reasons.sort();
    reasons.dedup();
    assert_eq!(
        reasons,
        [
            "applied-edit",
            "error-notice",
            "file-history",
            "injected-context",
            "ui-notice"
        ],
        "{report:#}"
    );
    let mut zed_reasons: Vec<String> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .filter(|class| class["agent"] == "zed" && class["kind"] == "ignored")
        .filter_map(|class| {
            class["signature"]
                .as_str()
                .and_then(|signature| signature.split(" reason=").nth(1))
                .map(str::to_string)
        })
        .collect();
    zed_reasons.sort();
    zed_reasons.dedup();
    assert_eq!(
        zed_reasons,
        [
            "compaction-summary",
            "injected-context",
            "instructions",
            "turn-boundary",
            "unreadable-reasoning"
        ],
        "{report:#}"
    );
    log.note(&format!("store files: {}", report["store_files"]));
}

/// A Claude Code transcript and a Codex rollout that start with a UTF-8
/// byte order mark, as Windows PowerShell 5.1 writes one when a file is
/// rewritten with `Out-File` or `Set-Content -Encoding UTF8`
/// (<https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_character_encoding>),
/// convert and audit like any other: every record converted, no failure.
/// The BOM used to get each file refused as
/// `read:first-line-not-json-object` and its first record counted
/// malformed, since `str::trim` does not strip U+FEFF.
#[test]
fn files_with_a_leading_utf8_bom_convert_and_audit_without_failures() {
    const BOM: &str = "\u{feff}";
    let mut log = FailureLog::new("session_file_audit", "leading_bom");
    let mut fixture = Fixture::new();
    let claude = fixture.add_claude(
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-0000000000b1.jsonl",
        "/work/proj",
        &[],
    );
    let content = std::fs::read_to_string(&claude).expect("read the Claude Code fixture");
    std::fs::write(&claude, format!("{BOM}{content}")).expect("prefix a BOM");
    *fixture.bytes.entry("claude-code").or_default() += BOM.len() as u64;
    let id = "0b0e2f8e-2222-4222-8222-0000000000b2";
    fixture.write(
        "codex",
        &format!(".codex/sessions/2026/10/01/rollout-2026-10-01T00-00-00-{id}.jsonl"),
        &format!(
            "{BOM}{}",
            jsonl(&[
                json!({"timestamp": "2026-10-01T00:00:00Z", "type": "session_meta",
                       "payload": {"id": id, "cwd": "/work/proj",
                                   "originator": "codex_cli_rs", "cli_version": CODEX_VERSION,
                                   "timestamp": "2026-10-01T00:00:00Z"}}),
                json!({"timestamp": "2026-10-01T00:00:01Z", "type": "response_item",
                       "payload": {"type": "message", "role": "user",
                                   "content": [{"type": "input_text", "text": format!("hi {SECRET}")}]}}),
                json!({"timestamp": "2026-10-01T00:00:02Z", "type": "response_item",
                       "payload": {"type": "message", "role": "assistant",
                                   "content": [{"type": "output_text", "text": format!("done {SECRET}")}]}}),
            ])
        ),
    );
    fixture.settle();

    let (output, report) =
        fixture.audit_json_with(&mut log, &["--agents", "claude-code,codex"], None);
    assert_no_content(&output, "audit --json of BOM-prefixed files", &fixture.root);
    assert_eq!(report["failures"], 0, "{report:#}");
    assert_eq!(report["classes"], json!([]), "{report:#}");
    for (agent, lines) in [("claude-code", 4), ("codex", 3)] {
        assert_eq!(fixture.lines[agent], lines, "{agent} fixture lines");
        let counts = agent_counts(&report, agent);
        assert_eq!(counts["sessions"], 1, "{agent}: {report:#}");
        assert_eq!(counts["bytes"], fixture.bytes[agent], "{agent}: {report:#}");
        assert_eq!(counts["records"], lines, "{agent}: {report:#}");
        assert_eq!(counts["converted_records"], lines, "{agent}: {report:#}");
        for key in [
            "parse_failures",
            "record_parse_failures",
            "unknown_records",
            "no_event_records",
            "sessions_with_unaccounted_records",
            "ahr_count_mismatches",
            "conversion_failures",
            "provenance_failures",
            "sessions_without_timestamps",
        ] {
            assert_eq!(counts[key], 0, "{agent} {key}: {report:#}");
        }
    }
}

/// FSA2m, the m1-mini audit of 2026-11-16, through the real audit
/// (synthetic records in the structural shapes that audit found; no real
/// content):
///
/// - Grok 1.0.77 writes `chat_history.jsonl` with its `system` record when a
///   session starts, and a synthetic `system_reminder` user record right
///   after it, before any prompt: such a transcript is an `empty` session,
///   not the conversion failure `other` (125 sessions). The user's
///   environment block (`<user_info>`) and the synthetic records are
///   `ignored`, not prompts.
/// - A Muse 1.4.8/1.4.14 session that only ran the `/usage` slash command
///   (`command.invoked`) beside a resource-pressure sample is `empty`, not
///   the conversion failure `other` (103 sessions); an encrypted-only
///   `reasoning_committed` is `ignored`.
/// - Claude Code `custom-title`, `tools-used`, `session_cron_carry` and
///   `bash_output_audience_note` records are `ignored` under their reasons.
/// - An AntiGravity `BROWSER_SUBAGENT` step answers its `browser_subagent`
///   call: converted, no `unknown` record and no orphan.
/// - A conversion refused for want of a conversation event is classed by
///   structure (`convert:no-conversation-events:…`), never `other`.
///
/// Before the fixes the report had 2 conversion failures of signature
/// `other`, 6 `unknown` classes, and no empty session.
#[test]
fn fsa2m_m1_mini_sessions_without_a_turn_are_empty_and_records_are_decided() {
    let mut log = FailureLog::new("session_file_audit", "fsa2m_m1_mini");
    let mut fixture = Fixture::new();
    let grok = |id: &str| {
        format!(".grok/sessions/%2Fwork%2Fproj/0b0e2f8e-5555-4555-8555-{id}/chat_history.jsonl")
    };
    let grok_user = |text: String, synthetic: Option<&str>| {
        let mut record = json!({"type": "user", "content": [{"type": "text", "text": text}]});
        if let Some(reason) = synthetic {
            record["synthetic_reason"] = json!(reason);
        }
        record
    };
    let system = json!({"type": "system", "content": format!("system prompt {SECRET}")});
    let reminder = grok_user(
        format!("<system-reminder>\nskills {SECRET}\n</system-reminder>"),
        Some("system_reminder"),
    );
    fixture.write(
        "grok",
        &grok("0000000000f1"),
        &jsonl(std::slice::from_ref(&system)),
    );
    fixture.write(
        "grok",
        &grok("0000000000f2"),
        &jsonl(&[system.clone(), reminder.clone()]),
    );
    fixture.write(
        "grok",
        &grok("0000000000f3"),
        &jsonl(&[
            system.clone(),
            reminder,
            grok_user(format!("<user_info>\nOS: {SECRET}\n</user_info>"), None),
            grok_user(format!("<user_query>\nlist {SECRET}\n</user_query>"), None),
            json!({"type": "assistant", "content": format!("listed {SECRET}"), "model_id": "grok-build"}),
            grok_user(
                format!("<system-reminder>task done {SECRET}</system-reminder>"),
                Some("task_completed"),
            ),
        ]),
    );
    // Only a record type the Grok reader does not know: refused, and
    // classed by structure.
    fixture.write(
        "grok",
        &grok("0000000000f4"),
        &jsonl(&[json!({"type": "a_future_record", "note": SECRET})]),
    );

    let muse_record = |session: &str, sequence: u64, payload_type: &str, payload: Value| {
        json!({"schema_version": 1, "id": format!("01a00000-0000-7000-8000-{sequence:012}"),
               "stream": {"kind": "session", "id": session}, "sequence": sequence,
               "recorded_at": 1_793_117_048_208_043_u64 + sequence, "record_type": "event",
               "durability": "durable", "causation_id": null, "payload_type": payload_type,
               "payload_schema_version": 1, "payload": payload})
    };
    let muse_header = |session: &str, version: &str| {
        muse_record(
            session,
            1,
            "runtime.session.metadata",
            json!({"kind": "metadata", "record": {"workspace_root": "/work/proj",
                   "build": {"semver": version}}}),
        )
    };
    let usage = "01a00000-0000-7000-8000-0000000000f5";
    fixture.write(
        "muse",
        &format!(".local/share/muse/sessions/2026/11/16/{usage}/session.jsonl"),
        &jsonl(&[
            muse_header(usage, "1.4.14"),
            muse_record(
                usage,
                2,
                "command.invoked",
                json!({"kind": "command_invoked",
                "record": {"schema_version": 1, "session_id": usage, "command": "/usage"}}),
            ),
            muse_record(
                usage,
                3,
                "session.resource_pressure.observed",
                json!({
                "kind": "resource_pressure", "record": {"schema_version": 1, "session_id": usage,
                "level": "warn", "load_avg_1m_hundredths": 900, "rss_tree_bytes": 1000}}),
            ),
        ]),
    );
    let turn = "01a00000-0000-7000-8000-0000000000f6";
    let run = |sequence: u64, event: Value| {
        muse_record(
            turn,
            sequence,
            "runtime.session",
            json!({"kind": "run", "run_id": "r", "event": event}),
        )
    };
    fixture.write(
        "muse",
        &format!(".local/share/muse/sessions/2026/11/16/{turn}/session.jsonl"),
        &jsonl(&[
            muse_header(turn, "1.4.14"),
            run(
                2,
                json!({"kind": "started", "prompt": format!("hello {SECRET}")}),
            ),
            run(
                3,
                json!({"kind": "reasoning_committed", "text": "", "encrypted_content": SECRET}),
            ),
            run(
                4,
                json!({"kind": "assistant_message_committed", "text": format!("hi {SECRET}")}),
            ),
        ]),
    );

    let attachment = |kind: &str, body: Value| {
        let mut attachment = json!({"type": kind});
        if let (Some(target), Some(extra)) = (attachment.as_object_mut(), body.as_object()) {
            target.extend(extra.clone());
        }
        json!({"type": "attachment", "attachment": attachment, "uuid": format!("a-{kind}"),
               "parentUuid": "c4", "timestamp": "2026-10-01T00:00:05.000Z"})
        .to_string()
    };
    fixture.add_claude(
        ".claude/projects/-work-proj/0b0e2f8e-1111-4111-8111-0000000000f7.jsonl",
        "/work/proj",
        &[
            json!({"type": "custom-title", "customTitle": SECRET, "sessionId": "s"}).to_string(),
            json!({"type": "tools-used", "tools": ["Bash"], "sessionId": "s"}).to_string(),
            attachment("bash_output_audience_note", json!({"toolUseID": "toolu_1"})),
            attachment(
                "session_cron_carry",
                json!({"tasks": [{"id": "t", "cron": "0 9 * * *", "prompt": SECRET,
                                  "createdAt": 1, "recurring": true}]}),
            ),
        ],
    );

    fixture.write(
        "anti-gravity",
        ".gemini/antigravity/brain/0b0e2f8e-7777-4777-8777-0000000000f8/.system_generated/logs/transcript_full.jsonl",
        &jsonl(&[
            json!({"type": "USER_INPUT", "step_index": 0, "source": "USER_EXPLICIT", "status": "DONE",
                   "created_at": "2026-11-01T00:00:00Z", "content": format!("<USER_REQUEST>{SECRET}</USER_REQUEST>")}),
            json!({"type": "PLANNER_RESPONSE", "step_index": 1, "source": "MODEL", "status": "DONE",
                   "created_at": "2026-11-01T00:00:01Z",
                   "tool_calls": [{"name": "browser_subagent", "args": {"Task": SECRET}}]}),
            json!({"type": "BROWSER_SUBAGENT", "step_index": 2, "source": "MODEL", "status": "DONE",
                   "created_at": "2026-11-01T00:00:05Z", "content": format!("report {SECRET}")}),
        ]),
    );
    fixture.settle();

    let (output, report) = fixture.audit_json(&mut log, None);
    assert_no_content(
        &output,
        "audit --json of the m1-mini classes",
        &fixture.root,
    );

    let grok = agent_counts(&report, "grok");
    assert_eq!(grok["sessions"], 4, "{report:#}");
    assert_eq!(grok["empty_sessions"], 2, "{report:#}");
    assert_eq!(grok["conversion_failures"], 1, "{report:#}");
    assert_eq!(grok["unknown_records"], 1, "{report:#}");
    // The prompt and the reply.
    assert_eq!(grok["converted_records"], 2, "{report:#}");
    // Three `system`, two reminders, the environment block, the task notice.
    assert_eq!(grok["ignored_records"], 7, "{report:#}");
    let muse = agent_counts(&report, "muse");
    assert_eq!(muse["sessions"], 2, "{report:#}");
    assert_eq!(muse["empty_sessions"], 1, "{report:#}");
    assert_eq!(muse["conversion_failures"], 0, "{report:#}");
    assert_eq!(muse["unknown_records"], 0, "{report:#}");
    let claude = agent_counts(&report, "claude-code");
    assert_eq!(claude["unknown_records"], 0, "{report:#}");
    assert_eq!(claude["ignored_records"], 4, "{report:#}");
    let agy = agent_counts(&report, "anti-gravity");
    assert_eq!(agy["unknown_records"], 0, "{report:#}");
    assert_eq!(agy["orphan_tool_results"], 0, "{report:#}");
    assert_eq!(agy["converted_records"], 3, "{report:#}");
    // The one failure: the unknown-only Grok file, classed by structure.
    assert_eq!(report["failures"], 1, "{report:#}");

    let classes: std::collections::BTreeSet<(String, String, String)> = report["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .map(|class| {
            (
                class["agent"].as_str().unwrap_or_default().to_string(),
                class["kind"].as_str().unwrap_or_default().to_string(),
                // Where a record sits (`position=after-last-read` for a
                // file's last records) is not what this test is about.
                class["signature"]
                    .as_str()
                    .unwrap_or_default()
                    .replace(" position=after-last-read", ""),
            )
        })
        .collect();
    let class = |agent: &str, kind: &str, signature: &str| {
        (agent.to_string(), kind.to_string(), signature.to_string())
    };
    for expected in [
        class(
            "grok",
            "conversion-failure",
            "convert:no-conversation-events:unrecognized-records",
        ),
        class("grok", "unknown", "type=a_future_record"),
        class("grok", "ignored", "type=system reason=instructions"),
        // The two reminders, the task notice and the environment block.
        class(
            "grok",
            "ignored",
            "content[].type=text type=user reason=injected-context",
        ),
        class(
            "muse",
            "ignored",
            "payload.kind=command_invoked stream.kind=session reason=ui-notice",
        ),
        class(
            "muse",
            "ignored",
            "payload.kind=resource_pressure stream.kind=session reason=telemetry",
        ),
        class(
            "muse",
            "ignored",
            "payload.event.kind=reasoning_committed payload.kind=run stream.kind=session reason=unreadable-reasoning",
        ),
        class(
            "claude-code",
            "ignored",
            "type=custom-title reason=session-metadata",
        ),
        class(
            "claude-code",
            "ignored",
            "type=tools-used reason=session-metadata",
        ),
        class(
            "claude-code",
            "ignored",
            "attachment.type=bash_output_audience_note type=attachment reason=injected-context",
        ),
        class(
            "claude-code",
            "ignored",
            "attachment.type=session_cron_carry type=attachment reason=runtime-state",
        ),
    ] {
        assert!(
            classes.contains(&expected),
            "{expected:?} missing: {report:#}"
        );
    }
    assert!(
        !classes
            .iter()
            .any(|(_, kind, signature)| kind == "conversion-failure" && signature == "other"),
        "{report:#}"
    );
}
