// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hostile streams through every session watcher (#680/#681).
//!
//! A session watcher reads files the agent writes, outside the agent's
//! sandbox. Each watcher here reads, through the one-shot read that
//! `ah session-file` and the archive import use
//! ([`read_complete_session_file`], the watcher's own read loop):
//!
//! - the control: a few of its own valid records;
//! - the hostile stream: the same records with, after the first, a record
//!   that grows to a gibibyte with no newline in it (a sparse file's hole: the
//!   test streams it through the watcher and never allocates it), then
//!   malformed lines (not JSON, truncated JSON, invalid UTF-8, NULs, a long
//!   line of garbage under the per-line limit);
//!
//! and must convert the valid records of both alike, while the process's
//! peak resident memory stays far below the gibibyte. A watch that starts at
//! the end of a huge file (Gemini CLI, Goose, Copilot), a legacy Gemini CLI
//! session document of a gibibyte, and Goose's legacy-session check on a
//! gibibyte file are bounded the same way.
//!
//! Each case runs in a child process (this test binary, re-run on the
//! ignored [`hostile_stream_child`]), so that the peak it measures is the
//! case's own: the parent test only spawns it and waits.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use tempfile::TempDir;

use super::{
    AntiGravitySessionWatcher, ClaudeCodeSessionWatcher, CodexSessionWatcher,
    CopilotSessionWatcher, CursorSessionWatcher, GeminiSessionWatcher, GooseSessionWatcher,
    GrokSessionWatcher, MinimaxCodeSessionWatcher, MuseSessionWatcher, QwenSessionWatcher,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, read_complete_session_file,
};

const GIB: u64 = 1 << 30;

/// The most resident memory a case's process may reach, all told: the
/// capped framing keeps at most 32 MiB of a line, on top of the test binary,
/// the runtime and the reads. The uncapped framing kept the whole gibibyte
/// line, and then a copy of it.
const PEAK_RESIDENT_LIMIT_BYTES: u64 = 512 << 20;

/// Names the case a child process runs.
const CASE_ENV: &str = "AH_HOSTILE_STREAM_CASE";

/// Long enough that only a hang trips it: a case streams a gibibyte or two
/// through an unoptimised watcher.
const CHILD_DEADLINE: Duration = Duration::from_secs(900);

/// How long one read or wait of a case may take before the case fails.
const READ_GUARD: Duration = Duration::from_secs(600);

// --- The child process -------------------------------------------------------

/// Write a line to the case's log: the child's standard output, which the
/// parent sends to the log (`println!` is not used in this workspace,
/// `specs/Logging-Guidelines.md`).
macro_rules! note {
    ($($arg:tt)*) => {{
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, $($arg)*);
    }};
}

/// A log file of its own for one case, under the crate's `target/test-logs`;
/// the child writes its output there, and the parent names the log, with its
/// size, on failure.
fn test_log(case: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/session-watchers-hostile-streams");
    std::fs::create_dir_all(&directory).expect("create the test log directory");
    let path = directory.join(format!(
        "{case}-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&path, format!("hostile stream case {case}\n")).expect("create the test log");
    path
}

/// `log` and its size, for an assertion message.
fn hint(log: &Path) -> String {
    let size = std::fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", log.display())
}

/// The libtest name of [`hostile_stream_child`]: its module path without the
/// crate's name.
fn child_test_name() -> String {
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    format!("{module}::hostile_stream_child")
}

/// Run `case` in a child process and fail unless it passes there.
fn run_in_child(case: &str) {
    let log = test_log(case);
    let output = OpenOptions::new().append(true).open(&log).expect("open the test log");
    let mut child = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            child_test_name().as_str(),
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CASE_ENV, case)
        .stdin(Stdio::null())
        .stdout(output.try_clone().expect("clone the log handle"))
        .stderr(output)
        .spawn()
        .expect("spawn the case's process");
    let deadline = Instant::now() + CHILD_DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the case's process") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "case {case} did not finish in {CHILD_DEADLINE:?}; {}",
                hint(&log)
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        status.success(),
        "case {case} failed ({status}); {}",
        hint(&log)
    );
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        log_text.contains(&format!("case {case} passed")),
        "case {case} did not run in its process; {}",
        hint(&log)
    );
}

/// The peak resident memory of this process so far, in bytes.
fn peak_resident_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` fills the `rusage` it is handed a pointer to, and
    // `RUSAGE_SELF` is a valid `who`.
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    assert_eq!(status, 0, "getrusage: {}", std::io::Error::last_os_error());
    // SAFETY: `getrusage` succeeded, so it initialised `usage`.
    let usage = unsafe { usage.assume_init() };
    let max_rss = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    // Linux reports kibibytes, macOS bytes (getrusage(2) on each).
    if cfg!(target_os = "macos") {
        max_rss
    } else {
        max_rss * 1024
    }
}

/// Fail the case as soon as the process has taken more memory than a case
/// may: a wait that would otherwise last until a guard trips ends here.
fn assert_memory_bounded(stage: &str) {
    let peak = peak_resident_bytes();
    assert!(
        peak <= PEAK_RESIDENT_LIMIT_BYTES,
        "{stage}: peak resident memory {peak} bytes, more than {PEAK_RESIDENT_LIMIT_BYTES}"
    );
}

/// The next event of `rx`, checking the process's memory while it waits.
async fn next_event(
    rx: &mut tokio::sync::mpsc::Receiver<SessionFileEvent>,
    stage: &str,
) -> SessionFileEvent {
    loop {
        tokio::select! {
            event = rx.recv() => return event.unwrap_or_else(|| panic!("{stage}: the watch ended")),
            () = tokio::time::sleep(Duration::from_millis(20)) => assert_memory_bounded(stage),
        }
    }
}

/// One case, in the process the parent spawned: it runs only there.
#[tokio::test]
#[ignore = "the hostile-stream tests run it in a process of its own"]
#[serial_test::parallel(env)]
async fn hostile_stream_child() {
    let Ok(case) = std::env::var(CASE_ENV) else {
        return;
    };
    let before = peak_resident_bytes();
    run_case(&case).await;
    let peak = peak_resident_bytes();
    note!("case {case}: peak resident memory {peak} bytes ({before} before the case)");
    assert!(
        peak <= PEAK_RESIDENT_LIMIT_BYTES,
        "case {case}: peak resident memory {peak} bytes, more than {PEAK_RESIDENT_LIMIT_BYTES}"
    );
    note!("case {case} passed");
}

async fn run_case(case: &str) {
    match case {
        "gemini_start_from_end" => {
            start_from_end_case(
                gemini_fixture(),
                |path| Box::new(GeminiSessionWatcher::new(path)),
                gemini_appended_record(),
            )
            .await;
        }
        "goose_start_from_end" => {
            start_from_end_case(
                goose_fixture(),
                |path| Box::new(GooseSessionWatcher::new(path)),
                goose_appended_record(),
            )
            .await;
        }
        "copilot_start_from_end" => {
            start_from_end_case(
                copilot_fixture(),
                |path| Box::new(CopilotSessionWatcher::new(path)),
                copilot_appended_record(),
            )
            .await;
        }
        "gemini_legacy_document" => gemini_legacy_document_case().await,
        "goose_legacy_check" => goose_legacy_check_case(),
        watcher => complete_read_case(fixture(watcher)).await,
    }
}

// --- Streams -----------------------------------------------------------------

/// A watcher's session: where its file lies, its records, and the watcher.
struct Fixture {
    /// The file's path under the case's directory: some watchers read their
    /// layout (a Codex rollout's name, Copilot's `session-state`).
    relative_path: &'static str,
    /// The records, one line each.
    records: Vec<String>,
    /// How many of `records` the hostile lines follow (at least the first,
    /// a header some formats need first).
    head: usize,
    /// The watcher of a file at a path.
    watcher: fn(PathBuf) -> Box<dyn SessionFileWatcher>,
}

/// Lines that are no record: they are passed over, each on its own, and the
/// next record frames as it would without them.
fn malformed_lines() -> Vec<Vec<u8>> {
    vec![
        b"not json at all".to_vec(),
        b"{\"truncated\": ".to_vec(),
        b"{\"unterminated\": \"string}".to_vec(),
        vec![0xff, 0xfe, 0xfd, b'{', b'}', 0x80],
        vec![0; 64],
        b"\r".to_vec(),
        // A long line of garbage, under the per-line limit: framed whole.
        vec![b'x'; 3 << 20],
    ]
}

/// Write the hostile stream of `fixture` to `path`: its first `head`
/// records, a record that grows to a gibibyte with no newline (a sparse
/// file's hole, never allocated), the malformed lines, and the rest of the
/// records. Returns the file's length.
fn write_hostile_stream(path: &Path, fixture: &Fixture) -> u64 {
    create_parent(path);
    let mut file = std::fs::File::create(path).expect("create the session file");
    for record in &fixture.records[..fixture.head] {
        writeln!(file, "{record}").expect("write a record");
    }
    write_gibibyte_line(&mut file);
    for line in malformed_lines() {
        file.write_all(&line).expect("write a malformed line");
        file.write_all(b"\n").expect("write a malformed line");
    }
    for record in &fixture.records[fixture.head..] {
        writeln!(file, "{record}").expect("write a record");
    }
    file.sync_all().expect("sync the session file");
    file.metadata().expect("metadata").len()
}

/// Append to `file` a line of more than a gibibyte: the start of a record,
/// a gibibyte hole (NULs, never written), and its newline.
fn write_gibibyte_line(file: &mut std::fs::File) {
    use std::io::{Seek as _, SeekFrom};
    file.write_all(b"{\"type\":\"user\",\"message\":\"")
        .expect("write the start of the hostile line");
    let end = file.stream_position().expect("position");
    file.set_len(end + GIB).expect("a sparse gibibyte");
    file.seek(SeekFrom::End(0)).expect("seek past the hole");
    file.write_all(b"\"}\n").expect("end the hostile line");
}

fn write_records(path: &Path, records: &[String]) -> u64 {
    create_parent(path);
    let mut text = String::new();
    for record in records {
        text.push_str(record);
        text.push('\n');
    }
    std::fs::write(path, &text).expect("write the session file");
    text.len() as u64
}

fn create_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the session directory");
    }
}

/// What the AHR timeline is built from, in stream order, without what may
/// differ between two files of the same records (event ids, offsets).
fn conversation(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::UserMessage { content } => Some(format!("user:{content}")),
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } if !content.is_empty() => Some(format!("assistant({is_thinking}):{content}")),
            SessionEntryType::ToolUse { tool_name, .. } => Some(format!("tool:{tool_name}")),
            SessionEntryType::ToolResult {
                content, is_error, ..
            } => Some(format!("result({is_error}):{content}")),
            SessionEntryType::SessionHeader { session_id, .. } => {
                Some(format!("header:{session_id}"))
            }
            _ => None,
        })
        .collect()
}

async fn read_all(mut watcher: Box<dyn SessionFileWatcher>) -> Vec<SessionFileEvent> {
    tokio::time::timeout(READ_GUARD, read_complete_session_file(watcher.as_mut()))
        .await
        .expect("a one-shot read must return")
        .expect("the read succeeds")
}

/// The watcher converts the valid records of the hostile stream as it does
/// those of the control, with bounded memory (checked by the child).
async fn complete_read_case(fixture: Fixture) {
    let control_dir = TempDir::new().expect("temp dir");
    let control_path = control_dir.path().join(fixture.relative_path);
    write_records(&control_path, &fixture.records);
    let control = conversation(&read_all((fixture.watcher)(control_path)).await);
    note!("control: {control:?}");
    assert!(
        !control.is_empty(),
        "the control converts to a conversation"
    );

    let hostile_dir = TempDir::new().expect("temp dir");
    let hostile_path = hostile_dir.path().join(fixture.relative_path);
    let len = write_hostile_stream(&hostile_path, &fixture);
    note!("hostile stream: {len} bytes");
    let watcher = (fixture.watcher)(hostile_path);
    let failures = watcher
        .entry_parse_failures()
        .expect("every JSONL watcher counts the entries it rejects");
    let started = Instant::now();
    let hostile = conversation(&read_all(watcher).await);
    note!("hostile: {hostile:?} in {:?}", started.elapsed());
    assert_eq!(
        hostile, control,
        "the records around the hostile lines convert as without them"
    );
    // The gibibyte line follows the head records, one line each. Skipping
    // it is no silent loss: it is a failed entry at its offset, which
    // `ah session-file audit` reports.
    let hostile_line_offset: u64 = fixture.records[..fixture.head]
        .iter()
        .map(|record| record.len() as u64 + 1)
        .sum();
    let rejected = failures.offsets();
    note!("failed entries: {} at {rejected:?}", failures.count());
    assert!(
        rejected.contains(&hostile_line_offset),
        "the skipped line at {hostile_line_offset} is counted as a failed entry; \
         counted {rejected:?}"
    );
}

/// A watch that starts at the end of a huge file learns its prefix within
/// the per-session budget, and reports what is appended after it.
async fn start_from_end_case(
    fixture: Fixture,
    watcher: fn(PathBuf) -> Box<dyn SessionFileWatcher>,
    appended: (String, String),
) {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join(fixture.relative_path);
    let len = write_hostile_stream(&path, &fixture);
    note!("hostile prefix: {len} bytes");
    let mut watcher = watcher(path.clone());
    let mut rx = watcher.start(true).await.expect("start at the end");
    tokio::time::timeout(READ_GUARD, async {
        while watcher.current_offset() < len {
            assert_memory_bounded("starting at the end");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the watch reaches the end of the prefix");

    let (record, expected) = appended;
    let mut file = OpenOptions::new().append(true).open(&path).expect("open to append");
    writeln!(file, "{record}").expect("append a record");
    file.sync_all().expect("sync");
    drop(file);

    let mut seen = Vec::new();
    tokio::time::timeout(READ_GUARD, async {
        while !seen.contains(&expected) {
            let event = next_event(&mut rx, "after the prefix").await;
            seen.extend(conversation(std::slice::from_ref(&event)));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the appended record is reported; seen {seen:?}"));
    note!("after the prefix: {seen:?}");
    assert_eq!(seen, vec![expected], "only what was appended is reported");
    watcher.stop().await.expect("stop");
}

/// A legacy Gemini CLI `session-*.json` document of a gibibyte is not read:
/// a one-shot read of it ends without its events, and a live watch of it
/// reads the document it is replaced with.
async fn gemini_legacy_document_case() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("chats/session-2026-10-01T10-00-hostile.json");
    create_parent(&path);
    let file = std::fs::File::create(&path).expect("create the document");
    file.set_len(GIB).expect("a sparse gibibyte document");
    drop(file);

    let mut watcher = GeminiSessionWatcher::new(path.clone());
    let read = tokio::time::timeout(READ_GUARD, read_complete_session_file(&mut watcher))
        .await
        .expect("a one-shot read of a huge document must return");
    let events = read.map(|events| conversation(&events)).unwrap_or_default();
    note!("one-shot read of the gibibyte document: {events:?}");
    assert!(events.is_empty(), "nothing is read from it");
    let failures = watcher.entry_parse_failures().expect("Gemini counts failures");
    assert_eq!(
        (failures.count(), failures.offsets()),
        (1, vec![0]),
        "the document it does not read is one failed entry"
    );

    let mut watcher = GeminiSessionWatcher::new(path.clone());
    let mut rx = watcher.start(false).await.expect("start");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let replacement = path.with_extension("json.tmp");
    std::fs::write(&replacement, gemini_legacy_document().to_string()).expect("write");
    std::fs::rename(&replacement, &path).expect("replace the document");
    let mut seen = Vec::new();
    tokio::time::timeout(READ_GUARD, async {
        while !seen.iter().any(|entry: &String| entry.starts_with("assistant")) {
            let event = next_event(&mut rx, "after the replacement").await;
            seen.extend(conversation(std::slice::from_ref(&event)));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the replacement document is read; seen {seen:?}"));
    note!("after the replacement: {seen:?}");
    seen.retain(|entry| !entry.starts_with("header:"));
    assert_eq!(
        seen,
        vec![
            "user:hello".to_string(),
            "assistant(false):hi there".to_string()
        ]
    );
    watcher.stop().await.expect("stop");
}

/// Goose's check whether its SQLite store holds a legacy JSONL session does
/// not read a gibibyte file into memory: such a file is a session of its own.
fn goose_legacy_check_case() {
    let dir = TempDir::new().expect("temp dir");
    let legacy = dir.path().join("20261001_1.jsonl");
    let file = std::fs::File::create(&legacy).expect("create the legacy session");
    file.set_len(GIB).expect("a sparse gibibyte");
    drop(file);
    std::fs::write(dir.path().join("sessions.db"), b"").expect("a store beside it");
    let held =
        GooseSessionWatcher::sqlite_store_holds_legacy_session(&legacy).expect("the check answers");
    assert!(
        !held,
        "a file the check cannot read whole is a session of its own"
    );

    // Within the budget, a line over the per-line limit (a sparse 40 MiB
    // one) is passed over, and the file is a session of its own too.
    let file = std::fs::File::create(&legacy).expect("create the legacy session");
    file.set_len(40 << 20).expect("a sparse line of 40 MiB");
    drop(file);
    let held =
        GooseSessionWatcher::sqlite_store_holds_legacy_session(&legacy).expect("the check answers");
    assert!(
        !held,
        "a file with an over-long line is a session of its own"
    );
}

// --- Each watcher's records --------------------------------------------------

fn lines(records: &[serde_json::Value]) -> Vec<String> {
    records.iter().map(serde_json::Value::to_string).collect()
}

fn fixture(watcher: &str) -> Fixture {
    match watcher {
        "claude_code" => claude_code_fixture(),
        "codex" => codex_fixture(),
        "copilot" => copilot_fixture(),
        "cursor" => cursor_fixture(),
        "gemini" => gemini_fixture(),
        "goose" => goose_fixture(),
        "grok" => grok_fixture(),
        "agy" => agy_fixture(),
        "minimax_code" => minimax_code_fixture(),
        "muse" => muse_fixture(),
        "qwen" => qwen_fixture(),
        other => panic!("no hostile-stream case {other}"),
    }
}

fn claude_code_fixture() -> Fixture {
    let session = "00000000-0000-4000-8000-0000000000a1";
    let common = json!({"isSidechain": false, "userType": "external", "cwd": "/work/project",
                        "sessionId": session, "version": "2.1.280"});
    let record = |extra: serde_json::Value| {
        let mut record = common.clone();
        for (key, value) in extra.as_object().expect("an object") {
            record[key] = value.clone();
        }
        record
    };
    Fixture {
        relative_path: "projects/-work-project/00000000-0000-4000-8000-0000000000a1.jsonl",
        records: lines(&[
            record(json!({"parentUuid": null, "type": "user", "uuid": "u1",
                          "timestamp": "2026-10-01T10:00:00.000Z",
                          "message": {"role": "user", "content": "hello"}})),
            record(
                json!({"parentUuid": "u1", "type": "assistant", "uuid": "a1",
                          "timestamp": "2026-10-01T10:00:01.000Z",
                          "message": {"role": "assistant", "type": "message", "id": "msg_1",
                                      "content": [{"type": "text", "text": "hi there"}]}}),
            ),
            record(json!({"parentUuid": "a1", "type": "user", "uuid": "u2",
                          "timestamp": "2026-10-01T10:00:02.000Z",
                          "message": {"role": "user", "content": "thanks"}})),
        ]),
        head: 1,
        watcher: |path| Box::new(ClaudeCodeSessionWatcher::new(path)),
    }
}

fn codex_fixture() -> Fixture {
    let time = "2026-10-01T10:00:00.000Z";
    Fixture {
        relative_path: "sessions/2026/10/01/rollout-2026-10-01T10-00-00-00000000-0000-4000-8000-0000000000c1.jsonl",
        records: lines(&[
            json!({"timestamp": time, "type": "session_meta",
                   "payload": {"id": "00000000-0000-4000-8000-0000000000c1", "timestamp": time,
                               "cwd": "/work/project", "originator": "codex_cli_rs",
                               "cli_version": "0.0.0", "source": "unknown",
                               "model_provider": "openai"}}),
            json!({"timestamp": time, "type": "response_item",
                   "payload": {"type": "message", "role": "user",
                               "content": [{"type": "input_text", "text": "hello"}]}}),
            json!({"timestamp": time, "type": "response_item",
                   "payload": {"type": "function_call", "name": "exec_command",
                               "arguments": json!({"cmd": "ls"}).to_string(),
                               "call_id": "call_1"}}),
            json!({"timestamp": time, "type": "response_item",
                   "payload": {"type": "function_call_output", "call_id": "call_1",
                               "output": "file.txt"}}),
            json!({"timestamp": time, "type": "response_item",
                   "payload": {"type": "message", "role": "assistant",
                               "content": [{"type": "output_text", "text": "hi there"}]}}),
        ]),
        head: 1,
        watcher: |path| Box::new(CodexSessionWatcher::new(path)),
    }
}

fn copilot_fixture() -> Fixture {
    let event = |kind: &str, data: serde_json::Value, id: u32| {
        json!({"type": kind, "data": data,
               "id": format!("10000000-0000-4000-8000-{id:012}"),
               "timestamp": "2026-08-16T10:11:12.345Z", "parentId": null})
    };
    Fixture {
        relative_path: "session-state/b249515d-4787-4042-8f34-d1a848fb4f03/events.jsonl",
        records: lines(&[
            event(
                "session.start",
                json!({"sessionId": "b249515d-4787-4042-8f34-d1a848fb4f03", "version": 1,
                       "producer": "copilot-agent", "copilotVersion": "1.0.40",
                       "startTime": "2026-08-16T10:11:12.300Z",
                       "context": {"cwd": "/isolated/worktree"}}),
                1,
            ),
            event("user.message", json!({"content": "Create a compass"}), 2),
            event(
                "assistant.message",
                json!({"messageId": "m1", "content": "Done."}),
                4,
            ),
        ]),
        head: 1,
        watcher: |path| Box::new(CopilotSessionWatcher::new(path)),
    }
}

fn copilot_appended_record() -> (String, String) {
    (
        json!({"type": "user.message", "data": {"content": "after the prefix"},
               "id": "10000000-0000-4000-8000-000000000009",
               "timestamp": "2026-08-16T10:11:13.345Z", "parentId": null})
        .to_string(),
        "user:after the prefix".to_string(),
    )
}

fn cursor_fixture() -> Fixture {
    Fixture {
        relative_path: "agent-transcripts/00000000-0000-4000-8000-0000000000e1.jsonl",
        records: lines(&[
            json!({"role": "user", "message": {"content": [
                {"type": "text", "text": "<user_query>\nfix it\n</user_query>"}]}}),
            json!({"role": "assistant", "message": {"content": [
                {"type": "text", "text": "Looking."},
                {"type": "tool_use", "name": "Shell",
                 "input": {"command": "ls", "working_directory": "/work/cursor/project"}}]}}),
        ]),
        head: 1,
        watcher: |path| Box::new(CursorSessionWatcher::new(path)),
    }
}

fn gemini_fixture() -> Fixture {
    Fixture {
        relative_path: "tmp/deadbeef/chats/session-2026-07-18T10-00-hostile.jsonl",
        records: lines(&[
            json!({"sessionId": "sess-abc", "projectHash": "deadbeef",
                   "startTime": "2026-07-18T10:00:00.000Z",
                   "lastUpdated": "2026-07-18T10:01:00.000Z", "kind": "main"}),
            json!({"id": "m1", "type": "user", "content": "Create a utils module",
                   "timestamp": "t"}),
            json!({"id": "m2", "type": "gemini", "content": "On it.",
                   "toolCalls": [{"id": "c1", "name": "run_shell_command",
                                  "args": {"command": "cat project.toml"}, "result": "ok",
                                  "status": "success", "timestamp": "t"}],
                   "timestamp": "t"}),
        ]),
        head: 1,
        watcher: |path| Box::new(GeminiSessionWatcher::new(path)),
    }
}

fn gemini_appended_record() -> (String, String) {
    (
        json!({"id": "m9", "type": "user", "content": "after the prefix", "timestamp": "t"})
            .to_string(),
        "user:after the prefix".to_string(),
    )
}

/// A pre-0.4x Gemini CLI session document (`session-*.json`).
fn gemini_legacy_document() -> serde_json::Value {
    json!({"sessionId": "sess-legacy", "projectHash": "deadbeef",
    "startTime": "2026-07-18T10:00:00.000Z", "lastUpdated": "2026-07-18T10:01:00.000Z",
    "messages": [
        {"id": "m1", "type": "user", "content": "hello", "timestamp": "t"},
        {"id": "m2", "type": "gemini", "content": "hi there", "timestamp": "t"},
    ]})
}

fn goose_fixture() -> Fixture {
    Fixture {
        relative_path: "sessions/20261001_1.jsonl",
        records: lines(&[
            json!({"working_dir": "/workspace", "description": "Test session",
                   "message_count": 0, "total_tokens": 0, "model": "claude-3-5-sonnet",
                   "provider": "anthropic", "session_id": "test-session",
                   "created": 1_705_320_000.0}),
            json!({"role": "user", "created": 1_740_823_000,
                   "content": [{"type": "text", "text": "show the readme"}]}),
            json!({"role": "assistant", "created": 1_740_823_005,
                   "content": [{"type": "text", "text": "Done."}]}),
        ]),
        head: 1,
        watcher: |path| Box::new(GooseSessionWatcher::new(path)),
    }
}

fn goose_appended_record() -> (String, String) {
    (
        json!({"role": "user", "created": 1_740_823_100,
               "content": [{"type": "text", "text": "after the prefix"}]})
        .to_string(),
        "user:after the prefix".to_string(),
    )
}

fn grok_fixture() -> Fixture {
    Fixture {
        relative_path: "sessions/00000000-0000-4000-8000-0000000000f1/chat_history.jsonl",
        records: lines(&[
            json!({"type": "user", "content": [
                {"type": "text", "text": "Document the Grok session file format."}]}),
            json!({"type": "assistant", "content": "I'll start by exploring the workspace.\n"}),
            json!({"type": "tool_result", "tool_call_id": "call-1",
                   "content": "Result of search (total 5 files)\n"}),
        ]),
        head: 1,
        watcher: |path| Box::new(GrokSessionWatcher::new(path)),
    }
}

fn agy_fixture() -> Fixture {
    Fixture {
        relative_path: "brain/transcript.jsonl",
        records: lines(&[
            json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                   "status": "DONE", "created_at": "2026-07-17T11:59:54Z",
                   "content": "<USER_REQUEST>\nhello world\n</USER_REQUEST>"}),
            json!({"step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE",
                   "status": "DONE", "created_at": "2026-07-17T11:59:55Z",
                   "content": "I will look for the file.", "thinking": "Where is it?"}),
        ]),
        head: 1,
        watcher: |path| Box::new(AntiGravitySessionWatcher::new(path)),
    }
}

fn minimax_code_fixture() -> Fixture {
    let assistant = |id: &str, content: serde_json::Value, stop: &str, time: u64| {
        json!({"message_id": id, "turn_id": "turn_1",
               "message": {"role": "assistant", "content": content,
                           "api": "anthropic-messages", "provider": "custom_provider:agent-harbor",
                           "model": "poc-model", "stopReason": stop, "timestamp": time,
                           "responseId": "msg_t"}})
    };
    Fixture {
        relative_path: "sessions/messages.jsonl",
        records: lines(&[
            json!({"message_id": "msg-user-1", "turn_id": "turn_1",
                   "message": {"role": "user",
                               "content": [{"type": "text", "text": "run the marker command"}],
                               "timestamp": 1_795_542_345_843_u64}}),
            assistant(
                "msg-assistant-1",
                json!([{"type": "toolCall", "id": "toolu_poc_1", "name": "bash",
                        "arguments": {"command": "echo poc-tool-output",
                                      "description": "print a marker"}}]),
                "toolUse",
                1_795_542_346_063,
            ),
            assistant(
                "msg-assistant-2",
                json!([{"type": "text", "text": "done after tool"}]),
                "stop",
                1_795_542_347_065,
            ),
        ]),
        head: 1,
        watcher: |path| Box::new(MinimaxCodeSessionWatcher::new(path)),
    }
}

fn muse_fixture() -> Fixture {
    let stream = json!({"kind": "session", "id": "01a17e1a-cd87-76d1-a186-dd70af55880e"});
    let run = |sequence: u64, id: &str, event: serde_json::Value| {
        json!({"schema_version": 1, "id": id, "stream": stream, "sequence": sequence,
               "recorded_at": 1_793_117_048_613_130_u64 + sequence,
               "record_type": "event", "durability": "durable", "causation_id": null,
               "payload_type": "runtime.session", "payload_schema_version": 1,
               "payload": {"kind": "run", "run_id": "01a17e1a-cef9-7262-8418-fe39e0842b90",
                           "event": event,
                           "source_run_record_id": "5488edb3-6d99-46c5-86fe-13af77c606ed",
                           "source_run_record_sequence": 1}})
    };
    Fixture {
        relative_path: "muse/sessions/session.jsonl",
        records: lines(&[
            run(
                18,
                "01a17e1a-cf25-7583-bcf8-f37233abaf9e",
                json!({"kind": "started", "prompt": "Say hello to the invented fixture"}),
            ),
            run(
                46,
                "01a17e1a-cff8-7121-8cb0-8ee496819099",
                json!({"kind": "assistant_message_committed",
                       "message_id": "c900a3e2-8ba1-480a-a64b-960a65262b75",
                       "response_id": "muse-tui-echo",
                       "text": "echo: Say hello to the invented fixture"}),
            ),
        ]),
        head: 1,
        watcher: |path| Box::new(MuseSessionWatcher::new(path)),
    }
}

fn qwen_fixture() -> Fixture {
    Fixture {
        relative_path: "projects/work/chats/session-hostile.jsonl",
        records: lines(&[
            json!({"type": "user", "message": {"role": "user",
                                               "parts": [{"text": "Create a utils module"}]}}),
            json!({"type": "assistant", "message": {"role": "model", "parts": [
                {"text": "On it."},
                {"functionCall": {"id": "c1", "name": "run_shell_command",
                                  "args": {"command": "cat project.toml"}}}]}}),
            json!({"type": "tool_result", "message": {"role": "user", "parts": [
                {"functionResponse": {"id": "c1", "name": "run_shell_command",
                                      "response": {"output": "ok"}}}]}}),
        ]),
        head: 1,
        watcher: |path| Box::new(QwenSessionWatcher::new(path)),
    }
}

// --- The tests ---------------------------------------------------------------

/// Claude Code (`~/.claude/projects/*/<session>.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn claude_code_watcher_survives_a_hostile_stream() {
    run_in_child("claude_code");
}

/// Codex (`~/.codex/sessions/**/rollout-*.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn codex_watcher_survives_a_hostile_stream() {
    run_in_child("codex");
}

/// Copilot CLI (`session-state/<id>/events.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn copilot_watcher_survives_a_hostile_stream() {
    run_in_child("copilot");
}

/// Cursor's agent transcripts.
#[test]
#[serial_test::parallel(env)]
fn cursor_watcher_survives_a_hostile_stream() {
    run_in_child("cursor");
}

/// Gemini CLI (`session-*.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn gemini_watcher_survives_a_hostile_stream() {
    run_in_child("gemini");
}

/// Goose's legacy JSONL sessions.
#[test]
#[serial_test::parallel(env)]
fn goose_watcher_survives_a_hostile_stream() {
    run_in_child("goose");
}

/// Grok (`chat_history.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn grok_watcher_survives_a_hostile_stream() {
    run_in_child("grok");
}

/// AntiGravity (agy) transcripts.
#[test]
#[serial_test::parallel(env)]
fn agy_watcher_survives_a_hostile_stream() {
    run_in_child("agy");
}

/// MiniMax Code (`messages.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn minimax_code_watcher_survives_a_hostile_stream() {
    run_in_child("minimax_code");
}

/// Muse (`session.jsonl`).
#[test]
#[serial_test::parallel(env)]
fn muse_watcher_survives_a_hostile_stream() {
    run_in_child("muse");
}

/// Qwen Code.
#[test]
#[serial_test::parallel(env)]
fn qwen_watcher_survives_a_hostile_stream() {
    run_in_child("qwen");
}

/// A Gemini CLI watch that starts at the end of a file of more than a
/// gibibyte learns only the end of its prefix, and reports what follows.
#[test]
#[serial_test::parallel(env)]
fn gemini_watch_from_the_end_of_a_huge_file_is_bounded() {
    run_in_child("gemini_start_from_end");
}

/// A Goose watch that starts at the end of a file of more than a gibibyte
/// does not read its prefix, and reports what follows.
#[test]
#[serial_test::parallel(env)]
fn goose_watch_from_the_end_of_a_huge_file_is_bounded() {
    run_in_child("goose_start_from_end");
}

/// A Copilot watch that starts at the end of a log of more than a gibibyte
/// learns the event ids of only the end of its prefix, and reports what
/// follows.
#[test]
#[serial_test::parallel(env)]
fn copilot_watch_from_the_end_of_a_huge_log_is_bounded() {
    run_in_child("copilot_start_from_end");
}

/// A legacy Gemini CLI session document of a gibibyte is not read whole.
#[test]
#[serial_test::parallel(env)]
fn gemini_legacy_document_of_a_gibibyte_is_not_read() {
    run_in_child("gemini_legacy_document");
}

/// Goose's legacy-session check does not read a gibibyte file whole.
#[test]
#[serial_test::parallel(env)]
fn goose_legacy_check_of_a_gibibyte_file_is_bounded() {
    run_in_child("goose_legacy_check");
}
