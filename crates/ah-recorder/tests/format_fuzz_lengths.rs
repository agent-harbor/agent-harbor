// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A seeded property test over the lengths and terminal sizes an AHR stream
//! states (specs/ah-agent-record.md §5.1.4): whatever they state, every reader
//! returns, without a panic, holding the heap to a budget that follows the
//! input and the format's limits, never the stated lengths.
//!
//! Each case takes a valid stream holding a block of every record kind,
//! changes one to three of its length fields, terminal sizes or block-header
//! lengths to a value drawn from the edges (0, 1, a limit, one past it, the
//! field's maximum) or at random, sometimes cuts the stream short, and runs
//! every reader over it. The first cases take each edge value in each field
//! once; the rest are drawn from a SplitMix64 generator.
//!
//! `AH_RECORDER_FUZZ_CASES` sets how many cases run (default 400) and
//! `AH_RECORDER_FUZZ_SEED` the seed (default below): a longer run is
//!
//! ```text
//! AH_RECORDER_FUZZ_CASES=100000 AH_RECORDER_FUZZ_SEED=7 \
//!   cargo test -p ah-recorder --test format_fuzz_lengths -- --nocapture
//! ```
//!
//! The case under way is written to the test's log before it runs, so a
//! process that aborts (the allocator refuses any allocation over 1 GiB, as a
//! host without that much memory would) leaves the seed and case that did it.

#[path = "common/capped_alloc.rs"]
mod capped_alloc;

use std::fs::File;
use std::io::{Cursor, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use ah_recorder::format::{EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecInput, RecMark, Record};
use ah_recorder::{
    AhrBlockHeader, AhrReader, AhrSnapshotPayloadReader, AhrWriter, RecData, RecResize,
    RecSnapshot, RecSnapshotBlob, RecSnapshotIndex, RecSnapshotManifest, SnapshotIndexEntry,
    WriterConfig, create_branch_points, keyframes, replay_ahr_file,
};
use capped_alloc::{heap_growth, set_live_ceiling};

/// The seed of a run that sets none.
const DEFAULT_SEED: u64 = 0x5eed_a4b1_d00d_0001;

/// How many cases a run that sets none runs.
const DEFAULT_CASES: u64 = 400;

/// The most any reader may grow the heap on one case: the largest terminal
/// the limits allow (1 Mi cells of 32 bytes, in a main and an alternate
/// grid: 64 MiB) with room for the readers' own buffers. The streams are a
/// few KiB, so a reader that allocated a stated length would pass it.
const HEAP_BUDGET: usize = 96 << 20;

/// SplitMix64 (<https://prng.di.unimi.it/splitmix64.c>): small, seedable and
/// the same on every platform, so a seed names a run.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A field of the stream a case may change: where it is and how wide.
#[derive(Clone, Copy, Debug)]
struct Field {
    name: &'static str,
    /// In the records segment, or in the block header.
    in_header: bool,
    offset: usize,
    width: usize,
}

/// The block header's lengths (specs/ah-agent-record.md §5.1.1).
const HEADER_FIELDS: [Field; 3] = [
    Field {
        name: "block uncompressed_len",
        in_header: true,
        offset: 24,
        width: 4,
    },
    Field {
        name: "block compressed_len",
        in_header: true,
        offset: 28,
        width: 4,
    },
    Field {
        name: "block record_count",
        in_header: true,
        offset: 32,
        width: 4,
    },
];

/// The values a case draws for a field of `width` bytes: the edges first.
fn edge_values(width: usize) -> Vec<u64> {
    let max = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (8 * width)) - 1
    };
    let mut values = vec![0, 1, 2, max, max - 1, max / 2 + 1];
    if width == 2 {
        // The terminal-size limits: 1024 rows, 4096 columns.
        values.extend([1024, 1025, 4096, 4097, 256, 257]);
    } else if width >= 4 {
        // The per-field limit, 1 GiB, and around it.
        values.extend([1 << 30, (1 << 30) + 1, (1 << 30) - 1, 1 << 20, 64 << 20]);
    }
    if width == 8 {
        values.extend([1 << 32, 1 << 40, 1 << 62]);
    }
    values.into_iter().filter(|value| *value <= max).collect()
}

/// A stream of one block holding every record kind, with the fields a case
/// may change, each at its place in the records segment.
struct Stream {
    segment: Vec<u8>,
    record_count: u32,
    fields: Vec<Field>,
}

fn record_bytes(record: &Record) -> Vec<u8> {
    let mut bytes = Vec::new();
    record.write_to(&mut bytes).expect("write a record");
    bytes
}

fn valid_stream() -> Stream {
    let index = RecSnapshotIndex::new(
        900,
        vec![SnapshotIndexEntry {
            hash: "abc123".to_string(),
            block_offset: 0,
            record_index: 7,
        }],
    );
    // Each record, and the fields within it, at their offsets from the
    // record's start (specs/ah-agent-record.md §5.1.2: a 12-byte header, then
    // the fields in the order written).
    let records: Vec<(Record, RecordFields)> = vec![
        (
            Record::Data(RecData::new(100, 0, b"hello terminal\r\n".to_vec())),
            vec![("DATA len", 20, 4)],
        ),
        (
            Record::Resize(RecResize::new(200, 80, 24)),
            vec![("RESIZE cols", 12, 2), ("RESIZE rows", 14, 2)],
        ),
        (
            Record::Input(RecInput::new(300, b"ls\r".to_vec())),
            vec![("INPUT len", 12, 4)],
        ),
        (Record::Mark(RecMark::new(400, 1, 2)), vec![]),
        (
            Record::Snapshot(RecSnapshot::new(
                500,
                7,
                16,
                Some(3),
                4,
                "label".to_string(),
            )),
            vec![("SNAPSHOT label_len", 36, 2)],
        ),
        (
            Record::AgentEvent(RecAgentEvent::new(
                600,
                0,
                EVENT_TAG_TOOL_EXECUTION,
                br#"{"type":"log"}"#.to_vec(),
            )),
            vec![("AGENT_EVENT payload_len", 17, 4)],
        ),
        (
            Record::SnapshotManifest(RecSnapshotManifest::new(700, b"{}".to_vec())),
            vec![("SNAPSHOT_MANIFEST len", 12, 4)],
        ),
        (
            Record::SnapshotBlob(RecSnapshotBlob::new(
                800,
                "b3".to_string(),
                "abc123".to_string(),
                false,
                5,
                5,
                b"hello".to_vec(),
            )),
            vec![
                ("SNAPSHOT_BLOB alg_len", 12, 1),
                ("SNAPSHOT_BLOB hash_len", 13, 2),
                ("SNAPSHOT_BLOB compressed", 15, 1),
                ("SNAPSHOT_BLOB compressed_size", 16, 8),
                ("SNAPSHOT_BLOB uncompressed_size", 24, 8),
            ],
        ),
        (
            Record::SnapshotIndex(index),
            vec![
                ("SNAPSHOT_INDEX count", 12, 4),
                ("SNAPSHOT_INDEX hash_len", 16, 2),
            ],
        ),
    ];
    let mut segment = Vec::new();
    let mut fields = Vec::new();
    for (record, record_fields) in &records {
        let start = segment.len();
        segment.extend_from_slice(&record_bytes(record));
        for &(name, offset, width) in record_fields {
            fields.push(Field {
                name,
                in_header: false,
                offset: start + offset,
                width,
            });
        }
    }
    Stream {
        segment,
        record_count: records.len() as u32,
        fields,
    }
}

fn read_field(bytes: &[u8], field: Field) -> u64 {
    let mut value = [0u8; 8];
    value[..field.width].copy_from_slice(&bytes[field.offset..field.offset + field.width]);
    u64::from_le_bytes(value)
}

fn write_field(bytes: &mut [u8], field: Field, value: u64) {
    bytes[field.offset..field.offset + field.width]
        .copy_from_slice(&value.to_le_bytes()[..field.width]);
}

fn brotli(bytes: &[u8]) -> Vec<u8> {
    let mut compressed = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, 5, 16);
        writer.write_all(bytes).expect("compress");
    }
    compressed
}

/// The stream as a file: `segment` compressed under an honest header, then
/// `header_changes` made to the header, then cut to `cut` bytes if given.
fn stream_bytes(
    segment: &[u8],
    record_count: u32,
    header_changes: &[(Field, u64)],
    cut: Option<usize>,
) -> Vec<u8> {
    let compressed = brotli(segment);
    let mut header = AhrBlockHeader::new(1_000, 0);
    header.uncompressed_len = segment.len() as u32;
    header.compressed_len = compressed.len() as u32;
    header.record_count = record_count;
    header.set_last_block(true);
    let mut bytes = Vec::new();
    header.write_to(&mut bytes).expect("write a block header");
    for &(field, value) in header_changes {
        write_field(&mut bytes, field, value);
    }
    bytes.extend_from_slice(&compressed);
    if let Some(cut) = cut {
        bytes.truncate(cut.min(bytes.len()));
    }
    bytes
}

/// One case: the changes made to the valid stream.
#[derive(Default)]
struct Case {
    changes: Vec<(&'static str, u64)>,
    cut: Option<usize>,
}

impl std::fmt::Display for Case {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (field, value) in &self.changes {
            write!(formatter, "{field}={value} ")?;
        }
        match self.cut {
            Some(cut) => write!(formatter, "cut to {cut} bytes"),
            None => write!(formatter, "whole"),
        }
    }
}

/// A reader run over a case: its name, and whether it read the stream.
type ReaderRun<'a> = (&'static str, Box<dyn Fn() -> bool + 'a>);

/// A record of the valid stream's fields: name, offset in the record, width.
type RecordFields = Vec<(&'static str, usize, usize)>;

/// Every reader over the stream at `path` (and the record parsers over its
/// segment): each must return, with no panic, within [`HEAP_BUDGET`].
fn read_every_way(path: &Path, segment: &[u8], case: &Case) {
    let runs: Vec<ReaderRun<'_>> = vec![
        (
            "read_all_records",
            Box::new(|| AhrReader::new(path).and_then(|mut r| r.read_all_records()).is_ok()),
        ),
        (
            "read_all_events",
            Box::new(|| AhrReader::new(path).and_then(|mut r| r.read_all_events()).is_ok()),
        ),
        (
            "visit_agent_event_records",
            Box::new(|| {
                AhrReader::new(path)
                    .and_then(|mut r| r.visit_agent_event_records(|_, _, _, _| Ok(())))
                    .is_ok()
            }),
        ),
        (
            "block_spans+read_block_records",
            Box::new(|| {
                let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                let Ok(spans) = AhrReader::new(path).and_then(|mut r| r.block_spans(len)) else {
                    return false;
                };
                spans.iter().all(|span| {
                    AhrReader::new(path).and_then(|mut r| r.read_block_records(span)).is_ok()
                })
            }),
        ),
        (
            "replay_ahr_file",
            Box::new(|| replay_ahr_file(path).is_ok()),
        ),
        // Replay into a terminal sized from the recording's resizes.
        (
            "create_branch_points",
            Box::new(|| create_branch_points(path, None).is_ok()),
        ),
        (
            "keyframes::build_keyframes",
            Box::new(|| {
                let Ok(events) = AhrReader::new(path).and_then(|mut r| r.read_all_events()) else {
                    return false;
                };
                !keyframes::build_keyframes(&events, 80, 24, 1, 1).keyframes.is_empty()
            }),
        ),
        (
            "keyframes::read_blocks_from",
            Box::new(|| {
                File::open(path).and_then(|file| keyframes::read_blocks_from(file, 0)).is_ok()
            }),
        ),
        (
            "read_payload",
            Box::new(|| AhrSnapshotPayloadReader::new(path).read_payload().is_ok()),
        ),
        (
            "Record::parse_from_bytes",
            Box::new(|| {
                let mut offset = 0;
                while offset < segment.len() {
                    match Record::parse_from_bytes(&segment[offset..]) {
                        Ok((_, consumed)) if consumed > 0 => offset += consumed,
                        _ => return false,
                    }
                }
                true
            }),
        ),
        (
            "Record::read_from",
            Box::new(|| {
                let mut cursor = Cursor::new(segment);
                while (cursor.position() as usize) < segment.len() {
                    if Record::read_from(&mut cursor).is_err() {
                        return false;
                    }
                }
                true
            }),
        ),
        (
            "AhrWriter::open_append",
            Box::new(|| {
                // On a copy: a reopen may cut a torn tail away.
                let copy = path.with_extension("reopen.ahr");
                std::fs::copy(path, &copy).expect("copy the stream");
                AhrWriter::open_append(&copy, WriterConfig::default()).is_ok()
            }),
        ),
    ];
    for (what, run) in runs {
        let (result, growth) = heap_growth(|| catch_unwind(AssertUnwindSafe(run)));
        assert!(result.is_ok(), "{what} panicked on {case}");
        assert!(
            growth <= HEAP_BUDGET,
            "{what} grew the heap {growth} bytes on {case}; the budget is {HEAP_BUDGET}"
        );
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

fn log_path() -> PathBuf {
    let logs = Path::new(env!("CARGO_TARGET_TMPDIR")).join("format_fuzz_lengths");
    std::fs::create_dir_all(&logs).expect("create the log directory");
    logs.join(format!("fuzz-{}.log", std::process::id()))
}

#[test]
fn format_fuzz_stated_lengths_and_sizes_never_panic_or_allocate_as_stated() {
    let seed = env_u64("AH_RECORDER_FUZZ_SEED", DEFAULT_SEED);
    let cases = env_u64("AH_RECORDER_FUZZ_CASES", DEFAULT_CASES);
    // A reader that sized anything from a stated length would pass this long
    // before it exhausted the host.
    set_live_ceiling(512 << 20);
    let log = log_path();
    let mut log_file = File::create(&log).expect("create the log");
    writeln!(log_file, "seed={seed:#x} cases={cases}").expect("log");

    let stream = valid_stream();
    let mut fields = stream.fields.clone();
    fields.extend(HEADER_FIELDS);
    // The field table is right: each field holds what the valid stream wrote.
    let honest = stream_bytes(&stream.segment, stream.record_count, &[], None);
    for field in &fields {
        let bytes = if field.in_header {
            &honest[..]
        } else {
            &stream.segment[..]
        };
        let expected = match field.name {
            "DATA len" => 16,
            "RESIZE cols" => 80,
            "RESIZE rows" => 24,
            "INPUT len" => 3,
            "SNAPSHOT label_len" => 5,
            "AGENT_EVENT payload_len" => 14,
            "SNAPSHOT_MANIFEST len" => 2,
            "SNAPSHOT_BLOB alg_len" => 2,
            "SNAPSHOT_BLOB hash_len" | "SNAPSHOT_INDEX hash_len" => 6,
            "SNAPSHOT_BLOB compressed" => 0,
            "SNAPSHOT_BLOB compressed_size" | "SNAPSHOT_BLOB uncompressed_size" => 5,
            "SNAPSHOT_INDEX count" => 1,
            "block uncompressed_len" => stream.segment.len() as u64,
            // The header is 44 bytes on the wire (its `header_len` says 48).
            "block compressed_len" => (honest.len() - 44) as u64,
            "block record_count" => u64::from(stream.record_count),
            other => panic!("no expected value for {other}"),
        };
        assert_eq!(
            read_field(bytes, *field),
            expected,
            "{} is where the table says",
            field.name
        );
    }

    // Each edge value in each field once, then cases drawn at random.
    let mut planned: Vec<Vec<(Field, u64)>> = Vec::new();
    for field in &fields {
        for value in edge_values(field.width) {
            planned.push(vec![(*field, value)]);
        }
    }
    // Both terminal axes at once: the sizes whose axes pass and whose cells
    // do not, and the largest that pass.
    let cols = fields.iter().find(|f| f.name == "RESIZE cols").copied().expect("cols");
    let rows = fields.iter().find(|f| f.name == "RESIZE rows").copied().expect("rows");
    for (c, r) in [
        (4096, 1024),
        (1024, 1024),
        (4096, 256),
        (2048, 513),
        (0, 0),
        (65535, 65535),
    ] {
        planned.push(vec![(cols, c), (rows, r)]);
    }

    let mut random = SplitMix64(seed);
    let total = planned.len() as u64 + cases;
    let dir = tempfile::tempdir().expect("a temporary directory");
    for number in 0..total {
        let (changes, cut) = match planned.get(number as usize) {
            Some(changes) => (changes.clone(), None),
            None => {
                let mut changes = Vec::new();
                for _ in 0..=random.below(3) {
                    let field = fields[random.below(fields.len() as u64) as usize];
                    let edges = edge_values(field.width);
                    let value = if random.below(3) == 0 {
                        let max = if field.width == 8 {
                            u64::MAX
                        } else {
                            (1 << (8 * field.width)) - 1
                        };
                        random.next() & max
                    } else {
                        edges[random.below(edges.len() as u64) as usize]
                    };
                    changes.push((field, value));
                }
                let cut =
                    (random.below(8) == 0).then(|| random.below(honest.len() as u64 + 1) as usize);
                (changes, cut)
            }
        };
        let case = Case {
            changes: changes.iter().map(|(field, value)| (field.name, *value)).collect(),
            cut,
        };
        writeln!(log_file, "case {number}: {case}").expect("log");
        log_file.flush().expect("log");

        let mut segment = stream.segment.clone();
        let mut header_changes = Vec::new();
        for (field, value) in &changes {
            if field.in_header {
                header_changes.push((*field, *value));
            } else {
                write_field(&mut segment, *field, *value);
            }
        }
        let path = dir.path().join(format!("case-{number}.ahr"));
        std::fs::write(
            &path,
            stream_bytes(&segment, stream.record_count, &header_changes, cut),
        )
        .expect("write the case");
        let outcome = catch_unwind(AssertUnwindSafe(|| read_every_way(&path, &segment, &case)));
        if let Err(panic) = outcome {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            writeln!(log_file, "FAILED: {message}").expect("log");
            let size = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
            panic!(
                "fuzz case {number} (seed {seed:#x}) failed: {message}; full log: {} ({size} bytes)",
                log.display()
            );
        }
        let _ = std::fs::remove_file(&path);
    }
    writeln!(log_file, "passed {total} cases").expect("log");
}
