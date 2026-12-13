// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hostile streams through every session watcher (SEC-680/SEC-681).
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
    GrokSessionWatcher, MinimaxCodeSessionWatcher, MuseSessionWatcher, OpenCodeSessionWatcher,
    QwenSessionWatcher, SessionEntryType, SessionFileEvent, SessionFileWatcher,
    read_complete_session_file,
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
///
/// On Linux it is the `VmHWM` of `/proc/self/status`: the high-water mark of
/// the address space this process's `execve` created, so a case child
/// measures only itself. `getrusage`'s `ru_maxrss` would not do there: the
/// kernel folds the old address space's peak into it at `execve`, and the
/// child's old address space was a copy of its parent's. A case spawned by
/// a `cargo test` process whose other tests had grown it past the limit
/// would then fail before it ran. Elsewhere it is `ru_maxrss`.
fn peak_resident_bytes() -> u64 {
    if cfg!(target_os = "linux") {
        return linux_peak_resident_bytes();
    }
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

/// `VmHWM` of `/proc/self/status`, in bytes (proc_pid_status(5)): the peak
/// resident memory of the current address space.
fn linux_peak_resident_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().strip_suffix("kB"))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .expect("VmHWM in /proc/self/status");
    kib * 1024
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
        "gemini_dense_legacy_document" => gemini_dense_legacy_document_case().await,
        "goose_legacy_check" => goose_legacy_check_case(),
        "opencode_store_value" => opencode_store_value_case().await,
        "opencode_json_file" => opencode_json_file_case().await,
        "goose_store_value" => goose_store_value_case().await,
        "zed_store_value" => zed_store_value_case(),
        "agy_store_value" => agy_store_value_case().await,
        "agy_overlay_line" => agy_overlay_line_case(),
        "cursor_store_value" => cursor_store_value_case(),
        "cursor_state_map_entries" => cursor_state_map_entries_case(),
        "agy_protobuf_file" => agy_protobuf_file_case(),
        "copilot_chat_files" => copilot_chat_files_case(),
        "zed_text_thread_file" => zed_text_thread_file_case(),
        "gemini_dense_line" => dense_line_case(gemini_fixture()).await,
        "gemini_fifo_and_symlink" => fifo_and_symlink_case().await,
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

/// A legacy Gemini CLI session document within the length cap but too
/// costly to parse (SEC-681): 30 MB of `0,` in one array, which would parse
/// into 15 million values, about 480 MB. It is not parsed, so nothing is
/// read from it.
async fn gemini_dense_legacy_document_case() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("chats/session-2026-10-01T10-00-dense.json");
    create_parent(&path);
    let document = gemini_legacy_document().to_string();
    let open = document.strip_suffix('}').expect("an object");
    let dense = format!("{open},\"pad\":[{}0]}}", "0,".repeat(15_000_000));
    std::fs::write(&path, &dense).expect("write the dense document");
    drop(dense);

    let mut watcher = GeminiSessionWatcher::new(path.clone());
    let read = tokio::time::timeout(READ_GUARD, read_complete_session_file(&mut watcher))
        .await
        .expect("a one-shot read of a dense document must return");
    assert_memory_bounded("after the one-shot read of the dense document");
    let events = read.map(|events| conversation(&events)).unwrap_or_default();
    note!("one-shot read of the dense document: {events:?}");
    assert!(
        events.is_empty(),
        "the dense document was parsed: {events:?}"
    );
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

/// A Cursor conversation state of 8,388,608 empty field-16 map entries
/// (`subagent_states`, 3 bytes each: 24 MiB) is refused by the field count
/// before any field is held (SEC-681). It checks the count only: a state at
/// the cap is not yet bounded (the protobuf issue).
fn cursor_state_map_entries_case() {
    let blob = [0x82_u8, 0x01, 0x00].repeat(8_388_608);
    assert_memory_bounded("after building the state");
    let decoded = crate::cursor_session::conversation::decode_state_for_tests(&blob);
    assert_memory_bounded("after decoding the state");
    note!("decoded: {decoded}");
    assert!(!decoded, "the state of 8,388,608 map entries was decoded");
}

/// A Cursor conversation state of millions of empty map entries is
/// refused before its decode holds them.
#[test]
#[serial_test::parallel(env)]
fn cursor_state_of_many_map_entries_is_not_decoded() {
    run_in_child("cursor_state_map_entries");
}

/// A legacy Gemini CLI session document too costly to parse is not parsed.
#[test]
#[serial_test::parallel(env)]
fn gemini_dense_legacy_document_is_not_parsed() {
    run_in_child("gemini_dense_legacy_document");
}

/// Goose's legacy-session check does not read a gibibyte file whole.
#[test]
#[serial_test::parallel(env)]
fn goose_legacy_check_of_a_gibibyte_file_is_bounded() {
    run_in_child("goose_legacy_check");
}

// --- Store values, whole files, costly lines, special files (SEC-681) ----------

/// The length of the hostile value a store case writes: more than a case's
/// whole resident limit, and less than a SQLite value may be
/// (`SQLITE_MAX_LENGTH`, 1e9). The fixture puts it last in its row, as a
/// `zeroblob`: SQLite then writes it page by page and never holds it, so it
/// costs the case disk, not memory. A reader that selects it holds it whole.
const HOSTILE_VALUE_BYTES: i64 = 640 << 20;

/// `control`, in order, within `hostile`: the valid records convert as they
/// do without the hostile one (which may add an entry of its own, such as
/// a step rendered from its plain columns).
fn assert_subsequence(control: &[String], hostile: &[String]) {
    let mut rest = hostile.iter();
    for entry in control {
        assert!(
            rest.any(|candidate| candidate == entry),
            "{entry:?} converts with the hostile value as without it; \
             control {control:?}, hostile {hostile:?}"
        );
    }
}

/// An OpenCode SQLite store (`opencode.db`) with a user part, a reply part
/// and, when `hostile`, a part of [`HOSTILE_VALUE_BYTES`] between them.
fn write_opencode_store(path: &Path, hostile: bool) {
    let conn = rusqlite::Connection::open(path).expect("create the store");
    conn.execute_batch(
        r#"CREATE TABLE session (id TEXT PRIMARY KEY, time_created INTEGER NOT NULL,
                                 time_updated INTEGER NOT NULL);
           CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                                 time_created INTEGER NOT NULL, data TEXT NOT NULL);
           CREATE TABLE part (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                              message_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                              data TEXT NOT NULL);
           INSERT INTO session VALUES ('ses_hostile', 1, 3);
           INSERT INTO message VALUES ('msg_user', 'ses_hostile', 1,
               '{"id":"msg_user","sessionID":"ses_hostile","role":"user","time":{"created":1}}');
           INSERT INTO message VALUES ('msg_reply', 'ses_hostile', 2,
               '{"id":"msg_reply","sessionID":"ses_hostile","role":"assistant","time":{"created":2}}');
           INSERT INTO part VALUES ('prt_1', 'ses_hostile', 'msg_user', 1,
               '{"id":"prt_1","sessionID":"ses_hostile","messageID":"msg_user","type":"text","text":"hello before"}');
           INSERT INTO part VALUES ('prt_3', 'ses_hostile', 'msg_reply', 3,
               '{"id":"prt_3","sessionID":"ses_hostile","messageID":"msg_reply","type":"text","text":"after the hostile part"}');"#,
    )
    .expect("create the store's rows");
    if hostile {
        conn.execute(
            "INSERT INTO part VALUES ('prt_2', 'ses_hostile', 'msg_reply', 2, zeroblob(?1))",
            [HOSTILE_VALUE_BYTES],
        )
        .expect("insert the hostile part");
    }
}

/// An OpenCode store with a part of 640 MiB: the part is measured, never
/// read, and counted as a failed entry; the parts around it convert as
/// without it.
async fn opencode_store_value_case() {
    let control_dir = TempDir::new().expect("temp dir");
    let control_path = control_dir.path().join("opencode.db");
    write_opencode_store(&control_path, false);
    let control =
        conversation(&read_all(Box::new(OpenCodeSessionWatcher::new(control_path))).await);
    note!("control: {control:?}");
    assert!(
        control.iter().any(|entry| entry.contains("hello before")),
        "{control:?}"
    );

    let hostile_dir = TempDir::new().expect("temp dir");
    let hostile_path = hostile_dir.path().join("opencode.db");
    write_opencode_store(&hostile_path, true);
    assert_memory_bounded("after writing the hostile store");
    let watcher = Box::new(OpenCodeSessionWatcher::new(hostile_path));
    let failures = watcher.entry_parse_failures();
    let hostile = conversation(&read_all(watcher).await);
    // Memory first: a reader that loads the hostile value fails here, for
    // that, whether or not it counts what it skips.
    assert_memory_bounded("after reading the hostile store");
    let failures = failures.expect("the OpenCode watcher counts the store values it skips");
    note!("hostile: {hostile:?}; failed entries: {}", failures.count());
    assert_eq!(
        hostile, control,
        "the parts around the hostile one convert as without it"
    );
    assert!(
        failures.count() >= 1,
        "the skipped part is counted as a failed entry"
    );
}

/// An OpenCode 1.1.x storage tree (`storage/session`, `message`, `part`)
/// with a user part, a reply part and, when `hostile`, a sparse part file of
/// more than a gibibyte between them. Returns the session file's path, the
/// path a watcher is given.
fn write_opencode_json_storage(root: &Path, hostile: bool) -> PathBuf {
    let storage = root.join("storage");
    let session_path = storage.join("session/global/ses_hostile.json");
    let files = [
        (
            session_path.clone(),
            r#"{"id":"ses_hostile","version":"1.1.23","projectID":"global","directory":"/work","time":{"created":1,"updated":3}}"#,
        ),
        (
            storage.join("message/ses_hostile/msg_user.json"),
            r#"{"id":"msg_user","sessionID":"ses_hostile","role":"user","time":{"created":1}}"#,
        ),
        (
            storage.join("message/ses_hostile/msg_reply.json"),
            r#"{"id":"msg_reply","sessionID":"ses_hostile","role":"assistant","time":{"created":2}}"#,
        ),
        (
            storage.join("part/msg_user/prt_1.json"),
            r#"{"id":"prt_1","sessionID":"ses_hostile","messageID":"msg_user","type":"text","text":"hello before"}"#,
        ),
        (
            storage.join("part/msg_reply/prt_3.json"),
            r#"{"id":"prt_3","sessionID":"ses_hostile","messageID":"msg_reply","type":"text","text":"after the hostile part"}"#,
        ),
    ];
    for (path, json) in files {
        create_parent(&path);
        std::fs::write(&path, json).expect("write a storage file");
    }
    if hostile {
        write_sparse_gibibyte(&storage.join("part/msg_reply/prt_2.json"));
    }
    session_path
}

/// An OpenCode 1.1.x store with a part file of more than a gibibyte: the
/// file is not read, and is one failed entry however many passes over the
/// tree meet it (a one-shot read makes two); the parts around it convert
/// as without it.
async fn opencode_json_file_case() {
    let control_dir = TempDir::new().expect("temp dir");
    let control_path = write_opencode_json_storage(control_dir.path(), false);
    let control =
        conversation(&read_all(Box::new(OpenCodeSessionWatcher::new(control_path))).await);
    note!("control: {control:?}");
    for text in ["hello before", "after the hostile part"] {
        assert!(
            control.iter().any(|entry| entry.contains(text)),
            "the control converts {text:?}: {control:?}"
        );
    }

    let hostile_dir = TempDir::new().expect("temp dir");
    let hostile_path = write_opencode_json_storage(hostile_dir.path(), true);
    let watcher = Box::new(OpenCodeSessionWatcher::new(hostile_path));
    let failures = watcher.entry_parse_failures();
    let hostile = conversation(&read_all(watcher).await);
    // Memory first: a reader that loads the hostile value fails here, for
    // that, whether or not it counts what it skips.
    assert_memory_bounded("after reading the hostile store");
    let failures = failures.expect("the OpenCode watcher counts the files it skips");
    note!("hostile: {hostile:?}; failed entries: {}", failures.count());
    assert_eq!(
        hostile, control,
        "the parts around the hostile one convert as without it"
    );
    assert_eq!(
        failures.count(),
        1,
        "the skipped part file is one failed entry, however many passes meet it"
    );
}

/// A Goose `sessions.db` with a user message, a reply and, when `hostile`, a
/// message of [`HOSTILE_VALUE_BYTES`] between them.
fn write_goose_store(path: &Path, hostile: bool) {
    let conn = rusqlite::Connection::open(path).expect("create the store");
    conn.execute_batch(
        r#"CREATE TABLE sessions (id TEXT PRIMARY KEY, working_dir TEXT NOT NULL,
                                  created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
           CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL,
                                  role TEXT NOT NULL, created_timestamp INTEGER NOT NULL,
                                  content_json TEXT NOT NULL);
           INSERT INTO sessions VALUES ('hostile', '/work', '2026-08-01 12:00:00',
                                        '2026-08-01 12:00:05');
           INSERT INTO messages (session_id, role, created_timestamp, content_json) VALUES
               ('hostile', 'user', 1, '[{"type":"text","text":"hello before"}]');
           INSERT INTO messages (session_id, role, created_timestamp, content_json) VALUES
               ('hostile', 'assistant', 3, '[{"type":"text","text":"after the hostile message"}]');"#,
    )
    .expect("create the store's rows");
    if hostile {
        conn.execute(
            "INSERT INTO messages (session_id, role, created_timestamp, content_json) \
             VALUES ('hostile', 'assistant', 2, zeroblob(?1))",
            [HOSTILE_VALUE_BYTES],
        )
        .expect("insert the hostile message");
    }
}

/// A Goose store with a message of 640 MiB: measured, never read, counted;
/// the messages around it convert as without it.
async fn goose_store_value_case() {
    let control_dir = TempDir::new().expect("temp dir");
    let control_path = control_dir.path().join("sessions.db");
    write_goose_store(&control_path, false);
    let control = conversation(&read_all(Box::new(GooseSessionWatcher::new(control_path))).await);
    note!("control: {control:?}");
    assert!(
        control.iter().any(|entry| entry.contains("hello before")),
        "{control:?}"
    );

    let hostile_dir = TempDir::new().expect("temp dir");
    let hostile_path = hostile_dir.path().join("sessions.db");
    write_goose_store(&hostile_path, true);
    assert_memory_bounded("after writing the hostile store");
    let watcher = Box::new(GooseSessionWatcher::new(hostile_path));
    let failures = watcher
        .entry_parse_failures()
        .expect("the Goose watcher counts the entries it rejects");
    let hostile = conversation(&read_all(watcher).await);
    note!("hostile: {hostile:?}; failed entries: {}", failures.count());
    assert_eq!(
        hostile, control,
        "the messages around the hostile one convert as without it"
    );
    assert!(
        failures.count() >= 1,
        "the skipped message is counted as a failed entry"
    );
}

/// A Zed `threads.db` with a thread of 640 MiB beside two ordinary ones: the
/// store lists in bounded memory, the ordinary threads read, and the
/// hostile one is refused as too large, unread.
fn zed_store_value_case() {
    use crate::zed_session::{self, ZedError, fixture};

    let dir = TempDir::new().expect("temp dir");
    let db = fixture::write_first_schema_threads_db(&dir.path().join("threads"));
    let ids: Vec<String> = zed_session::list_threads(&db)
        .expect("list the ordinary store")
        .into_iter()
        .map(|listing| listing.id)
        .collect();
    assert!(!ids.is_empty(), "the fixture holds threads");
    let conn = rusqlite::Connection::open(&db).expect("open the store");
    conn.execute(
        "INSERT INTO threads (id, summary, updated_at, data_type, data) \
         VALUES ('hostile', 'Hostile', '2027-01-01T00:00:00Z', 'zstd', zeroblob(?1))",
        [HOSTILE_VALUE_BYTES],
    )
    .expect("insert the hostile thread");
    drop(conn);
    assert_memory_bounded("after writing the hostile store");

    let listed = zed_session::list_threads(&db).expect("list the hostile store");
    note!("listed {} threads", listed.len());
    assert_eq!(listed.len(), ids.len() + 1, "every thread is listed");
    assert_memory_bounded("after listing");
    for id in &ids {
        let read = zed_session::read_session(&db, Some(id)).expect("an ordinary thread reads");
        assert_eq!(&read.session_id, id);
    }
    match zed_session::read_session(&db, Some("hostile")) {
        Err(ZedError::TooLarge { .. }) => {}
        other => panic!("the hostile thread is refused as too large, not {other:?}"),
    }
}

/// An `agy` conversation database with a user step, a reply and, when
/// `hostile`, a step whose payload is [`HOSTILE_VALUE_BYTES`] between them.
fn write_agy_store(path: &Path, hostile: bool) {
    use crate::agy_session::trajectory::fixture::{
        FixtureStep, source, status, step_type, write_database,
    };
    let user = FixtureStep {
        step_type: step_type::USER_INPUT,
        status: status::DONE,
        source: source::USER_EXPLICIT,
        user_query: Some("hello before".to_string()),
        ..FixtureStep::default()
    };
    let reply = FixtureStep {
        step_type: step_type::PLANNER_RESPONSE,
        status: status::DONE,
        source: source::MODEL,
        planner: Some((
            "after the hostile step".to_string(),
            String::new(),
            Vec::new(),
        )),
        ..FixtureStep::default()
    };
    write_database(path, "hostile", &[user, reply]);
    let conn = rusqlite::Connection::open(path).expect("open the store");
    // The reply moves to index 3, and the hostile step (if any) takes 2: its
    // payload is the last value of its row (`step_format` stores no bytes).
    conn.execute("UPDATE steps SET idx = 3 WHERE idx = 1", [])
        .expect("move the reply");
    if hostile {
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (2, ?1, ?2, zeroblob(?3))",
            rusqlite::params![step_type::PLANNER_RESPONSE, status::DONE, HOSTILE_VALUE_BYTES],
        )
        .expect("insert the hostile step");
    }
}

/// An `agy` store with a step of 640 MiB: the step is measured, never read,
/// and rendered from its plain columns; the steps around it convert as
/// without it.
async fn agy_store_value_case() {
    let store = "conversations/0c0ffee0-0000-4000-8000-000000000681.db";
    let control_dir = TempDir::new().expect("temp dir");
    let control_path = control_dir.path().join(store);
    write_agy_store(&control_path, false);
    let control =
        conversation(&read_all(Box::new(AntiGravitySessionWatcher::new(control_path))).await);
    note!("control: {control:?}");
    assert!(
        control.iter().any(|entry| entry.contains("hello before")),
        "{control:?}"
    );

    let hostile_dir = TempDir::new().expect("temp dir");
    let hostile_path = hostile_dir.path().join(store);
    write_agy_store(&hostile_path, true);
    assert_memory_bounded("after writing the hostile store");
    let hostile =
        conversation(&read_all(Box::new(AntiGravitySessionWatcher::new(hostile_path))).await);
    note!("hostile: {hostile:?}");
    assert_subsequence(&control, &hostile);
}

/// An AntiGravity transcript (`transcript_full.jsonl`) whose second line is
/// a gibibyte of NULs, sparse, between two steps: the overlay frames it as a
/// session watcher frames a session, so the line is skipped past the
/// per-line maximum, unheld, and the read stops at the per-session budget,
/// before the step after it. The step before it is filled.
fn agy_overlay_line_case() {
    use std::io::{Seek as _, SeekFrom};

    use crate::agy_session::overlay::TranscriptOverlay;

    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("transcript_full.jsonl");
    let mut file = std::fs::File::create(&path).expect("create the transcript");
    let before = json!({"step_index": 1, "type": "USER_INPUT", "content": "hello before"});
    writeln!(file, "{before}").expect("write the first step");
    let end = file.metadata().expect("the transcript's metadata").len();
    file.set_len(end + GIB).expect("extend the transcript by a sparse gibibyte");
    file.seek(SeekFrom::End(0)).expect("seek to the transcript's end");
    let after = json!({"step_index": 2, "type": "USER_INPUT", "content": "after the hostile line"});
    writeln!(file, "\n{after}").expect("write the last step");
    drop(file);

    let reader = std::io::BufReader::new(std::fs::File::open(&path).expect("open the transcript"));
    let overlay = TranscriptOverlay::from_reader("transcript_full.jsonl", reader);
    assert_memory_bounded("after folding the transcript");
    let steps: Vec<u64> = overlay.records_from(0).iter().map(|record| record.step_index).collect();
    note!("steps filled from the transcript: {steps:?}");
    assert_eq!(
        steps,
        vec![1],
        "the step before the hostile line is filled; the one past the read budget is not"
    );
}

/// A Cursor `cursor-agent` store (`store.db`) under `root` holding a
/// one-message conversation and, when `hostile`, a blob of
/// [`HOSTILE_VALUE_BYTES`] that no checkpoint references, which a complete
/// read scans for unreferenced messages.
fn write_cursor_store(root: &Path, hostile: bool) -> PathBuf {
    use crate::cursor_session::cli_store::fixture::write_store;
    use crate::cursor_session::conversation::fixture::{State, blob, json_blob};

    let message = json_blob(&json!({"role": "user", "content": "hello before"}));
    let state = blob(
        State {
            prompt: vec![&message],
            ..State::default()
        }
        .encode(),
    );
    let path = write_store(
        &root.join("chats"),
        "/work",
        "conv",
        &[&message, &state],
        Some(&state),
        json!({}),
    );
    if hostile {
        let conn = rusqlite::Connection::open(&path).expect("open the store");
        // The fixture leaves the store in WAL mode, folded; a rollback
        // journal writes the hostile value into the main file, page by page.
        conn.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(()))
            .expect("leave WAL mode");
        conn.execute(
            "INSERT INTO blobs (id, data) VALUES ('ff681ff681ff681f', zeroblob(?1))",
            [HOSTILE_VALUE_BYTES],
        )
        .expect("insert the hostile blob");
    }
    path
}

/// A Cursor store with an unreferenced blob of 640 MiB: a complete read
/// measures it and does not render it, and the conversation renders as
/// without it.
fn cursor_store_value_case() {
    use crate::cursor_session::cli_store::{CliReadMode, CliStoreRead, read_cli_store};

    let messages = |read: &CliStoreRead| -> Vec<serde_json::Value> {
        read.records
            .iter()
            .map(|record| serde_json::from_str(&record.json).expect("a record is JSON"))
            .filter(|record: &serde_json::Value| record["type"] == "message")
            .collect()
    };
    let dir = TempDir::new().expect("temp dir");
    let control = read_cli_store(
        &write_cursor_store(&dir.path().join("control"), false),
        CliReadMode::Complete,
    )
    .expect("the control store reads");
    let control = messages(&control);
    note!("control: {control:?}");
    assert!(!control.is_empty(), "the control renders its message");

    let hostile_path = write_cursor_store(&dir.path().join("hostile"), true);
    assert_memory_bounded("after writing the hostile store");
    let hostile = read_cli_store(&hostile_path, CliReadMode::Complete);
    // Memory first: a reader that loads the hostile blob fails here.
    assert_memory_bounded("after reading the hostile store");
    let hostile = messages(&hostile.expect("the hostile store reads"));
    note!("hostile: {hostile:?}");
    assert_eq!(
        hostile, control,
        "the conversation renders as without the hostile blob"
    );
}

/// A sparse file of more than a gibibyte at `path`, read by nothing here.
fn write_sparse_gibibyte(path: &Path) {
    create_parent(path);
    let file = std::fs::File::create(path).expect("create the sparse file");
    file.set_len(GIB + 1).expect("size the sparse file");
}

/// An IDE trajectory (`.pb`) of a gibibyte is refused, unread.
fn agy_protobuf_file_case() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("conversations/0c0ffee0-0000-4000-8000-000000000681.pb");
    write_sparse_gibibyte(&path);
    let read = crate::agy_session::trajectory::read_protobuf(&path);
    note!("read: {:?}", read.as_ref().map(|read| read.records.len()));
    assert!(read.is_err(), "a trajectory of a gibibyte is refused");
}

/// A Copilot Chat session log (`chatSessions/<id>.jsonl`) and a flat session
/// document (`.json`) of a gibibyte are refused, unread.
fn copilot_chat_files_case() {
    let dir = TempDir::new().expect("temp dir");
    for name in ["hostile.jsonl", "hostile.json"] {
        let path = dir.path().join("workspaceStorage/0123/chatSessions").join(name);
        write_sparse_gibibyte(&path);
        let read = crate::copilot_chat_session::read_document(&path);
        note!("{name}: {:?}", read.as_ref().map(|(_, rejected)| *rejected));
        assert!(read.is_err(), "{name}: a session of a gibibyte is refused");
        assert_memory_bounded(name);
    }
}

/// A Zed text thread (`conversations/<name>.zed.json`) of a gibibyte is
/// refused, unread.
fn zed_text_thread_file_case() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("zed/conversations/hostile - 1.zed.json");
    write_sparse_gibibyte(&path);
    let read = crate::zed_session::read_session(&path, None);
    note!("read: {:?}", read.as_ref().map(|read| read.records.len()));
    assert!(read.is_err(), "a text thread of a gibibyte is refused");
}

/// A valid line of about 30 MiB (under the per-line maximum) whose parse
/// would take about a gibibyte, `[0,0,…]`: skipped unparsed and counted at
/// its offset, and the records around it convert as without it.
async fn dense_line_case(fixture: Fixture) {
    let control_dir = TempDir::new().expect("temp dir");
    let control_path = control_dir.path().join(fixture.relative_path);
    write_records(&control_path, &fixture.records);
    let control = conversation(&read_all((fixture.watcher)(control_path)).await);
    note!("control: {control:?}");
    assert!(
        !control.is_empty(),
        "the control converts to a conversation"
    );

    let mut dense = String::with_capacity(32 << 20);
    dense.push_str(r#"{"type":"user","dense":["#);
    const VALUES: usize = 16_000_000;
    for index in 0..VALUES {
        dense.push_str(if index + 1 < VALUES { "0," } else { "0" });
    }
    dense.push_str("]}");
    assert!(
        dense.len() < 32 << 20,
        "the line is under the per-line maximum"
    );
    let mut records = fixture.records[..fixture.head].to_vec();
    let dense_offset: u64 = records.iter().map(|record| record.len() as u64 + 1).sum();
    records.push(dense);
    records.extend(fixture.records[fixture.head..].iter().cloned());

    let hostile_dir = TempDir::new().expect("temp dir");
    let hostile_path = hostile_dir.path().join(fixture.relative_path);
    write_records(&hostile_path, &records);
    drop(records);
    let watcher = (fixture.watcher)(hostile_path);
    let failures = watcher
        .entry_parse_failures()
        .expect("every JSONL watcher counts the entries it rejects");
    let hostile = conversation(&read_all(watcher).await);
    note!("hostile: {hostile:?}");
    assert_eq!(
        hostile, control,
        "the records around the costly line convert as without it"
    );
    let rejected = failures.offsets();
    assert!(
        rejected.contains(&dense_offset),
        "the costly line at {dense_offset} is counted as a failed entry; counted {rejected:?}"
    );
}

/// A session path that is a FIFO, or a symlink to the session, is not
/// opened: a FIFO's open would block the watch for as long as no writer
/// comes, and a symlink would read whatever it names. A watch of either
/// ends when stopped, and reads nothing.
async fn fifo_and_symlink_case() {
    let dir = TempDir::new().expect("temp dir");
    let fifo = dir.path().join("session-fifo.jsonl");
    let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).expect("a path");
    // SAFETY: `fifo_c` is a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0, "mkfifo");

    let target = dir.path().join("elsewhere.jsonl");
    write_records(&target, &gemini_fixture().records);
    let link = dir.path().join("session-link.jsonl");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    for path in [&fifo, &link] {
        let mut watcher = GeminiSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.expect("start the watch");
        tokio::time::sleep(Duration::from_millis(500)).await;
        watcher.stop().await.expect("stop the watch");
        drop(watcher);
        let mut seen = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = rx.recv().await {
                seen.push(event);
            }
        })
        .await;
        if closed.is_err() {
            // Unblock an open stuck on the FIFO, so the case's process can
            // end and report.
            let _ = std::fs::OpenOptions::new().write(true).open(&fifo);
            panic!("{}: the watch did not end once stopped", path.display());
        }
        let read = conversation(&seen);
        note!("{}: {read:?}", path.display());
        assert!(
            read.is_empty(),
            "{}: nothing is read through it",
            path.display()
        );
    }
}

/// OpenCode's SQLite store with a part of 640 MiB.
#[test]
#[serial_test::parallel(env)]
fn opencode_store_value_of_640_mib_is_not_read() {
    run_in_child("opencode_store_value");
}

/// An AntiGravity transcript with a line of a gibibyte.
#[test]
#[serial_test::parallel(env)]
fn agy_overlay_line_of_a_gibibyte_is_not_held() {
    run_in_child("agy_overlay_line");
}

/// A Cursor store with an unreferenced blob of 640 MiB.
#[test]
#[serial_test::parallel(env)]
fn cursor_store_value_of_640_mib_is_not_read() {
    run_in_child("cursor_store_value");
}

/// An OpenCode 1.1.x storage tree with a part file of a gibibyte.
#[test]
#[serial_test::parallel(env)]
fn opencode_json_file_of_a_gibibyte_is_not_read() {
    run_in_child("opencode_json_file");
}

/// Goose's `sessions.db` with a message of 640 MiB.
#[test]
#[serial_test::parallel(env)]
fn goose_store_value_of_640_mib_is_not_read() {
    run_in_child("goose_store_value");
}

/// Zed's `threads.db` with a thread of 640 MiB.
#[test]
#[serial_test::parallel(env)]
fn zed_store_value_of_640_mib_is_not_read() {
    run_in_child("zed_store_value");
}

/// An `agy` conversation database with a step of 640 MiB.
#[test]
#[serial_test::parallel(env)]
fn agy_store_value_of_640_mib_is_not_read() {
    run_in_child("agy_store_value");
}

/// An `agy` IDE trajectory (`.pb`) of a gibibyte.
#[test]
#[serial_test::parallel(env)]
fn agy_protobuf_of_a_gibibyte_is_not_read() {
    run_in_child("agy_protobuf_file");
}

/// Copilot Chat session files of a gibibyte.
#[test]
#[serial_test::parallel(env)]
fn copilot_chat_files_of_a_gibibyte_are_not_read() {
    run_in_child("copilot_chat_files");
}

/// A Zed text thread of a gibibyte.
#[test]
#[serial_test::parallel(env)]
fn zed_text_thread_of_a_gibibyte_is_not_read() {
    run_in_child("zed_text_thread_file");
}

/// A valid 30 MiB line that would take a gibibyte to parse.
#[test]
#[serial_test::parallel(env)]
fn gemini_dense_line_is_not_parsed() {
    run_in_child("gemini_dense_line");
}

/// A FIFO or a symlink as the session file.
#[test]
#[serial_test::parallel(env)]
fn gemini_fifo_or_symlink_session_is_not_opened() {
    run_in_child("gemini_fifo_and_symlink");
}
