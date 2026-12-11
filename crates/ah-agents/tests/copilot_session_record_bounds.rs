// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Copilot session watcher holds at most `COPILOT_RECORD_BUDGET` of one
//! `events.jsonl` record (audit-mgr #681; the rule and every scanner's caps are
//! in `ah_core::scan_budget`).
//!
//! A tool's whole output lands in one record, so a command that prints 100 MB
//! makes a 100 MB record. The watcher used to buffer such a record whole, copy
//! it and parse it, and a watcher started at the end of a log read the whole
//! log to skip its history. This test drives the watcher over a log with a
//! 100 MiB record, from the start and from the end, under a counting
//! allocator: the heap stays within budget, the record is left out and counted
//! at its offset, the records after it still arrive, and a deeply nested record
//! is a parse failure, not a crash. A seeded fuzz checks that the framing keeps
//! the parser's records within the cap and leaves out exactly the longer ones,
//! and a control checks that normal records come out unchanged.
//!
//! The tests take one lock in turn, so that no other test allocates while one
//! measures.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use ah_agents::session_watchers::copilot::{
    COPILOT_RECORD_BUDGET, CappedJsonlFraming, CopilotSessionWatcher, OversizedRecord,
};
use ah_agents::session_watchers::{
    IncrementalJsonlParser, SessionEntryType, SessionFileEvent, SessionFileWatcher,
};
use ah_core::scan_budget::TRUNCATION_MARKER;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

/// The live heap bytes, and the most of them since the last reset.
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The system allocator, counting live bytes and their peak.
struct Counting;

// SAFETY: every call forwards to `System` with the caller's arguments; the
// counters are plain atomics and allocate nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            grew(new_size);
        }
        new_ptr
    }
}

fn grew(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Taken by every test, so that one measures while the others wait.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    // A test that panicked while holding the lock leaves nothing to repair.
    SERIAL.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Start measuring: the peak restarts at the live bytes, which it returns.
fn measure_from_here() -> usize {
    let live = LIVE.load(Ordering::Relaxed);
    PEAK.store(live, Ordering::Relaxed);
    live
}

/// The record cap, and what the heap may grow by while the watcher reads a log
/// with a 100 MiB record: the record cap twice over (a buffer doubles as it
/// grows), plus room for the runtime, the reads and the events.
const RECORD_CAP: usize = COPILOT_RECORD_BUDGET.max_item_bytes;
const HEAP_BUDGET: usize = 2 * RECORD_CAP + 16 * 1024 * 1024;

/// The oversized record's content: 100 MiB.
const HUGE_CONTENT_BYTES: usize = 100 * 1024 * 1024;

/// How long to wait for an event the watcher owes.
const EVENT_WAIT: Duration = Duration::from_secs(120);

/// How long to wait for an event the watcher must not emit.
const QUIET_WAIT: Duration = Duration::from_millis(300);

/// The test's log file. The watcher logs through `tracing`, which this test
/// does not capture; the file records each step and its measurements.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_agents_logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}_{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write the test log");
    }

    fn hint(&self) -> String {
        let bytes = std::fs::metadata(&self.path).map_or(0, |metadata| metadata.len());
        format!("log: {} ({bytes} bytes)", self.path.display())
    }
}

fn record(event_type: &str, content: &str, id: &str) -> String {
    serde_json::json!({
        "type": event_type,
        "data": {"content": content},
        "id": id,
        "timestamp": "2026-12-11T10:11:12.345Z",
        "parentId": null
    })
    .to_string()
}

fn user_message(content: &str, id: &str) -> String {
    record("user.message", content, id)
}

/// A `user.message` record nested `depth` arrays deep.
fn nested_record(depth: usize, id: &str) -> String {
    let flat = user_message("nested", id);
    let open = flat.strip_suffix('}').expect("a JSON object");
    format!(
        r#"{open},"nest":{}{}}}"#,
        "[".repeat(depth),
        "]".repeat(depth)
    )
}

/// What one line of a log holds.
enum Line {
    /// A record, written as it is.
    Record(String),
    /// A `user.message` record whose content is `HUGE_CONTENT_BYTES` of `x`,
    /// written a MiB at a time so that the test never holds it.
    Huge(&'static str),
}

/// Write `lines` to `path`, each newline-terminated, and return the offset of
/// each line.
fn write_log(path: &Path, lines: &[Line]) -> Vec<u64> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("create the log"));
    let mut offsets = Vec::new();
    let mut offset = 0_u64;
    for line in lines {
        offsets.push(offset);
        match line {
            Line::Record(text) => {
                file.write_all(text.as_bytes()).expect("write a record");
                offset += text.len() as u64;
            }
            Line::Huge(id) => {
                let template = user_message("@", id);
                let (head, tail) = template.split_once('@').expect("the placeholder");
                file.write_all(head.as_bytes()).expect("write the record head");
                let mib = vec![b'x'; 1024 * 1024];
                for _ in 0..HUGE_CONTENT_BYTES / mib.len() {
                    file.write_all(&mib).expect("write the record content");
                }
                file.write_all(tail.as_bytes()).expect("write the record tail");
                offset += (head.len() + HUGE_CONTENT_BYTES + tail.len()) as u64;
            }
        }
        file.write_all(b"\n").expect("write a newline");
        offset += 1;
    }
    file.flush().expect("flush the log");
    offsets
}

async fn next_event(
    receiver: &mut mpsc::Receiver<SessionFileEvent>,
    what: &str,
    log: &TestLog,
) -> SessionFileEvent {
    tokio::time::timeout(EVENT_WAIT, receiver.recv())
        .await
        .unwrap_or_else(|_| panic!("{what}: no event within {EVENT_WAIT:?} ({})", log.hint()))
        .unwrap_or_else(|| panic!("{what}: the watcher's channel closed ({})", log.hint()))
}

async fn assert_quiet(receiver: &mut mpsc::Receiver<SessionFileEvent>, what: &str, log: &TestLog) {
    if let Ok(Some(event)) = tokio::time::timeout(QUIET_WAIT, receiver.recv()).await {
        panic!(
            "{what}: unexpected event {:?} ({})",
            event.entry_type,
            log.hint()
        );
    }
}

fn user_content(event: &SessionFileEvent) -> Option<&str> {
    match &event.entry_type {
        SessionEntryType::UserMessage { content } => Some(content.as_str()),
        _ => None,
    }
}

/// Receive `expected.len()` events and check that they are `user.message`s
/// with exactly these contents, in order. A mismatch shows at most the first
/// 64 characters of what came, never a whole oversized record.
async fn expect_user_messages(
    receiver: &mut mpsc::Receiver<SessionFileEvent>,
    expected: &[&str],
    what: &str,
    log: &mut TestLog,
) {
    for want in expected {
        let event = next_event(receiver, what, log).await;
        let got = user_content(&event);
        let shown = got.map(|content| {
            let head: String = content.chars().take(64).collect();
            format!("{head:?} ({} bytes)", content.len())
        });
        log.note(format!("{what}: event {shown:?}"));
        assert!(
            got == Some(*want),
            "{what}: expected the user message {want:?}, got {shown:?}: the events are not the \
             records within the cap ({})",
            log.hint()
        );
    }
}

fn assert_heap_within_budget(base: usize, what: &str, log: &mut TestLog) {
    let growth = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    log.note(format!(
        "{what}: heap growth {growth} bytes, budget {HEAP_BUDGET}"
    ));
    assert!(
        growth <= HEAP_BUDGET,
        "{what}: the heap grew {growth} bytes while the watcher read a {HUGE_CONTENT_BYTES}-byte \
         record; the budget is {HEAP_BUDGET} ({})",
        log.hint()
    );
}

/// Read a log with a 100 MiB record from its start: the record is left out
/// and counted, the records after it, a nested one among them, still come.
async fn reads_past_a_100_mib_record(dir: PathBuf, mut log: TestLog) {
    let log = &mut log;
    let path = dir.join("tail.jsonl");
    let lines = [
        Line::Record(user_message(
            "before",
            "30000000-0000-4000-8000-000000000001",
        )),
        Line::Huge("30000000-0000-4000-8000-000000000002"),
        Line::Record(user_message(
            "after",
            "30000000-0000-4000-8000-000000000003",
        )),
        Line::Record(nested_record(
            100_000,
            "30000000-0000-4000-8000-000000000004",
        )),
        Line::Record(user_message("last", "30000000-0000-4000-8000-000000000005")),
    ];
    let offsets = write_log(&path, &lines);
    log.note(format!("from the start: offsets {offsets:?}"));

    let base = measure_from_here();
    let mut watcher = CopilotSessionWatcher::new(path);
    let mut receiver = watcher.start(false).await.expect("start the watcher");
    expect_user_messages(
        &mut receiver,
        &["before", "after", "last"],
        "from the start",
        log,
    )
    .await;
    assert_quiet(&mut receiver, "from the start", log).await;
    let failures = watcher.entry_parse_failures().expect("the watcher counts parse failures");
    watcher.stop().await.expect("stop the watcher");
    assert_heap_within_budget(base, "from the start", log);

    log.note(format!(
        "from the start: {} parse failures at {:?}",
        failures.count(),
        failures.offsets()
    ));
    assert_eq!(
        failures.offsets(),
        [offsets[1], offsets[3]],
        "from the start: the 100 MiB record and the nested one are not the parse failures ({})",
        log.hint()
    );
}

/// Start at the end of a log whose history holds a 100 MiB record: the history
/// is skipped without reading it whole, and the next record comes.
async fn skips_a_history_with_a_100_mib_record(dir: PathBuf, mut log: TestLog) {
    let log = &mut log;
    let path = dir.join("history.jsonl");
    let lines = [
        Line::Record(user_message("old", "31000000-0000-4000-8000-000000000001")),
        Line::Huge("31000000-0000-4000-8000-000000000002"),
        Line::Record(user_message(
            "older",
            "31000000-0000-4000-8000-000000000003",
        )),
    ];
    let offsets = write_log(&path, &lines);
    log.note(format!("from the end: offsets {offsets:?}"));

    let base = measure_from_here();
    let mut watcher = CopilotSessionWatcher::new(path.clone());
    let mut receiver = watcher.start(true).await.expect("start the watcher");
    assert_quiet(&mut receiver, "from the end, history", log).await;
    let live = user_message("live", "31000000-0000-4000-8000-000000000004");
    let mut file = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .expect("open the log to append");
    file.write_all(format!("{live}\n").as_bytes()).await.expect("append a record");
    file.flush().await.expect("flush the record");
    expect_user_messages(&mut receiver, &["live"], "from the end", log).await;
    assert_quiet(&mut receiver, "from the end, after the live record", log).await;
    watcher.stop().await.expect("stop the watcher");
    assert_heap_within_budget(base, "from the end", log);
}

/// The control: a log of normal records comes out unchanged.
async fn normal_records_are_unchanged(dir: PathBuf, mut log: TestLog) {
    let log = &mut log;
    let path = dir.join("normal.jsonl");
    let lines = [
        Line::Record(user_message(
            "first request",
            "32000000-0000-4000-8000-000000000001",
        )),
        Line::Record(user_message(
            "compass 🧭",
            "32000000-0000-4000-8000-000000000002",
        )),
        Line::Record(nested_record(8, "32000000-0000-4000-8000-000000000003")),
    ];
    write_log(&path, &lines);
    let mut watcher = CopilotSessionWatcher::new(path);
    let mut receiver = watcher.start(false).await.expect("start the watcher");
    expect_user_messages(
        &mut receiver,
        &["first request", "compass 🧭", "nested"],
        "control",
        log,
    )
    .await;
    assert_quiet(&mut receiver, "control", log).await;
    let failures = watcher.entry_parse_failures().expect("the watcher counts parse failures");
    watcher.stop().await.expect("stop the watcher");
    assert_eq!(
        failures.count(),
        0,
        "control: a normal record failed ({})",
        log.hint()
    );
}

/// xorshift64*: a seeded, dependency-free generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

/// Feed fuzzed logs to the framing in random slices, with a small cap: it
/// yields every line within the cap as the parser would, leaves out exactly the
/// longer ones (at their offsets and lengths), and never holds more of a
/// partial record than the cap and one slice. A log of short lines alone is
/// framed exactly as the parser frames it.
fn fuzzed_logs_are_framed_within_the_cap(log: &mut TestLog) {
    const CAP: usize = 1024;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for round in 0..200 {
        let mut text = Vec::new();
        let mut want_records = Vec::new();
        let mut want_left_out = Vec::new();
        for _ in 0..rng.below(64) + 1 {
            let len = match rng.below(10) {
                0 => 0,
                1 => CAP - 2 + rng.below(5),
                2 => CAP + rng.below(6 * CAP),
                _ => 1 + rng.below(200),
            };
            let offset = text.len() as u64;
            // Printable, never whitespace, so that a line is its own record.
            let line: Vec<u8> = (0..len).map(|_| b'!' + rng.below(94) as u8).collect();
            if len > CAP {
                want_left_out.push(OversizedRecord {
                    offset,
                    bytes: len as u64,
                });
            } else if len > 0 {
                want_records.push((offset, String::from_utf8(line.clone()).expect("ASCII")));
            }
            text.extend_from_slice(&line);
            text.push(b'\n');
        }
        let partial_start = text.len() as u64;
        let partial_len = rng.below(3 * CAP);
        text.extend((0..partial_len).map(|_| b'a'));

        let mut framing = CappedJsonlFraming::new(0, CAP);
        let mut parser = IncrementalJsonlParser::new(0);
        let mut got_records = Vec::new();
        let mut got_left_out = Vec::new();
        let mut parsed = Vec::new();
        let mut rest = text.as_slice();
        while !rest.is_empty() {
            let take = (1 + rng.below(3 * CAP)).min(rest.len());
            let (slice, after) = rest.split_at(take);
            let (records, left_out) = framing.feed(slice);
            got_records.extend(records);
            got_left_out.extend(left_out);
            parsed.extend(parser.parse_new_content(slice));
            assert!(
                framing.held_bytes() <= (CAP + take) as u64,
                "round {round}: the framing holds {} bytes of a partial record",
                framing.held_bytes()
            );
            rest = after;
        }
        assert_eq!(got_records, want_records, "round {round}: records");
        assert_eq!(
            got_left_out, want_left_out,
            "round {round}: records left out"
        );
        assert_eq!(framing.offset(), text.len() as u64, "round {round}: offset");
        assert_eq!(
            framing.has_partial_line(),
            partial_len > 0,
            "round {round}: partial"
        );
        assert_eq!(
            framing.complete_offset(),
            partial_start,
            "round {round}: complete offset"
        );
        if want_left_out.is_empty() {
            assert_eq!(
                got_records, parsed,
                "round {round}: the control differs from the parser"
            );
        }
        for record in &got_left_out {
            assert!(
                record.to_string().starts_with(TRUNCATION_MARKER),
                "round {round}: marker"
            );
        }
    }
    log.note("fuzz: 200 rounds framed within the cap");
}

/// Run one async scenario on its own runtime, in its own directory, with its
/// own log.
fn run<F, Fut>(name: &str, scenario: F)
where
    F: FnOnce(PathBuf, TestLog) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let log = TestLog::new(name);
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build a runtime");
    runtime.block_on(scenario(dir.path().to_path_buf(), log));
}

#[test]
fn a_100_mib_record_is_left_out_and_the_records_after_it_still_come() {
    let _serial = serial();
    run(
        "copilot_session_100_mib_record",
        reads_past_a_100_mib_record,
    );
}

#[test]
fn a_watcher_started_at_the_end_skips_a_100_mib_record_within_budget() {
    let _serial = serial();
    run(
        "copilot_session_100_mib_history",
        skips_a_history_with_a_100_mib_record,
    );
}

#[test]
fn fuzzed_logs_are_framed_within_the_record_cap() {
    let _serial = serial();
    fuzzed_logs_are_framed_within_the_cap(&mut TestLog::new("copilot_session_record_fuzz"));
}

#[test]
fn normal_records_come_out_unchanged() {
    let _serial = serial();
    run(
        "copilot_session_record_control",
        normal_records_are_unchanged,
    );
}
