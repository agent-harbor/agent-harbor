// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A crafted AHR stream cannot make a reader allocate the lengths it states.
//!
//! An AHR stream states its own lengths: a block's `compressed_len`,
//! `uncompressed_len` and `record_count`, each record's payload length, a
//! snapshot blob's `compressed_size` and `uncompressed_size` (both u64), a
//! snapshot index's entry `count`. The readers allocated them as stated
//! (`vec![0u8; compressed_size as usize]`, `Vec::with_capacity(count)`), so a
//! file of a few hundred bytes made the process that read it abort on the
//! failed allocation ("memory allocation of N bytes failed"), or panic with
//! "capacity overflow", which the release profile (`panic = "abort"`) turns
//! into an abort as well. A Brotli payload that decodes to more than its block
//! states grew the buffer until the decoder stopped.
//!
//! No `catch_unwind` sees an abort, so each case runs in a child process: this
//! test binary again, filtered to [`crafted_ahr_child`] and told the case in
//! [`CASE_ENV`]. A parent test passes only when its child ran the case to the
//! end — every reader returned the error the case expects (the control: the
//! records that were written) — and then exited normally. The child's full
//! output goes to a log file whose path a failure prints.
//!
//! The binary's allocator refuses any single allocation above
//! [`ALLOCATION_LIMIT`], as a host without that much memory would, so a case
//! fails the same way on every host whatever its overcommit policy. It also
//! counts the bytes allocated, and each crafted case holds the readers to
//! [`READ_BUDGET`] of heap growth: a reader whose memory follows its input
//! stays far below it, whatever the stream states.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::File;
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_process_output::ReliableOutput;
use ah_recorder::format::{
    EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecHeader, RecInput, RecMark, Record,
};
use ah_recorder::{
    AhrBlockHeader, AhrEvent, AhrReader, AhrSnapshotPayloadReader, AhrWriter, REC_SNAPSHOT_INDEX,
    RecData, RecResize, RecSnapshot, RecSnapshotBlob, RecSnapshotManifest, SnapshotBlobPayload,
    WriterConfig, append_snapshot_payload, keyframes, replay_ahr_file,
};
use ah_rest_api_contract::{
    AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind, AgentHarborFsManifestResponse,
};

/// The largest single allocation this binary's allocator grants: 1 GiB.
const ALLOCATION_LIMIT: usize = 1 << 30;

/// The most a crafted case lets the readers' heap grow while they read it.
/// The crafted streams are a few hundred bytes (the bombs a few KiB); the
/// readers' own buffers (a `BufReader`, a Brotli decoder's window, a first
/// read chunk) fit many times over.
const READ_BUDGET: usize = 16 << 20;

/// The system allocator, refusing any single allocation above
/// [`ALLOCATION_LIMIT`] and counting the bytes allocated now ([`LIVE`]) and
/// the most since the last [`reset_peak`] ([`PEAK`]).
struct Capped;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::SeqCst) + by;
    PEAK.fetch_max(live, Ordering::SeqCst);
}

// SAFETY: every call it grants goes to `System` unchanged; a refusal returns
// null, which `GlobalAlloc` allows for any request (the caller then reports
// the failure, as it would for a host out of memory).
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > ALLOCATION_LIMIT {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is `System.alloc`'s.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() > ALLOCATION_LIMIT {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is `System.alloc_zeroed`'s.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is `System.dealloc`'s.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > ALLOCATION_LIMIT {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is `System.realloc`'s.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            if new_size >= layout.size() {
                grew(new_size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
            }
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Capped = Capped;

/// Starts a measurement: the peak becomes what is allocated now.
fn reset_peak() -> usize {
    let live = LIVE.load(Ordering::SeqCst);
    PEAK.store(live, Ordering::SeqCst);
    live
}

/// Runs `read` and fails the case when the heap grew past [`READ_BUDGET`]
/// while it ran.
fn within_budget<T>(what: &str, read: impl FnOnce() -> T) -> T {
    let before = reset_peak();
    let value = read();
    let growth = PEAK.load(Ordering::SeqCst).saturating_sub(before);
    assert!(
        growth <= READ_BUDGET,
        "{what}: the heap grew {growth} bytes while reading a crafted stream; \
         the budget is {READ_BUDGET}"
    );
    value
}

// ---------------------------------------------------------------------------
// The child process
// ---------------------------------------------------------------------------

/// Names the case a child runs.
const CASE_ENV: &str = "AH_RECORDER_CRAFTED_AHR_CASE";
/// Where the child writes what the case found, once it ran to the end.
const OUTCOME_ENV: &str = "AH_RECORDER_CRAFTED_AHR_OUTCOME";

/// The child's entry point. The `format_crafted_*` tests run it in a child
/// process, one case each; run directly it has no case and does nothing.
#[test]
#[ignore = "the format_crafted_* tests run it in a child process"]
fn crafted_ahr_child() {
    let (Ok(case), Ok(outcome_path)) = (std::env::var(CASE_ENV), std::env::var(OUTCOME_ENV)) else {
        return;
    };
    let dir = tempfile::tempdir().expect("a temporary directory");
    let outcome = run_case(&case, dir.path());
    std::fs::write(outcome_path, format!("{case}: {outcome}")).expect("write the outcome");
}

fn run_case(case: &str, dir: &Path) -> String {
    match case {
        "blob_compressed_size_u64_max" => {
            records_refused(dir, &blob_stating_compressed_size(u64::MAX))
        }
        "blob_compressed_size_over_memory" => {
            records_refused(dir, &blob_stating_compressed_size(1 << 40))
        }
        "index_count_u32_max" => records_refused(dir, &index_stating_count(u32::MAX)),
        "payload_blob_uncompressed_size_u64_max" => payload_blob_refused(dir, u64::MAX),
        "payload_blob_uncompressed_size_over_memory" => payload_blob_refused(dir, 1 << 40),
        "block_compressed_len_u32_max" => block_compressed_len_refused(dir, u32::MAX),
        "block_compressed_len_past_input" => block_compressed_len_refused(dir, 512 << 20),
        "block_uncompressed_len_u32_max" => block_uncompressed_len_refused(dir),
        "block_record_count_u32_max" => block_record_count_refused(dir),
        "decompression_bombs" => decompression_bombs_refused(dir),
        "writer_reopen" => writer_reopen_refused(dir),
        "valid" => valid_ahr_parses(dir),
        other => panic!("no crafted AHR case named {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// The parent side
// ---------------------------------------------------------------------------

/// Runs `case` in a child process and fails unless the child ran it to the
/// end and exited normally.
fn in_child(case: &str) {
    let logs = Path::new(env!("CARGO_TARGET_TMPDIR")).join("format_crafted_lengths");
    std::fs::create_dir_all(&logs).expect("create the log directory");
    let stem = format!("{case}-{}", std::process::id());
    let log = logs.join(format!("{stem}.log"));
    let outcome_path = logs.join(format!("{stem}.outcome"));
    let _ = std::fs::remove_file(&outcome_path);

    let exe = std::env::current_exe().expect("the test binary's path");
    let output = Command::new(&exe)
        .args([
            "crafted_ahr_child",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CASE_ENV, case)
        .env(OUTCOME_ENV, &outcome_path)
        .reliable_output()
        .expect("run the test binary as a child");
    let outcome = std::fs::read_to_string(&outcome_path).ok();
    write_log(&log, case, &output, outcome.as_deref());

    let ran_to_the_end = outcome.as_deref().is_some_and(|o| o.starts_with(&format!("{case}: ")));
    if !output.status.success() || !ran_to_the_end {
        let size = std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0);
        panic!(
            "crafted AHR case `{case}`: the child {}{}; last output: {}; full log: {} ({size} bytes)",
            how_it_ended(&output),
            if ran_to_the_end {
                ""
            } else {
                " before the case ran to its end"
            },
            cause(&output.stderr),
            log.display()
        );
    }
}

fn write_log(log: &Path, case: &str, output: &Output, outcome: Option<&str>) {
    let mut text = format!(
        "case: {case}\nstatus: {:?}\noutcome: {}\n--- stdout ---\n",
        output.status,
        outcome.unwrap_or("(none: the case did not run to its end)")
    );
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    text.push_str("\n--- stderr ---\n");
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    std::fs::write(log, text).expect("write the child's log");
}

/// How the child ended: a signal (an abort is SIGABRT, 6) or an exit code
/// (a panic in a libtest test is 101).
fn how_it_ended(output: &Output) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = output.status.signal() {
            let name = if signal == libc::SIGABRT {
                " (SIGABRT: the process aborted)"
            } else {
                ""
            };
            return format!("was killed by signal {signal}{name}");
        }
    }
    match output.status.code() {
        Some(0) => "exited 0".to_string(),
        Some(101) => "exited 101 (a panic)".to_string(),
        Some(code) => format!("exited {code}"),
        None => "ended without an exit code".to_string(),
    }
}

/// What the child reported on stderr: the failed allocation ("memory
/// allocation of N bytes failed"), else the panic and its message, else its
/// last lines that are not a backtrace.
fn cause(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let summary =
        if let Some(line) = lines.iter().find(|line| line.starts_with("memory allocation of")) {
            (*line).to_string()
        } else if let Some(at) = lines.iter().position(|line| line.contains("panicked at")) {
            lines[at..lines.len().min(at + 2)].join(" ")
        } else {
            let own: Vec<&str> = lines
                .iter()
                .copied()
                .filter(|line| {
                    !line.starts_with("note:")
                        && !line.starts_with("stack backtrace:")
                        && !line.starts_with("at ")
                        && !line.split_once(':').is_some_and(|(frame, _)| {
                            !frame.is_empty() && frame.bytes().all(|byte| byte.is_ascii_digit())
                        })
                })
                .collect();
            own[own.len().saturating_sub(3)..].join(" | ")
        };
    summary.chars().take(600).collect()
}

/// A crafted `REC_SNAPSHOT_BLOB` stating `compressed_size = u64::MAX`: the
/// reader that allocated it as stated panicked ("capacity overflow").
#[test]
fn format_crafted_blob_compressed_size_u64_max_is_refused() {
    in_child("blob_compressed_size_u64_max");
}

/// A crafted `REC_SNAPSHOT_BLOB` stating 1 TiB of compressed bytes: the
/// reader that allocated it as stated aborted.
#[test]
fn format_crafted_blob_compressed_size_over_memory_is_refused() {
    in_child("blob_compressed_size_over_memory");
}

/// A crafted `REC_SNAPSHOT_INDEX` stating `u32::MAX` entries and holding one:
/// the reader that reserved them as stated (171 GB) aborted.
#[test]
fn format_crafted_index_count_u32_max_is_refused() {
    in_child("index_count_u32_max");
}

/// A snapshot payload whose compressed blob states `uncompressed_size =
/// u64::MAX`: the payload reader that reserved it as stated panicked.
#[test]
fn format_crafted_payload_blob_uncompressed_size_u64_max_is_refused() {
    in_child("payload_blob_uncompressed_size_u64_max");
}

/// A snapshot payload whose compressed blob states 1 TiB uncompressed: the
/// payload reader that reserved it as stated aborted.
#[test]
fn format_crafted_payload_blob_uncompressed_size_over_memory_is_refused() {
    in_child("payload_blob_uncompressed_size_over_memory");
}

/// A block header stating `compressed_len = u32::MAX` before 64 bytes: the
/// readers that allocated it as stated (4 GiB) aborted.
#[test]
fn format_crafted_block_compressed_len_u32_max_is_refused() {
    in_child("block_compressed_len_u32_max");
}

/// A block header stating 512 MiB before 64 bytes: still a torn tail
/// (`UnexpectedEof`), read without allocating what it states.
#[test]
fn format_crafted_block_compressed_len_past_input_is_refused() {
    in_child("block_compressed_len_past_input");
}

/// A block header stating `uncompressed_len = u32::MAX` over a small payload:
/// the readers that reserved it as stated (4 GiB) aborted.
#[test]
fn format_crafted_block_uncompressed_len_u32_max_is_refused() {
    in_child("block_uncompressed_len_u32_max");
}

/// A block header stating `record_count = u32::MAX` over one record: the
/// block reader that reserved it as stated aborted.
#[test]
fn format_crafted_block_record_count_u32_max_is_refused() {
    in_child("block_record_count_u32_max");
}

/// A block and a snapshot blob whose Brotli payloads decode to 32 MiB while
/// they state a few bytes: decoding stops just past the stated length.
#[test]
fn format_crafted_decompression_bombs_stop_at_the_stated_length() {
    in_child("decompression_bombs");
}

/// The control: a valid AHR stream of every record kind, a snapshot payload
/// and a compressed snapshot blob still read back as written, through the
/// same child harness.
/// `AhrWriter::open_append` decodes the blocks of the recording it appends to.
/// A block stating `uncompressed_len = u32::MAX` made it reserve 4 GiB (an
/// abort), and one whose payload decodes to 32 MiB while stating 13 bytes
/// made it decode all of them.
#[test]
fn format_crafted_writer_reopen_is_refused() {
    in_child("writer_reopen");
}

#[test]
fn format_crafted_valid_ahr_still_parses() {
    in_child("valid");
}

// ---------------------------------------------------------------------------
// Building crafted streams
// ---------------------------------------------------------------------------

/// Brotli-compresses `bytes` as the writer does (a small window keeps the
/// decoder's ring buffer small).
fn brotli(bytes: &[u8]) -> Vec<u8> {
    let mut compressed = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, 5, 16);
        writer.write_all(bytes).expect("compress");
    }
    compressed
}

/// One block: `segment` (records back to back) compressed under a header that
/// states its real lengths and `record_count`.
fn block(segment: &[u8], record_count: u32) -> Vec<u8> {
    block_with(segment, record_count, |_| {})
}

/// [`block`], with the header changed by `craft` before it is written.
fn block_with(
    segment: &[u8],
    record_count: u32,
    craft: impl FnOnce(&mut AhrBlockHeader),
) -> Vec<u8> {
    let compressed = brotli(segment);
    let mut header = AhrBlockHeader::new(1_000, 0);
    header.uncompressed_len = u32::try_from(segment.len()).expect("a small segment");
    header.compressed_len = u32::try_from(compressed.len()).expect("a small payload");
    header.record_count = record_count;
    craft(&mut header);
    let mut out = Vec::new();
    header.write_to(&mut out).expect("write a block header");
    out.extend_from_slice(&compressed);
    out
}

fn record_bytes(record: &Record) -> Vec<u8> {
    let mut bytes = Vec::new();
    record.write_to(&mut bytes).expect("write a record");
    bytes
}

/// A `REC_SNAPSHOT_BLOB` stating `compressed_size` bytes and carrying five.
fn blob_stating_compressed_size(compressed_size: u64) -> Vec<u8> {
    record_bytes(&Record::SnapshotBlob(RecSnapshotBlob::new(
        2_000,
        "b3".to_string(),
        "abc123".to_string(),
        false,
        compressed_size,
        5,
        b"hello".to_vec(),
    )))
}

/// A `REC_SNAPSHOT_INDEX` stating `count` entries and carrying one.
fn index_stating_count(count: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    RecHeader::new(REC_SNAPSHOT_INDEX, 3_000)
        .write_to(&mut bytes)
        .expect("write a record header");
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&6u16.to_le_bytes()); // hash length
    bytes.extend_from_slice(&44u64.to_le_bytes()); // block offset
    bytes.extend_from_slice(&0u32.to_le_bytes()); // record index
    bytes.extend_from_slice(b"abc123");
    bytes
}

fn manifest() -> AgentHarborFsManifestResponse {
    AgentHarborFsManifestResponse {
        version: 1,
        source_kind: "branch".to_string(),
        source_id: "branch-1".to_string(),
        snapshot_id: "snapshot-1".to_string(),
        algorithm: "b3".to_string(),
        manifest_hash: "manifest-hash".to_string(),
        entries: vec![AgentHarborFsManifestEntry {
            path: "src/lib.rs".to_string(),
            kind: AgentHarborFsManifestEntryKind::File,
            hash: "abc123".to_string(),
            size: 5,
            mode: 0o100644,
            uid: None,
            gid: None,
            mtime_nanos: None,
        }],
        total_entries: 1,
        next_cursor: None,
    }
}

fn manifest_record() -> Vec<u8> {
    record_bytes(&Record::SnapshotManifest(RecSnapshotManifest::new(
        1_500,
        serde_json::to_vec(&manifest()).expect("encode the manifest"),
    )))
}

/// A compressed `REC_SNAPSHOT_BLOB` carrying `compressed` and stating
/// `uncompressed_size`.
fn compressed_blob(compressed: Vec<u8>, uncompressed_size: u64) -> Vec<u8> {
    record_bytes(&Record::SnapshotBlob(RecSnapshotBlob::new(
        2_500,
        "b3".to_string(),
        "abc123".to_string(),
        true,
        compressed.len() as u64,
        uncompressed_size,
        compressed,
    )))
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write a crafted stream");
    path
}

// ---------------------------------------------------------------------------
// Judging the readers
// ---------------------------------------------------------------------------

/// The `io::Error` a refusal carries: in an `anyhow` chain, the first one.
fn io_error_kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .map(io::Error::kind)
}

/// A reader's answer to a crafted stream: an error of a kind that says the
/// input is malformed or cut short (what the callers already handle), never
/// a success.
fn refused<T>(what: &str, result: io::Result<T>) -> String {
    match result {
        Ok(_) => panic!("{what} accepted a crafted stream"),
        Err(error) => {
            let kind = error.kind();
            assert!(
                matches!(
                    kind,
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                ),
                "{what} refused the crafted stream with an error of kind {kind:?}: {error}"
            );
            format!("{what}={kind:?}")
        }
    }
}

fn refused_anyhow<T>(what: &str, result: anyhow::Result<T>) -> String {
    match result {
        Ok(_) => panic!("{what} accepted a crafted stream"),
        Err(error) => {
            let kind = io_error_kind(&error);
            assert!(
                matches!(
                    kind,
                    Some(io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof)
                ),
                "{what} refused the crafted stream without a malformed-input io::Error \
                 (kind {kind:?}): {error:#}"
            );
            format!("{what}={kind:?}")
        }
    }
}

/// Every reader of an AHR file at `path` that decodes its records, each
/// within the budget: their answers, which `judge` checks.
fn every_record_reader(path: &Path, judge: &mut impl FnMut(&str, io::Result<()>)) {
    let open = || AhrReader::new(path).expect("open the crafted stream");
    let result = within_budget("read_all_records", || open().read_all_records().map(drop));
    judge("read_all_records", result);
    let result = within_budget("read_all_events", || open().read_all_events().map(drop));
    judge("read_all_events", result);
    let result = within_budget("visit_agent_event_records", || {
        open().visit_agent_event_records(|_, _, _, _| Ok(())).map(drop)
    });
    judge("visit_agent_event_records", result);
    let result = within_budget("replay_ahr_file", || replay_ahr_file(path).map(drop));
    judge("replay_ahr_file", result);
    let result = within_budget("keyframes::read_blocks_from", || {
        keyframes::read_blocks_from(File::open(path)?, 0).map(drop)
    });
    judge("keyframes::read_blocks_from", result);
}

/// A file holding `record` in a block whose header is honest: every reader
/// refuses it, and so do the record parsers given the record alone.
fn records_refused(dir: &Path, record: &[u8]) -> String {
    let path = write_file(dir, "crafted.ahr", &block(record, 1));
    let mut outcomes = Vec::new();
    every_record_reader(&path, &mut |what, result| {
        outcomes.push(refused(what, result))
    });

    let len = std::fs::metadata(&path).expect("stat").len();
    let spans = AhrReader::new(&path).expect("open").block_spans(len).expect("block spans");
    assert_eq!(spans.len(), 1, "the crafted block's header is honest");
    let result = within_budget("read_block_records", || {
        AhrReader::new(&path)?.read_block_records(&spans[0]).map(drop)
    });
    outcomes.push(refused("read_block_records", result));

    let result = within_budget("read_payload", || {
        AhrSnapshotPayloadReader::new(&path).read_payload().map(drop)
    });
    outcomes.push(refused_anyhow("read_payload", result));

    let result = within_budget("Record::parse_from_bytes", || {
        Record::parse_from_bytes(record).map(drop)
    });
    outcomes.push(refused("Record::parse_from_bytes", result));
    let result = within_budget("Record::read_from", || {
        Record::read_from(Cursor::new(record)).map(drop)
    });
    outcomes.push(refused("Record::read_from", result));
    outcomes.join(" ")
}

/// A snapshot payload whose one blob is compressed and states
/// `uncompressed_size`: the payload reader, which decodes the blob, refuses
/// it with and without a `SNAPSHOT_INDEX` that points at it, and so does
/// every record reader, since no reader would decode that much.
fn payload_blob_refused(dir: &Path, uncompressed_size: u64) -> String {
    let blob = compressed_blob(brotli(b"hello"), uncompressed_size);
    let manifest_block = block(&manifest_record(), 1);
    let blob_offset = manifest_block.len() as u64;
    let mut linear = manifest_block.clone();
    linear.extend_from_slice(&block(&blob, 1));
    let linear = write_file(dir, "linear.ahr", &linear);

    // The payload reader first: it is the one that decoded the blob as stated.
    let mut outcomes = Vec::new();
    let result = within_budget("read_payload (linear)", || {
        AhrSnapshotPayloadReader::new(&linear).read_payload().map(drop)
    });
    outcomes.push(refused_anyhow("read_payload(linear)", result));

    let index = record_bytes(&Record::SnapshotIndex(ah_recorder::RecSnapshotIndex::new(
        3_000,
        vec![ah_recorder::SnapshotIndexEntry {
            hash: "abc123".to_string(),
            block_offset: blob_offset,
            record_index: 0,
        }],
    )));
    let mut indexed = manifest_block;
    indexed.extend_from_slice(&block(&blob, 1));
    indexed.extend_from_slice(&block(&index, 1));
    let indexed = write_file(dir, "indexed.ahr", &indexed);
    let result = within_budget("read_payload (indexed)", || {
        AhrSnapshotPayloadReader::new(&indexed).read_payload().map(drop)
    });
    outcomes.push(refused_anyhow("read_payload(indexed)", result));

    every_record_reader(&linear, &mut |what, result| {
        outcomes.push(refused(what, result))
    });
    let blob_alone = Record::parse_from_bytes(&blob).map(drop);
    outcomes.push(refused("Record::parse_from_bytes", blob_alone));
    outcomes.join(" ")
}

/// A block header stating `compressed_len` in front of 64 bytes.
fn block_compressed_len_refused(dir: &Path, compressed_len: u32) -> String {
    let mut bytes = Vec::new();
    let mut header = AhrBlockHeader::new(1_000, 0);
    header.uncompressed_len = 64;
    header.compressed_len = compressed_len;
    header.record_count = 1;
    header.write_to(&mut bytes).expect("write a block header");
    bytes.extend_from_slice(&[0x5a; 64]);
    let path = write_file(dir, "crafted.ahr", &bytes);

    let mut outcomes = Vec::new();
    let mut judge = |what: &str, result: io::Result<()>| {
        if what == "keyframes::read_blocks_from" {
            // It checks a block's end against the file before it reads the
            // block, and stops at a block that does not fit: a torn tail.
            result.expect("keyframes stop at a block past the end of the file");
        } else {
            outcomes.push(refused(what, result));
        }
    };
    every_record_reader(&path, &mut judge);
    let len = std::fs::metadata(&path).expect("stat").len();
    let spans = AhrReader::new(&path).expect("open").block_spans(len).expect("block spans");
    assert!(
        spans.is_empty(),
        "a block past the end of the file is not complete"
    );
    let result = within_budget("read_payload", || {
        AhrSnapshotPayloadReader::new(&path).read_payload().map(drop)
    });
    outcomes.push(refused_anyhow("read_payload", result));
    outcomes.join(" ")
}

/// A block of one record whose header states `uncompressed_len = u32::MAX`.
fn block_uncompressed_len_refused(dir: &Path) -> String {
    let record = record_bytes(&Record::Data(RecData::new(1_100, 0, b"pty bytes".to_vec())));
    let bytes = block_with(&record, 1, |header| header.uncompressed_len = u32::MAX);
    let path = write_file(dir, "crafted.ahr", &bytes);

    let mut outcomes = Vec::new();
    every_record_reader(&path, &mut |what, result| {
        outcomes.push(refused(what, result))
    });
    let len = std::fs::metadata(&path).expect("stat").len();
    let spans = AhrReader::new(&path).expect("open").block_spans(len).expect("block spans");
    assert_eq!(spans.len(), 1, "the payload is all there");
    let result = within_budget("read_block_records", || {
        AhrReader::new(&path)?.read_block_records(&spans[0]).map(drop)
    });
    outcomes.push(refused("read_block_records", result));
    let result = within_budget("read_payload", || {
        AhrSnapshotPayloadReader::new(&path).read_payload().map(drop)
    });
    outcomes.push(refused_anyhow("read_payload", result));
    outcomes.join(" ")
}

/// A block of one record whose header states `record_count = u32::MAX`. Only
/// the block reader checks the count; the stream readers return the record.
fn block_record_count_refused(dir: &Path) -> String {
    let record = record_bytes(&Record::Data(RecData::new(1_100, 0, b"pty bytes".to_vec())));
    let path = write_file(dir, "crafted.ahr", &block(&record, u32::MAX));
    let records = AhrReader::new(&path).expect("open").read_all_records();
    assert_eq!(records.expect("the record is well formed").len(), 1);

    let len = std::fs::metadata(&path).expect("stat").len();
    let spans = AhrReader::new(&path).expect("open").block_spans(len).expect("block spans");
    assert_eq!(spans.len(), 1, "the payload is all there");
    let result = within_budget("read_block_records", || {
        AhrReader::new(&path)?.read_block_records(&spans[0]).map(drop)
    });
    refused("read_block_records", result)
}

/// 32 MiB of zeros, compressed to a few KiB.
fn bomb() -> Vec<u8> {
    let mut compressed = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 1 << 16, 1, 16);
        let zeros = vec![0u8; 1 << 20];
        for _ in 0..32 {
            writer.write_all(&zeros).expect("compress");
        }
    }
    compressed
}

/// A block stating a 13-byte segment whose payload decodes to 32 MiB.
fn bomb_block() -> Vec<u8> {
    let bomb = bomb();
    let mut bytes = Vec::new();
    let mut header = AhrBlockHeader::new(1_000, 0);
    header.uncompressed_len = 13;
    header.compressed_len = u32::try_from(bomb.len()).expect("a small bomb");
    header.record_count = 1;
    header.write_to(&mut bytes).expect("write a block header");
    bytes.extend_from_slice(&bomb);
    bytes
}

/// A block stating a 13-byte segment, and a compressed blob stating five
/// bytes, whose payloads both decode to 32 MiB.
fn decompression_bombs_refused(dir: &Path) -> String {
    let path = write_file(dir, "block-bomb.ahr", &bomb_block());
    let mut outcomes = Vec::new();
    every_record_reader(&path, &mut |what, result| {
        outcomes.push(refused(what, result))
    });

    let mut payload = block(&manifest_record(), 1);
    payload.extend_from_slice(&block(&compressed_blob(bomb(), 5), 1));
    let path = write_file(dir, "blob-bomb.ahr", &payload);
    let result = within_budget("read_payload", || {
        AhrSnapshotPayloadReader::new(&path).read_payload().map(drop)
    });
    outcomes.push(refused_anyhow("read_payload(blob)", result));
    outcomes.join(" ")
}

/// `AhrWriter::open_append` over a recording whose only block is crafted: it
/// refuses to append after the block, and leaves the file as it was (the
/// block is not a torn tail, which it may cut).
fn writer_reopen_refused(dir: &Path) -> String {
    let record = record_bytes(&Record::Data(RecData::new(1_100, 0, b"pty bytes".to_vec())));
    // The same block with zeros at the end of its payload. A crash's torn
    // final block looks like that and is cut away, but a length over the
    // format's limit is no crash's: the block is kept all the same.
    let mut zero_tail = block_with(&record, 1, |header| {
        header.uncompressed_len = u32::MAX;
        header.compressed_len += 16;
    });
    zero_tail.extend_from_slice(&[0; 16]);
    let bomb = bomb_block();
    assert_ne!(
        bomb.last(),
        Some(&0),
        "the bomb must not end in zeros, which read as a crash's torn tail"
    );
    let crafted = [
        (
            "reopen-uncompressed-len.ahr",
            block_with(&record, 1, |header| header.uncompressed_len = u32::MAX),
        ),
        ("reopen-uncompressed-len-zero-tail.ahr", zero_tail),
        ("reopen-bomb.ahr", bomb),
    ];
    let mut outcomes = Vec::new();
    for (name, bytes) in crafted {
        let path = write_file(dir, name, &bytes);
        let result = within_budget(name, || {
            AhrWriter::open_append(&path, WriterConfig::default()).map(drop)
        });
        outcomes.push(refused_anyhow(&format!("open_append({name})"), result));
        let after = std::fs::read(&path).expect("read the recording back");
        assert!(
            after == bytes,
            "{name}: a refused reopen changed the recording"
        );
    }
    outcomes.join(" ")
}

// ---------------------------------------------------------------------------
// The control
// ---------------------------------------------------------------------------

/// A stream of every record kind, then a snapshot payload, then a compressed
/// blob: every reader returns what was written.
fn valid_ahr_parses(dir: &Path) -> String {
    let path = dir.join("valid.ahr");
    let written = vec![
        Record::Data(RecData::new(100, 0, b"hello terminal\r\n".to_vec())),
        Record::Resize(RecResize::new(200, 100, 30)),
        Record::Input(RecInput::new(300, b"ls\r".to_vec())),
        Record::Mark(RecMark::new(400, 1, 2)),
        Record::Snapshot(RecSnapshot::new(
            500,
            7,
            16,
            Some(3),
            4,
            "label".to_string(),
        )),
        Record::AgentEvent(RecAgentEvent::new(
            600,
            0,
            EVENT_TAG_TOOL_EXECUTION,
            br#"{"type":"log","message":"ran ls"}"#.to_vec(),
        )),
        Record::Data(RecData::new(700, 16, vec![b'x'; 300 * 1024])),
    ];
    {
        let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create");
        for record in &written {
            writer.append_record(record.clone()).expect("append");
        }
        writer.finalize().expect("finalize");
    }
    let blob = SnapshotBlobPayload {
        algorithm: "b3".to_string(),
        hash: "abc123".to_string(),
        bytes: b"hello".to_vec(),
    };
    append_snapshot_payload(&path, &manifest(), vec![blob.clone()]).expect("append a payload");

    let records = AhrReader::new(&path).expect("open").read_all_records().expect("read");
    assert_eq!(
        records[..written.len()],
        written[..],
        "the records as written"
    );
    assert!(
        matches!(&records[written.len()..], [
            Record::SnapshotManifest(_),
            Record::SnapshotBlob(blob),
            Record::SnapshotIndex(index),
        ] if blob.bytes == b"hello" && index.entries.len() == 1),
        "the snapshot payload's records: {:?}",
        &records[written.len()..]
    );
    for record in &records {
        let bytes = record_bytes(record);
        let (parsed, consumed) = Record::parse_from_bytes(&bytes).expect("parse a record");
        assert_eq!((&parsed, consumed), (record, bytes.len()));
        assert_eq!(
            &Record::read_from(Cursor::new(&bytes)).expect("read a record"),
            record
        );
    }

    let len = std::fs::metadata(&path).expect("stat").len();
    let spans = AhrReader::new(&path).expect("open").block_spans(len).expect("spans");
    let mut by_block = Vec::new();
    for span in &spans {
        by_block
            .extend(AhrReader::new(&path).expect("open").read_block_records(span).expect("block"));
    }
    assert_eq!(by_block, records, "block by block, the same records");

    let events = AhrReader::new(&path).expect("open").read_all_events().expect("events");
    assert_eq!(
        events.len(),
        5,
        "data, resize, snapshot, agent event, data: {events:?}"
    );
    let data: usize = events
        .iter()
        .map(|event| match event {
            AhrEvent::Data { data, .. } => data.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(data, 16 + 300 * 1024, "the PTY bytes");
    let (_, keyframe_events, end) =
        keyframes::read_blocks_from(File::open(&path).expect("open"), 0).expect("keyframes");
    assert_eq!((keyframe_events.len(), end), (events.len(), len));
    let visited = AhrReader::new(&path)
        .expect("open")
        .visit_agent_event_records(|_, _, _, _| Ok(()))
        .expect("visit");
    assert_eq!(visited, 1, "one agent event");
    replay_ahr_file(&path).expect("replay");

    let payload = AhrSnapshotPayloadReader::new(&path)
        .read_payload()
        .expect("read the payload")
        .expect("a payload");
    assert_eq!(payload.manifest, manifest());
    assert_eq!(payload.blobs.get("abc123"), Some(&blob));
    assert!(payload.read_evidence.used_index);

    // A compressed blob, which no writer here produces but the format allows.
    let compressed_path = dir.join("compressed-blob.ahr");
    let raw = b"a compressed snapshot blob ".repeat(1000);
    let mut bytes = block(&manifest_record(), 1);
    bytes.extend_from_slice(&block(&compressed_blob(brotli(&raw), raw.len() as u64), 1));
    std::fs::write(&compressed_path, bytes).expect("write");
    let payload = AhrSnapshotPayloadReader::new(&compressed_path)
        .read_payload()
        .expect("read the compressed payload")
        .expect("a payload");
    assert_eq!(
        payload.blobs.get("abc123").map(|blob| &blob.bytes),
        Some(&raw)
    );
    assert!(!payload.read_evidence.used_index);

    format!(
        "{} records, {} events, {} blocks, payload blobs read",
        records.len(),
        events.len(),
        spans.len()
    )
}
