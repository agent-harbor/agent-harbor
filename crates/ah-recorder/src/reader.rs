// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AHR file reader for replay functionality
//
// Reads compressed AHR blocks, decompresses them, and yields individual records
// for replay or analysis.

use crate::format::{
    AHR_VERSION, AhrBlockHeader, DecodeBudget, REC_AGENT_EVENT, REC_HEADER_WIRE_LEN, RecHeader,
    Record, counted_list, decompress_block_segment, push_counted, read_stated,
};
use byteorder::{ByteOrder, LittleEndian};
// use byteorder::{LittleEndian, ReadBytesExt}; // Unused
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use crate::ahr_events::*;

/// AHR reader that decompresses blocks and yields records.
///
/// Generic over the byte source `R`. The default `BufReader<File>` is the
/// legacy file reader ([`AhrReader::new`]); the SDS4 sealed-recording path
/// ([`crate::recording_seal::open_recording`]) decrypts an `AHRE` envelope in
/// memory and hands the inner `AHRC` stream back as `AhrReader<Cursor<Vec<u8>>>`,
/// so every reader method below is shared by both.
pub struct AhrReader<R = BufReader<File>> {
    file: R,
    /// What this reader may still decode, across every call it serves
    /// (specs/ah-agent-record.md §5.1.4): [`DecodeBudget::recording`] unless
    /// [`AhrReader::with_decode_budget`] sets another. Each block it decodes
    /// is charged [`crate::format::BLOCK_DECODE_COPIES`] times its decoded
    /// length, so a crafted file cannot make one reader, or one caller that
    /// reads it block by block, decode more than the budget allows.
    budget: DecodeBudget,
}

impl AhrReader<BufReader<File>> {
    /// Create a new AHR reader for the given file path
    pub fn new<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path)?;
        let file = BufReader::new(file);
        Ok(Self::from_reader(file))
    }
}

impl<R: Read> AhrReader<R> {
    /// Create an AHR reader over an arbitrary byte source already positioned at
    /// the start of an `AHRC` block stream (e.g. an in-memory `Cursor` of an
    /// unsealed recording). Legacy file reads use [`AhrReader::new`].
    pub fn from_reader(reader: R) -> Self {
        Self {
            file: reader,
            budget: DecodeBudget::recording(),
        }
    }

    /// This reader with a decode budget of `limit` bytes in all, across
    /// every call it serves, in place of the default
    /// ([`DecodeBudget::recording`]): lower for a caller that reads
    /// recordings it cannot trust, higher for one that must read a recording
    /// whose blocks decode to more than the default allows. A read that
    /// would decode more is refused with
    /// [`crate::format::AhrLengthError::OverBudget`] before it decodes the
    /// block that would pass the budget.
    pub fn with_decode_budget(mut self, limit: u64) -> Self {
        self.budget = DecodeBudget::new(limit);
        self
    }

    /// Runs `read` against this reader's running budget, and keeps what it
    /// charged, also when it fails.
    fn charged<T>(
        &mut self,
        read: impl FnOnce(&mut Self, &mut DecodeBudget) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut budget = self.budget;
        let result = read(self, &mut budget);
        self.budget = budget;
        result
    }

    /// Read all timeline events from the AHR file in physical file order.
    ///
    /// Snapshot records may be appended after PTY data that follows their
    /// `pty_byte_offset`. Consumers reconstructing terminal state must use
    /// [`crate::replay_ahr_file`] or pass these events to
    /// [`crate::replay_ahr_events`] to obtain logical PTY replay order.
    pub fn read_all_events(&mut self) -> io::Result<Vec<AhrEvent>> {
        self.charged(|reader, budget| {
            let mut events = Vec::new();
            while let Some(block_events) = reader.read_block_within(budget)? {
                events.extend(block_events);
            }
            Ok(events)
        })
    }

    /// Read all raw records from the AHR file in file order.
    ///
    /// Unlike [`read_all_events`], this does NOT convert records to the
    /// higher-level `AhrEvent` model — every record (including snapshot
    /// blobs, manifests, marks, …) is returned verbatim. This is the
    /// shape SC8's in-VM uploader uses to forward records to the host
    /// over `POST /api/v1/sessions/{id}/recording/append`.
    pub fn read_all_records(&mut self) -> io::Result<Vec<Record>> {
        self.charged(|reader, budget| {
            let mut records = Vec::new();
            loop {
                match reader.read_block_header() {
                    Ok(header) => {
                        let decompressed = reader.read_block_payload(&header, budget)?;
                        let mut offset = 0;
                        while offset < decompressed.len() {
                            let (record, consumed) =
                                Record::parse_from_bytes(&decompressed[offset..])?;
                            offset += consumed;
                            records.push(record);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e),
                }
            }
            Ok(records)
        })
    }

    /// Visit `REC_AGENT_EVENT` records without materializing unrelated
    /// high-level replay events.
    ///
    /// The callback receives a payload slice borrowed from the current
    /// decompressed block. Callers that only need a subset of agent events can
    /// inspect `event_kind_tag` before deserializing JSON, avoiding expensive
    /// reconstruction of large tool/log payloads.
    pub fn visit_agent_event_records(
        &mut self,
        mut visit: impl FnMut(u64, u32, u8, &[u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        self.charged(|reader, budget| {
            let mut count = 0;
            loop {
                match reader.read_block_header() {
                    Ok(header) => {
                        let decompressed = reader.read_block_payload(&header, budget)?;
                        count +=
                            reader.visit_agent_event_records_in_block(&decompressed, &mut visit)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e),
                }
            }
            Ok(count)
        })
    }

    /// Read the next block and return all events from it. The block is
    /// charged to this reader's running budget, as every block before it: a
    /// caller that follows a growing recording block by block is held to one
    /// budget for all of them.
    pub fn read_next_block(&mut self) -> io::Result<Option<Vec<AhrEvent>>> {
        self.charged(|reader, budget| reader.read_block_within(budget))
    }

    /// The next block's events, its decode charged to `budget`.
    pub(crate) fn read_block_within(
        &mut self,
        budget: &mut DecodeBudget,
    ) -> io::Result<Option<Vec<AhrEvent>>> {
        // Try to read the next block header
        match self.read_block_header() {
            Ok(header) => {
                let events = self.read_block_events(&header, budget)?;
                Ok(Some(events))
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                // End of file reached
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Read a single block header
    fn read_block_header(&mut self) -> io::Result<AhrBlockHeader> {
        AhrBlockHeader::read_from(&mut self.file)
    }

    /// Read all events from a block given its header
    fn read_block_events(
        &mut self,
        header: &AhrBlockHeader,
        budget: &mut DecodeBudget,
    ) -> io::Result<Vec<AhrEvent>> {
        let decompressed = self.read_block_payload(header, budget)?;
        self.parse_records(&decompressed)
    }

    /// The Records Segment of the block whose `header` was just read: its
    /// payload read and decoded within the lengths the header states. Memory
    /// follows the bytes the file holds and the decoder produces, not the
    /// header ([`read_stated`], [`decompress_block_segment`]): a header the file
    /// does not back is an error, never an allocation of what it states. The
    /// decode is charged to `budget` before it starts.
    fn read_block_payload(
        &mut self,
        header: &AhrBlockHeader,
        budget: &mut DecodeBudget,
    ) -> io::Result<Vec<u8>> {
        let compressed = read_stated(
            &mut self.file,
            "block compressed_len",
            u64::from(header.compressed_len),
        )?;
        self.decompress_block(&compressed, header.uncompressed_len, budget)
    }

    fn visit_agent_event_records_in_block(
        &self,
        data: &[u8],
        visit: &mut impl FnMut(u64, u32, u8, &[u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        let mut count = 0;
        let mut offset = 0;

        while offset < data.len() {
            let record_start = offset;
            let mut cursor = Cursor::new(&data[offset..]);
            let header = RecHeader::read_from(&mut cursor)?;
            offset += cursor.position() as usize;

            if header.tag != REC_AGENT_EVENT {
                let (_, consumed) = Record::parse_from_bytes(&data[record_start..])?;
                if consumed == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "record parser consumed zero bytes",
                    ));
                }
                offset = record_start + consumed;
                continue;
            }

            let fixed_len = 4 + 1 + 4;
            let fixed_end = offset.checked_add(fixed_len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "agent event header overflow")
            })?;
            if fixed_end > data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated agent event fixed fields",
                ));
            }

            let event_idx = LittleEndian::read_u32(&data[offset..offset + 4]);
            let event_kind_tag = data[offset + 4];
            let payload_len = LittleEndian::read_u32(&data[offset + 5..offset + 9]) as usize;
            let payload_start = fixed_end;
            let payload_end = payload_start.checked_add(payload_len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "agent event payload overflow")
            })?;
            if payload_end > data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated agent event payload",
                ));
            }

            visit(
                header.ts_ns,
                event_idx,
                event_kind_tag,
                &data[payload_start..payload_end],
            )?;
            count += 1;
            offset = payload_end;
        }

        Ok(count)
    }

    /// Decode a block's payload to the `uncompressed_len` bytes its header
    /// states, and no further, charged to `budget` for the segment and the
    /// records parsed from it ([`decompress_block_segment`]).
    fn decompress_block(
        &self,
        compressed: &[u8],
        uncompressed_len: u32,
        budget: &mut DecodeBudget,
    ) -> io::Result<Vec<u8>> {
        #[cfg(test)]
        DECOMPRESSED_BLOCKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        decompress_block_segment(compressed, u64::from(uncompressed_len), budget)
    }

    /// Parse records from decompressed block data
    fn parse_records(&self, data: &[u8]) -> io::Result<Vec<AhrEvent>> {
        let mut events = Vec::new();
        let mut offset = 0;

        while offset < data.len() {
            let (record, consumed) = Record::parse_from_bytes(&data[offset..])?;
            offset += consumed;

            let event = match record {
                Record::Data(rec) => AhrEvent::Data {
                    ts_ns: rec.header.ts_ns,
                    start_byte_off: rec.start_byte_off,
                    data: rec.bytes,
                },
                Record::Resize(rec) => AhrEvent::Resize {
                    ts_ns: rec.header.ts_ns,
                    cols: rec.cols,
                    rows: rec.rows,
                },
                Record::Snapshot(rec) => {
                    // Extract the expected event index before moving rec fields
                    let expected_event_idx = rec.expected_event_index();
                    let has_expected_event = rec.has_expected_event();

                    let mut snapshot = AhrSnapshot::new(rec.header.ts_ns)
                        .with_pty_byte_offset(rec.anchor_byte)
                        .with_snapshot_id(rec.snapshot_id);

                    // Set label if present
                    if !rec.label.is_empty() {
                        snapshot = snapshot.with_label(rec.label);
                    }

                    // Set expected event index if present
                    if let Some(idx) = expected_event_idx {
                        snapshot = snapshot.with_expected_event(idx);
                    }

                    // Set observed event index (always present in newer files)
                    if rec.observed_event_idx > 0 || has_expected_event {
                        snapshot = snapshot.with_observed_event(rec.observed_event_idx);
                    }

                    AhrEvent::Snapshot(snapshot)
                }
                Record::AgentEvent(agent_event) => AhrEvent::AgentEvent {
                    ts_ns: agent_event.header.ts_ns,
                    event_idx: agent_event.event_idx,
                    event_kind_tag: agent_event.event_kind_tag,
                    payload: agent_event.payload,
                },
                Record::Input(_)
                | Record::Mark(_)
                | Record::SnapshotManifest(_)
                | Record::SnapshotBlob(_)
                | Record::SnapshotIndex(_) => {
                    // Skip non-timeline records for replay/event views.
                    continue;
                }
            };

            events.push(event);
        }

        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecData};
    use crate::writer::{AhrWriter, WriterConfig};
    use tempfile::NamedTempFile;

    /// Verifies AhrReader can be created from a valid file path.
    #[test]
    fn test_ahr_reader_creation() {
        let temp_file = NamedTempFile::new().unwrap();
        let reader = AhrReader::new(temp_file.path());
        assert!(reader.is_ok());
    }

    /// Verifies AhrReader returns empty events for an empty file.
    #[test]
    fn test_empty_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let mut reader = AhrReader::new(temp_file.path()).unwrap();

        let events = reader.read_all_events();
        assert!(events.is_ok());
        assert_eq!(events.unwrap().len(), 0);
    }

    #[test]
    fn visit_agent_event_records_borrows_payloads_and_skips_non_agent_records() {
        let temp_file = NamedTempFile::new().unwrap();
        let mut writer = AhrWriter::create(temp_file.path(), WriterConfig::default()).unwrap();
        writer
            .append_record(Record::Data(RecData::new(1, 0, b"pty output".to_vec())))
            .unwrap();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                2,
                7,
                EVENT_TAG_TOOL_EXECUTION,
                vec![b'x'; 128 * 1024],
            )))
            .unwrap();
        let session_payload =
            b"{\"type\":\"status\",\"status\":\"running\",\"timestamp\":3}".to_vec();
        let session_payload_len = session_payload.len();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                3,
                8,
                EVENT_TAG_SESSION_INFO,
                session_payload,
            )))
            .unwrap();
        writer.finalize().unwrap();

        let mut reader = AhrReader::new(temp_file.path()).unwrap();
        let mut seen = Vec::new();
        let count = reader
            .visit_agent_event_records(|ts_ns, event_idx, event_kind_tag, payload| {
                seen.push((ts_ns, event_idx, event_kind_tag, payload.len()));
                Ok(())
            })
            .unwrap();

        assert_eq!(count, 2);
        assert_eq!(
            seen,
            vec![
                (2, 7, EVENT_TAG_TOOL_EXECUTION, 128 * 1024),
                (3, 8, EVENT_TAG_SESSION_INFO, session_payload_len)
            ]
        );
    }
}

/// Where one complete block of an AHR stream lies, and what it holds.
///
/// Every block of an `AHRC` stream is compressed on its own, so a reader can
/// start at any block boundary: [`AhrReader::block_at`] finds a block from its
/// offset, [`AhrReader::read_block_records`] decodes only that block. A
/// consumer that follows a growing recording keeps the offset it reached and
/// reads only what was appended since, instead of decoding the whole file
/// again (`specs/Process-Memory-Bounds.md` PMB-AREQ1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AhrBlockSpan {
    /// Byte offset of the block's header in the stream.
    pub offset: u64,
    /// Byte offset just past the block's payload, where the next block starts.
    pub end: u64,
    /// The records the block holds, as its header states.
    pub record_count: u32,
    /// The header's `uncompressed_len`: what decoding the block allocates.
    uncompressed_len: u32,
    /// The header's `compressed_len`.
    compressed_len: u32,
    /// The header's format version ([`AHR_VERSION`] for every block written now).
    pub version: u16,
}

/// How many blocks this crate's readers decompressed (tests).
#[cfg(test)]
static DECOMPRESSED_BLOCKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Why [`AhrReader::agent_event_count_from_headers`] did not trust the block
/// headers' record counts: the stream is not the one shape that makes them the
/// count (every block of the current format, every record an agent event,
/// numbered from 0 with no gap or repeat, nothing after the last block).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderCountFallback {
    /// A block of a format version this build does not write.
    FormatVersion,
    /// Bytes follow the last complete block: a block cut short (its writer
    /// still appending it, or torn), which a full count reads to its own end.
    PartialTail,
    /// The first or the last block holds no record to check.
    EmptyEdgeBlock,
    /// The first block holds a record that is not an agent event.
    NonAgentFirst,
    /// The first block's lowest event index is not 0.
    OffsetStart,
    /// The last block holds a record that is not an agent event.
    NonAgentLast,
    /// The highest event index + 1 exceeds the records counted: indexes were
    /// skipped.
    SkippedIndexes,
    /// The highest event index + 1 is below the records counted: records that
    /// are not agent events, or indexes used twice.
    ExtraRecords,
}

impl HeaderCountFallback {
    /// The reason as a log field or metric label.
    pub fn label(self) -> &'static str {
        match self {
            Self::FormatVersion => "format_version",
            Self::PartialTail => "partial_tail",
            Self::EmptyEdgeBlock => "empty_edge_block",
            Self::NonAgentFirst => "non_agent_first",
            Self::OffsetStart => "offset_start",
            Self::NonAgentLast => "non_agent_last",
            Self::SkippedIndexes => "skipped_indexes",
            Self::ExtraRecords => "extra_records",
        }
    }
}

/// The lowest and highest event index of `records`, which must all be agent
/// events: `Err(true)` when one is not, `Err(false)` when there is none.
fn agent_event_index_range(records: &[Record]) -> Result<(u32, u32), bool> {
    let mut range = None::<(u32, u32)>;
    for record in records {
        let Record::AgentEvent(event) = record else {
            return Err(true);
        };
        range = Some(
            range.map_or((event.event_idx, event.event_idx), |(low, high)| {
                (low.min(event.event_idx), high.max(event.event_idx))
            }),
        );
    }
    range.ok_or(false)
}

impl<R: Read + Seek> AhrReader<R> {
    /// The block whose header starts at `offset`, if the whole block lies
    /// within the first `limit` bytes of the stream.
    ///
    /// `Ok(None)` means there is no complete block there yet: `offset` is at
    /// or past `limit`, or the block's header or payload is cut short because
    /// its writer is still appending it. A later call with a larger `limit`
    /// finds it. Only the header is read.
    pub fn block_at(&mut self, offset: u64, limit: u64) -> io::Result<Option<AhrBlockSpan>> {
        if offset >= limit {
            return Ok(None);
        }
        self.file.seek(SeekFrom::Start(offset))?;
        let header = match self.read_block_header() {
            Ok(header) => header,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        };
        let end = self.file.stream_position()? + u64::from(header.compressed_len);
        if end > limit {
            return Ok(None);
        }
        Ok(Some(AhrBlockSpan {
            offset,
            end,
            record_count: header.record_count,
            uncompressed_len: header.uncompressed_len,
            compressed_len: header.compressed_len,
            version: header.version,
        }))
    }

    /// Every complete block within the first `limit` bytes of the stream, in
    /// stream order, from the blocks' headers alone: each header is read and
    /// its payload seeked past, nothing is decompressed. A block cut short
    /// ends the list, as [`Self::block_at`] finds none there.
    pub fn block_spans(&mut self, limit: u64) -> io::Result<Vec<AhrBlockSpan>> {
        let mut spans = Vec::new();
        let mut offset = 0;
        while let Some(span) = self.block_at(offset, limit)? {
            offset = span.end;
            spans.push(span);
        }
        Ok(spans)
    }

    /// The number of agent-event records in a stream of `limit` bytes, from
    /// its block headers, decompressing only its first and last blocks to check
    /// that the headers' record counts are that number: every block of the
    /// current format, the blocks end exactly at `limit`, and the first and
    /// last blocks hold only agent events numbered from 0 to one less than
    /// the records counted. A stream written by one numbering of agent events
    /// alone (an `events.ahr`) meets all of it. `Ok(Err(reason))` when one
    /// check fails, and the caller counts in full
    /// ([`Self::visit_agent_event_records`]); an empty stream is 0.
    pub fn agent_event_count_from_headers(
        &mut self,
        limit: u64,
    ) -> io::Result<Result<usize, HeaderCountFallback>> {
        let spans = self.block_spans(limit)?;
        let (Some(first), Some(last)) = (spans.first().copied(), spans.last().copied()) else {
            return Ok(if limit == 0 {
                Ok(0)
            } else {
                Err(HeaderCountFallback::PartialTail)
            });
        };
        if last.end != limit {
            return Ok(Err(HeaderCountFallback::PartialTail));
        }
        if spans.iter().any(|span| span.version != AHR_VERSION) {
            return Ok(Err(HeaderCountFallback::FormatVersion));
        }
        let records: u64 = spans.iter().map(|span| u64::from(span.record_count)).sum();
        let first_records = self.read_block_records(&first)?;
        let (lowest, mut highest) = match agent_event_index_range(&first_records) {
            Ok(range) => range,
            Err(true) => return Ok(Err(HeaderCountFallback::NonAgentFirst)),
            Err(false) => return Ok(Err(HeaderCountFallback::EmptyEdgeBlock)),
        };
        if lowest != 0 {
            return Ok(Err(HeaderCountFallback::OffsetStart));
        }
        if last.offset != first.offset {
            drop(first_records);
            highest = match agent_event_index_range(&self.read_block_records(&last)?) {
                Ok((_, highest)) => highest,
                Err(true) => return Ok(Err(HeaderCountFallback::NonAgentLast)),
                Err(false) => return Ok(Err(HeaderCountFallback::EmptyEdgeBlock)),
            };
        }
        let numbered = u64::from(highest) + 1;
        Ok(match numbered.cmp(&records) {
            std::cmp::Ordering::Equal => Ok(usize::try_from(records).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "record count overflow")
            })?),
            std::cmp::Ordering::Greater => Err(HeaderCountFallback::SkippedIndexes),
            std::cmp::Ordering::Less => Err(HeaderCountFallback::ExtraRecords),
        })
    }

    /// Decode the records of `block`, a span [`Self::block_at`] returned for
    /// this stream. Fails when the block does not hold the number of records
    /// its header states.
    pub fn read_block_records(&mut self, block: &AhrBlockSpan) -> io::Result<Vec<Record>> {
        const FIELD: &str = "block record_count";
        let payload = block.end - u64::from(block.compressed_len);
        self.file.seek(SeekFrom::Start(payload))?;
        let compressed = read_stated(
            &mut self.file,
            "block compressed_len",
            u64::from(block.compressed_len),
        )?;
        let mut budget = self.budget;
        let decompressed = self.decompress_block(&compressed, block.uncompressed_len, &mut budget);
        self.budget = budget;
        let decompressed = decompressed?;
        drop(compressed);
        // The header's count reserves no more than the decoded bytes could
        // hold (no record is shorter than its header); the list grows as the
        // records parse, and a count they do not meet is refused below.
        let stated = u64::from(block.record_count);
        let mut records =
            counted_list(FIELD, stated, Some(decompressed.len()), REC_HEADER_WIRE_LEN)?;
        let mut offset = 0;
        while offset < decompressed.len() {
            let (record, consumed) = Record::parse_from_bytes(&decompressed[offset..])?;
            if consumed == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "record parser consumed zero bytes",
                ));
            }
            offset += consumed;
            push_counted(&mut records, record, FIELD, stated)?;
        }
        if records.len() != block.record_count as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "the block at {} states {} records and holds {}",
                    block.offset,
                    block.record_count,
                    records.len()
                ),
            ));
        }
        Ok(records)
    }
}

#[cfg(test)]
mod header_count_tests {
    use super::*;
    use crate::format::{EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecData};
    use crate::writer::{AhrWriter, WriterConfig};
    use std::sync::atomic::Ordering;

    /// One record of a test stream.
    #[derive(Clone, Copy)]
    enum Item {
        /// An agent event with this index.
        Agent(u32),
        /// A PTY data record (not an agent event).
        Data,
    }

    /// A stream at `path` with one block per entry of `blocks`.
    fn stream(path: &Path, blocks: &[Vec<Item>]) {
        let mut writer = AhrWriter::create(path, WriterConfig::default()).unwrap();
        let mut ts = 1_000;
        for block in blocks {
            for item in block {
                ts += 1;
                let record = match *item {
                    Item::Agent(index) => Record::AgentEvent(RecAgentEvent::new(
                        ts,
                        index,
                        EVENT_TAG_TOOL_EXECUTION,
                        format!(r#"{{"type":"log","message":"event {index}"}}"#).into_bytes(),
                    )),
                    Item::Data => Record::Data(RecData::new(ts, 0, b"pty bytes".to_vec())),
                };
                writer.append_record(record).unwrap();
            }
            writer.flush_current_block().unwrap();
        }
        writer.finalize().unwrap();
    }

    fn agents(indexes: std::ops::Range<u32>) -> Vec<Item> {
        indexes.map(Item::Agent).collect()
    }

    /// Today's count: every agent-event record, every block decoded.
    fn full_count(path: &Path) -> io::Result<usize> {
        AhrReader::new(path)?.visit_agent_event_records(|_, _, _, _| Ok(()))
    }

    fn header_count(path: &Path) -> io::Result<Result<usize, HeaderCountFallback>> {
        let len = std::fs::metadata(path)?.len();
        AhrReader::new(path)?.agent_event_count_from_headers(len)
    }

    /// The header count of every shape of stream (S3): the count itself where
    /// the headers are the count, the full count's figure; the fallback, and
    /// its reason, everywhere else.
    #[test]
    fn a_header_count_is_the_full_count_or_falls_back_with_its_reason() {
        use HeaderCountFallback as F;
        let tmp = tempfile::tempdir().unwrap();
        /// A case: its name, its blocks, and the count or the fallback it gives.
        type Case = (&'static str, Vec<Vec<Item>>, Result<usize, F>);
        let cases: Vec<Case> = vec![
            (
                "dense",
                vec![agents(0..50), agents(50..100), agents(100..150)],
                Ok(150),
            ),
            ("one block", vec![agents(0..10)], Ok(10)),
            (
                "gapped",
                vec![agents(0..50), agents(51..101)],
                Err(F::SkippedIndexes),
            ),
            (
                "repeated",
                vec![agents(0..50), agents(0..50)],
                Err(F::ExtraRecords),
            ),
            ("offset start", vec![agents(5..55)], Err(F::OffsetStart)),
            (
                "mixed (last block)",
                vec![agents(0..50), [agents(50..60), vec![Item::Data]].concat()],
                Err(F::NonAgentLast),
            ),
            (
                "mixed (first block), a clean last block",
                vec![[vec![Item::Data], agents(0..50)].concat(), agents(50..100)],
                Err(F::NonAgentFirst),
            ),
            (
                "mixed (a middle block), clean first and last blocks",
                vec![agents(0..50), vec![Item::Data, Item::Data], agents(50..100)],
                Err(F::ExtraRecords),
            ),
        ];
        for (case, blocks, expected) in cases {
            let path = tmp.path().join(format!("{}.ahr", case.replace([' ', '(', ')', ','], "-")));
            stream(&path, &blocks);
            let full = full_count(&path).unwrap();
            let counted = header_count(&path).unwrap();
            assert_eq!(
                counted, expected,
                "{case}: the count differs from the full count"
            );
            if let Ok(count) = counted {
                assert_eq!(count, full, "{case}: the count differs from the full count");
            }
        }

        // A block cut short at the end: the full count reads to its own end.
        let path = tmp.path().join("cut.ahr");
        stream(&path, &[agents(0..50), agents(50..100)]);
        let len = std::fs::metadata(&path).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len - 10)
            .unwrap();
        assert_eq!(
            header_count(&path).unwrap(),
            Err(F::PartialTail),
            "a cut last block"
        );

        // A block of another format version.
        let path = tmp.path().join("version.ahr");
        stream(&path, &[agents(0..50), agents(50..100)]);
        let second = {
            let len = std::fs::metadata(&path).unwrap().len();
            AhrReader::new(&path).unwrap().block_spans(len).unwrap()[1].offset
        };
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.seek(SeekFrom::Start(second + 4)).unwrap();
            file.write_all(&0_u16.to_le_bytes()).unwrap();
        }
        assert_eq!(
            header_count(&path).unwrap(),
            Err(F::FormatVersion),
            "an older format version"
        );

        // An empty stream.
        let path = tmp.path().join("empty.ahr");
        std::fs::write(&path, b"").unwrap();
        assert_eq!(header_count(&path).unwrap(), Ok(0));
        assert_eq!(full_count(&path).unwrap(), 0);
    }

    /// A dense stream of many blocks is counted with its first and last
    /// blocks decompressed and no other (S3); a stream of one block, with one.
    #[test]
    fn a_header_count_decompresses_only_the_first_and_last_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("dense.ahr");
        let blocks: Vec<Vec<Item>> =
            (0..20).map(|block| agents(block * 10..block * 10 + 10)).collect();
        stream(&path, &blocks);
        DECOMPRESSED_BLOCKS.store(0, Ordering::Relaxed);
        assert_eq!(header_count(&path).unwrap(), Ok(200));
        let decompressed = DECOMPRESSED_BLOCKS.load(Ordering::Relaxed);
        assert_eq!(
            decompressed, 2,
            "decompressed {decompressed} blocks to count a dense recording"
        );

        let path = tmp.path().join("single.ahr");
        stream(&path, &[agents(0..10)]);
        DECOMPRESSED_BLOCKS.store(0, Ordering::Relaxed);
        assert_eq!(header_count(&path).unwrap(), Ok(10));
        assert_eq!(
            DECOMPRESSED_BLOCKS.load(Ordering::Relaxed),
            1,
            "a single block is decoded once"
        );
    }

    /// The span walk lists the blocks [`AhrReader::block_at`] finds one by
    /// one, stops at a block cut short, and decompresses nothing (S3).
    #[test]
    fn block_spans_list_the_complete_blocks_from_their_headers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("spans.ahr");
        stream(&path, &[agents(0..5), agents(5..10), agents(10..15)]);
        let len = std::fs::metadata(&path).unwrap().len();
        DECOMPRESSED_BLOCKS.store(0, Ordering::Relaxed);
        let spans = AhrReader::new(&path).unwrap().block_spans(len).unwrap();
        assert_eq!(
            DECOMPRESSED_BLOCKS.load(Ordering::Relaxed),
            0,
            "nothing decompressed"
        );
        let mut reader = AhrReader::new(&path).unwrap();
        let mut one_by_one = Vec::new();
        let mut offset = 0;
        while let Some(span) = reader.block_at(offset, len).unwrap() {
            offset = span.end;
            one_by_one.push(span);
        }
        assert_eq!(spans, one_by_one);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans.iter().map(|span| span.record_count).sum::<u32>(), 15);
        let cut = AhrReader::new(&path).unwrap().block_spans(len - 10).unwrap();
        assert_eq!(cut, spans[..2], "a block cut short ends the list");
    }
}
