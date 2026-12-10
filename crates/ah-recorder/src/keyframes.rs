// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal keyframes: the screen as it was every few seconds of a recording,
//! so a seek replays from the nearest keyframe before the target time, never
//! from the start (specs/WebUI-Task-Details-Page.md TDP-AREQ7, "the timeline
//! scrubs the TUI").
//!
//! The index is built once per recording ([`build_keyframes`]): one pass over
//! the PTY output through a `vt100` model, with a keyframe at the start and
//! then whenever [`KEYFRAME_INTERVAL_NS`] of recording time or
//! [`KEYFRAME_INTERVAL_BYTES`] of output passed since the last one. A
//! keyframe holds the bytes that repaint its screen ([`Keyframe::screen`]) and
//! the PTY byte offset it stands for: every output byte before it is in the
//! screen, every byte from it on is not.
//!
//! Serving a seek needs the keyframe and the output after it. The AHR file is
//! a sequence of independent Brotli blocks, each headed by the time and PTY
//! byte offset of its first record (specs/ah-agent-record.md § the AHR
//! layout): [`index_blocks`] reads the headers only (no decompression), and
//! [`read_output_between`] seeks to the last block that starts at or before
//! the keyframe and decodes forward from there, never from the start of the
//! file. The planned frame-index footer (§ Future Extensions) would make
//! `index_blocks` a single read.

use std::io::{self, Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};

use crate::ahr_events::AhrEvent;
use crate::format::{AhrBlockHeader, DecodeBudget};
use crate::reader::AhrReader;

/// A keyframe every 2 s of recording time …
pub const KEYFRAME_INTERVAL_NS: u64 = 2_000_000_000;
/// … or every 64 KB of output, whichever comes first.
pub const KEYFRAME_INTERVAL_BYTES: u64 = 64 * 1024;

/// One keyframe of a recording's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Keyframe {
    /// Its position in the index.
    pub index: usize,
    /// Recording time (wall clock, ns) of the keyframe: the output before it is in the screen.
    pub ts_ns: u64,
    /// The PTY byte offset it stands for.
    pub byte_off: u64,
    pub cols: u16,
    pub rows: u16,
    /// The bytes that repaint the screen on a reset terminal of `cols`×`rows`.
    pub screen: String,
}

/// A recording's keyframes, in time order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyframeIndex {
    pub interval_ns: u64,
    pub interval_bytes: u64,
    pub keyframes: Vec<Keyframe>,
}

impl KeyframeIndex {
    /// The last keyframe at or before `ts_ns` (the first when `ts_ns` precedes them all).
    pub fn at(&self, ts_ns: u64) -> Option<&Keyframe> {
        let after = self.keyframes.partition_point(|keyframe| keyframe.ts_ns <= ts_ns);
        self.keyframes.get(after.saturating_sub(1))
    }
}

/// A terminal model without scrollback: a keyframe is the screen.
struct Screen {
    parser: vt100::Parser,
}

impl Screen {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vt100::Parser::new(rows.max(1), cols.max(1), 0),
        }
    }

    fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (cols, rows)
    }

    fn repaint(&self) -> String {
        let screen = self.parser.screen();
        let mut out = Vec::with_capacity(8 * 1024);
        out.extend_from_slice(b"\x1bc");
        if screen.alternate_screen() {
            out.extend_from_slice(b"\x1b[?1049h");
        }
        out.extend_from_slice(&screen.contents_formatted());
        out.extend_from_slice(&screen.input_mode_formatted());
        out.extend_from_slice(&screen.cursor_state_formatted());
        out.extend_from_slice(&screen.attributes_formatted());
        String::from_utf8_lossy(&out).into_owned()
    }
}

/// Builds a recording's keyframe index incrementally: [`KeyframeBuilder::feed`]
/// takes the events in replay order as they arrive, so the index of a growing
/// (live) recording is extended from its last indexed block instead of being
/// rebuilt from the start on every request.
pub struct KeyframeBuilder {
    screen: Screen,
    index: KeyframeIndex,
    /// The time and byte offset of the last keyframe.
    last: Option<(u64, u64)>,
}

impl KeyframeBuilder {
    /// `cols`×`rows` is the terminal's size before its first resize.
    pub fn new(cols: u16, rows: u16, interval_ns: u64, interval_bytes: u64) -> Self {
        Self {
            screen: Screen::new(cols, rows),
            index: KeyframeIndex {
                interval_ns,
                interval_bytes,
                keyframes: Vec::new(),
            },
            last: None,
        }
    }

    /// Feeds the next events (in logical replay order).
    pub fn feed<'a>(&mut self, events: impl IntoIterator<Item = &'a AhrEvent>) {
        for event in events {
            match event {
                // A size no recording may state (specs/ah-agent-record.md
                // §5.1.4) is skipped, as a zero one always was: readers refuse
                // it, and events built in memory are not checked otherwise.
                AhrEvent::Resize { cols, rows, .. }
                    if crate::format::check_terminal_size(*cols, *rows).is_ok() =>
                {
                    self.screen.parser.screen_mut().set_size(*rows, *cols);
                }
                AhrEvent::Data {
                    ts_ns,
                    start_byte_off,
                    data,
                } => {
                    let due = match self.last {
                        None => true,
                        Some((last_ts, last_off)) => {
                            ts_ns.saturating_sub(last_ts) >= self.index.interval_ns
                                || start_byte_off.saturating_sub(last_off)
                                    >= self.index.interval_bytes
                        }
                    };
                    if due {
                        let (cols, rows) = self.screen.size();
                        self.index.keyframes.push(Keyframe {
                            index: self.index.keyframes.len(),
                            ts_ns: *ts_ns,
                            byte_off: *start_byte_off,
                            cols,
                            rows,
                            screen: self.screen.repaint(),
                        });
                        self.last = Some((*ts_ns, *start_byte_off));
                    }
                    self.screen.parser.process(data);
                }
                _ => {}
            }
        }
    }

    /// The index so far.
    pub fn index(&self) -> &KeyframeIndex {
        &self.index
    }

    /// The index.
    pub fn into_index(self) -> KeyframeIndex {
        self.index
    }

    /// The bytes the index holds (its screens), for a cache's budget.
    pub fn approx_bytes(&self) -> usize {
        self.index
            .keyframes
            .iter()
            .map(|keyframe| keyframe.screen.len() + 64)
            .sum::<usize>()
            + usize::from(self.screen.size().0) * usize::from(self.screen.size().1) * 16
    }
}

/// Builds the keyframe index of a recording's events (in logical replay order).
/// `cols`×`rows` is the terminal's size before its first resize.
pub fn build_keyframes(
    events: &[AhrEvent],
    cols: u16,
    rows: u16,
    interval_ns: u64,
    interval_bytes: u64,
) -> KeyframeIndex {
    let mut builder = KeyframeBuilder::new(cols, rows, interval_ns, interval_bytes);
    builder.feed(events);
    builder.into_index()
}

/// The complete blocks of an (unsealed) AHR stream from the block that starts
/// at `file_off`, decoded: their index entries, their events in file order,
/// and the offset just after the last complete block (where the next read
/// starts). A block still being written (its payload shorter than its header
/// says) ends the read and is left for the next one.
pub fn read_blocks_from<R: Read + Seek>(
    mut file: R,
    file_off: u64,
) -> io::Result<(Vec<BlockIndexEntry>, Vec<AhrEvent>, u64)> {
    let file_len = file.seek(SeekFrom::End(0))?;
    let mut blocks = Vec::new();
    let mut events = Vec::new();
    let mut at = file_off;
    // One budget for every block this read decodes, as one reader of the
    // stream would have (specs/ah-agent-record.md §5.1.4).
    let mut budget = DecodeBudget::recording();
    while at < file_len {
        file.seek(SeekFrom::Start(at))?;
        let header = match AhrBlockHeader::read_from(&mut file) {
            Ok(header) => header,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        };
        let end = file.stream_position()? + u64::from(header.compressed_len);
        if end > file_len {
            break;
        }
        let mut bytes = vec![0u8; (end - at) as usize];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut bytes)?;
        let mut reader = AhrReader::from_reader(io::Cursor::new(bytes));
        if let Some(block_events) = reader.read_block_within(&mut budget)? {
            events.extend(block_events);
        }
        blocks.push(BlockIndexEntry {
            file_off: at,
            start_ts_ns: header.start_ts_ns,
            start_byte_off: header.start_byte_off,
        });
        at = end;
    }
    Ok((blocks, events, at))
}

/// Where a block of an AHR file starts, from its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockIndexEntry {
    /// The header's offset in the file.
    pub file_off: u64,
    pub start_ts_ns: u64,
    pub start_byte_off: u64,
}

/// The blocks of an (unsealed) AHR stream: their headers only, skipping the
/// compressed payloads.
pub fn index_blocks<R: Read + Seek>(mut file: R) -> io::Result<Vec<BlockIndexEntry>> {
    let mut blocks = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    loop {
        let file_off = file.stream_position()?;
        let header = match AhrBlockHeader::read_from(&mut file) {
            Ok(header) => header,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        };
        blocks.push(BlockIndexEntry {
            file_off,
            start_ts_ns: header.start_ts_ns,
            start_byte_off: header.start_byte_off,
        });
        file.seek(SeekFrom::Current(i64::from(header.compressed_len)))?;
    }
    Ok(blocks)
}

/// The PTY output and resizes from byte `from_byte` (a keyframe's offset) up
/// to `until_ts_ns`, decoded from the last block that starts at or before
/// `from_byte`. Returns the events in file order.
pub fn read_output_between<R: Read + Seek>(
    mut file: R,
    blocks: &[BlockIndexEntry],
    from_byte: u64,
    until_ts_ns: u64,
) -> io::Result<Vec<AhrEvent>> {
    let first = blocks
        .partition_point(|block| block.start_byte_off <= from_byte)
        .saturating_sub(1);
    let Some(start) = blocks.get(first) else {
        return Ok(Vec::new());
    };
    file.seek(SeekFrom::Start(start.file_off))?;
    let mut reader = AhrReader::from_reader(file);
    let mut out = Vec::new();
    'blocks: while let Some(events) = reader.read_next_block()? {
        for event in events {
            match &event {
                AhrEvent::Data {
                    ts_ns,
                    start_byte_off,
                    data,
                } => {
                    if *ts_ns > until_ts_ns {
                        break 'blocks;
                    }
                    if start_byte_off + data.len() as u64 <= from_byte {
                        continue;
                    }
                    out.push(event);
                }
                AhrEvent::Resize { ts_ns, .. } => {
                    if *ts_ns > until_ts_ns {
                        break 'blocks;
                    }
                    out.push(event);
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(ts_s: f64, off: u64, text: &str) -> AhrEvent {
        AhrEvent::Data {
            ts_ns: (ts_s * 1e9) as u64,
            start_byte_off: off,
            data: text.as_bytes().to_vec(),
        }
    }

    /// A line every half second for a minute: a keyframe every 2 s.
    fn session() -> Vec<AhrEvent> {
        let mut events = vec![AhrEvent::Resize {
            ts_ns: 0,
            cols: 40,
            rows: 5,
        }];
        let mut off = 0;
        for i in 0..120 {
            let line = format!("line {i}\r\n");
            events.push(data(1.0 + i as f64 * 0.5, off, &line));
            off += line.len() as u64;
        }
        events
    }

    #[test]
    fn a_keyframe_every_two_seconds_and_its_screen_is_the_output_before_it() {
        let index = build_keyframes(
            &session(),
            80,
            24,
            KEYFRAME_INTERVAL_NS,
            KEYFRAME_INTERVAL_BYTES,
        );
        assert_eq!(index.keyframes.len(), 30);
        let keyframe = index.at(21_200_000_000).unwrap();
        assert_eq!(keyframe.ts_ns, 21_000_000_000);
        assert_eq!((keyframe.cols, keyframe.rows), (40, 5));
        // Lines 0..=39 were written before t = 21 s; the 5-row screen shows the last four.
        let mut check = vt100::Parser::new(5, 40, 0);
        check.process(keyframe.screen.as_bytes());
        let contents = check.screen().contents();
        assert!(contents.contains("line 39"), "{contents}");
        assert!(!contents.contains("line 40"), "{contents}");
    }

    #[test]
    fn an_index_fed_in_parts_is_the_index_built_at_once() {
        let events = session();
        let whole = build_keyframes(
            &events,
            80,
            24,
            KEYFRAME_INTERVAL_NS,
            KEYFRAME_INTERVAL_BYTES,
        );
        let mut builder =
            KeyframeBuilder::new(80, 24, KEYFRAME_INTERVAL_NS, KEYFRAME_INTERVAL_BYTES);
        for part in events.chunks(7) {
            builder.feed(part);
        }
        assert_eq!(builder.index(), &whole);
        assert!(builder.approx_bytes() > 0);
    }

    #[test]
    fn a_growing_recording_is_read_from_its_last_complete_block() {
        use crate::format::{RecData, Record};
        use crate::writer::{AhrWriter, WriterConfig};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec.ahr");
        {
            let config = WriterConfig::default().with_max_block_size(256);
            let mut writer = AhrWriter::create(&path, config).unwrap();
            let mut off = 0u64;
            for i in 0..200u64 {
                let line = format!("line {i}\r\n");
                writer
                    .append_record(Record::Data(RecData::new(
                        1_000_000_000 + i * 500_000_000,
                        off,
                        line.as_bytes().to_vec(),
                    )))
                    .unwrap();
                off += line.len() as u64;
            }
            writer.finalize().unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        let blocks = index_blocks(std::io::Cursor::new(&bytes)).unwrap();
        assert!(blocks.len() > 4);
        // The file as it was mid-write: three whole blocks and half of the fourth.
        let cut = (blocks[3].file_off + blocks[4].file_off) / 2;
        let (first, early, next) =
            read_blocks_from(std::io::Cursor::new(&bytes[..cut as usize]), 0).unwrap();
        assert_eq!(first, blocks[..3].to_vec());
        assert_eq!(next, blocks[3].file_off);
        // Then the rest, from where the first read stopped.
        let (rest, late, end) = read_blocks_from(std::io::Cursor::new(&bytes), next).unwrap();
        assert_eq!(rest, blocks[3..].to_vec());
        assert_eq!(end, bytes.len() as u64);
        let all = AhrReader::new(&path).unwrap().read_all_events().unwrap();
        let offsets = |events: &[AhrEvent]| -> Vec<(u64, usize)> {
            events
                .iter()
                .filter_map(|event| match event {
                    AhrEvent::Data {
                        start_byte_off,
                        data,
                        ..
                    } => Some((*start_byte_off, data.len())),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(offsets(&[early, late].concat()), offsets(&all));
    }

    #[test]
    fn a_burst_of_output_takes_a_keyframe_every_64_kb() {
        let chunk = "x".repeat(16 * 1024);
        let events: Vec<AhrEvent> =
            (0..16).map(|i| data(1.0, i * chunk.len() as u64, &chunk)).collect();
        let index = build_keyframes(
            &events,
            80,
            24,
            KEYFRAME_INTERVAL_NS,
            KEYFRAME_INTERVAL_BYTES,
        );
        assert_eq!(
            index.keyframes.iter().map(|k| k.byte_off).collect::<Vec<_>>(),
            vec![0, 65536, 131072, 196608]
        );
    }

    #[test]
    fn the_output_after_a_keyframe_is_read_from_its_block() {
        use crate::format::{RecData, Record};
        use crate::writer::{AhrWriter, WriterConfig};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec.ahr");
        {
            let config = WriterConfig::default().with_max_block_size(256);
            let mut writer = AhrWriter::create(&path, config).unwrap();
            let mut off = 0u64;
            for i in 0..200u64 {
                let line = format!("line {i}\r\n");
                let ts = 1_000_000_000 + i * 500_000_000;
                writer
                    .append_record(Record::Data(RecData::new(
                        ts,
                        off,
                        line.as_bytes().to_vec(),
                    )))
                    .unwrap();
                off += line.len() as u64;
            }
            writer.finalize().unwrap();
        }
        let blocks = index_blocks(std::fs::File::open(&path).unwrap()).unwrap();
        assert!(blocks.len() > 4, "{} blocks", blocks.len());
        let events = AhrReader::new(&path).unwrap().read_all_events().unwrap();
        let index = build_keyframes(
            &events,
            40,
            5,
            KEYFRAME_INTERVAL_NS,
            KEYFRAME_INTERVAL_BYTES,
        );
        let target = 61_200_000_000;
        let keyframe = index.at(target).unwrap();
        let after = read_output_between(
            std::fs::File::open(&path).unwrap(),
            &blocks,
            keyframe.byte_off,
            target,
        )
        .unwrap();
        // The keyframe's screen plus the output after it is the screen at the target.
        let mut seeked = vt100::Parser::new(5, 40, 0);
        seeked.process(keyframe.screen.as_bytes());
        for event in &after {
            if let AhrEvent::Data {
                start_byte_off,
                data,
                ..
            } = event
            {
                let skip = keyframe.byte_off.saturating_sub(*start_byte_off) as usize;
                seeked.process(&data[skip.min(data.len())..]);
            }
        }
        let mut full = vt100::Parser::new(5, 40, 0);
        for event in &events {
            if let AhrEvent::Data { ts_ns, data, .. } = event {
                if *ts_ns <= target {
                    full.process(data);
                }
            }
        }
        assert_eq!(seeked.screen().contents(), full.screen().contents());
        assert!(full.screen().contents().contains("line 120"));
    }
}
