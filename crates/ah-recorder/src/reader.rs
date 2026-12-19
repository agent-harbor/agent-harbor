// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AHR file reader for replay functionality
//
// Reads compressed AHR blocks, decompresses them, and yields individual records
// for replay or analysis.

use crate::format::{
    AHR_MAGIC, AHR_VERSION, AhrBlockHeader, BLOCK_HEADER_SIZE, REC_AGENT_EVENT, RecHeader, Record,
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
}

impl AhrReader<BufReader<File>> {
    /// Create a new AHR reader for the given file path
    pub fn new<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path)?;
        let file = BufReader::new(file);
        Ok(Self { file })
    }
}

impl<R: Read> AhrReader<R> {
    /// Create an AHR reader over an arbitrary byte source already positioned at
    /// the start of an `AHRC` block stream (e.g. an in-memory `Cursor` of an
    /// unsealed recording). Legacy file reads use [`AhrReader::new`].
    pub fn from_reader(reader: R) -> Self {
        Self { file: reader }
    }

    /// Read all timeline events from the AHR file in physical file order.
    ///
    /// Snapshot records may be appended after PTY data that follows their
    /// `pty_byte_offset`. Consumers reconstructing terminal state must use
    /// [`crate::replay_ahr_file`] or pass these events to
    /// [`crate::replay_ahr_events`] to obtain logical PTY replay order.
    pub fn read_all_events(&mut self) -> io::Result<Vec<AhrEvent>> {
        let mut events = Vec::new();

        while let Some(block_events) = self.read_next_block()? {
            events.extend(block_events);
        }

        Ok(events)
    }

    /// Read all raw records from the AHR file in file order.
    ///
    /// Unlike [`read_all_events`], this does NOT convert records to the
    /// higher-level `AhrEvent` model — every record (including snapshot
    /// blobs, manifests, marks, …) is returned verbatim. This is the
    /// shape SC8's in-VM uploader uses to forward records to the host
    /// over `POST /api/v1/sessions/{id}/recording/append`.
    pub fn read_all_records(&mut self) -> io::Result<Vec<Record>> {
        let mut records = Vec::new();
        loop {
            match self.read_block_header() {
                Ok(header) => {
                    let mut compressed = vec![0u8; header.compressed_len as usize];
                    self.file.read_exact(&mut compressed)?;
                    let decompressed =
                        self.decompress_block(&compressed, header.uncompressed_len as usize)?;
                    let mut offset = 0;
                    while offset < decompressed.len() {
                        let (record, consumed) = Record::parse_from_bytes(&decompressed[offset..])?;
                        offset += consumed;
                        records.push(record);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            }
        }
        Ok(records)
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
        let mut count = 0;
        loop {
            match self.read_block_header() {
                Ok(header) => {
                    let mut compressed = vec![0u8; header.compressed_len as usize];
                    self.file.read_exact(&mut compressed)?;
                    let decompressed =
                        self.decompress_block(&compressed, header.uncompressed_len as usize)?;
                    count += self.visit_agent_event_records_in_block(&decompressed, &mut visit)?;
                }
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            }
        }
        Ok(count)
    }

    /// Read the next block and return all events from it
    pub fn read_next_block(&mut self) -> io::Result<Option<Vec<AhrEvent>>> {
        // Try to read the next block header
        match self.read_block_header() {
            Ok(header) => {
                let events = self.read_block_events(&header)?;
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
    fn read_block_events(&mut self, header: &AhrBlockHeader) -> io::Result<Vec<AhrEvent>> {
        // Read the compressed payload
        let mut compressed_data = vec![0u8; header.compressed_len as usize];
        self.file.read_exact(&mut compressed_data)?;

        // Decompress the data
        let decompressed =
            self.decompress_block(&compressed_data, header.uncompressed_len as usize)?;

        // Parse records from decompressed data
        self.parse_records(&decompressed)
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

    /// Decompress a block's data
    fn decompress_block(&self, compressed: &[u8], expected_len: usize) -> io::Result<Vec<u8>> {
        #[cfg(test)]
        DECOMPRESSED_BLOCKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // use std::io::Write; // Unused
        let mut decompressed = Vec::with_capacity(expected_len);

        // Create Brotli decoder
        let mut decoder = brotli::Decompressor::new(compressed, 4096);

        // Read all decompressed data
        io::copy(&mut decoder, &mut decompressed)?;

        if decompressed.len() != expected_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Decompressed size mismatch: expected {}, got {}",
                    expected_len,
                    decompressed.len()
                ),
            ));
        }

        Ok(decompressed)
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
        let payload = block.end - u64::from(block.compressed_len);
        self.file.seek(SeekFrom::Start(payload))?;
        let mut compressed = vec![0u8; block.compressed_len as usize];
        self.file.read_exact(&mut compressed)?;
        let decompressed = self.decompress_block(&compressed, block.uncompressed_len as usize)?;
        drop(compressed);
        parse_block_records(&decompressed, block.record_count, block.offset)
    }

    /// Visit the complete blocks at the end of a stream of `len` bytes, the
    /// newest first, each as its decoded records in stream order, until
    /// `visit` breaks, the first block has been visited, or `budget` is spent
    /// (`specs/ah-agent-record.md` § 5.1.4 "Reading from the end").
    ///
    /// Blocks are chained only forward (each header states its own length),
    /// so the walk finds the block that ends at a known boundary by its
    /// header: a position in the window holding the block magic whose header
    /// fields are those this format writes and whose `compressed_len` ends the
    /// block exactly at the boundary. A stream that ends in a block cut short
    /// starts the walk where that block starts. Every block visited is
    /// decoded and checked against its record count, as a forward read does;
    /// one that fails is an error.
    ///
    /// Reads at most `budget.file_bytes` of the stream and decodes at most
    /// `budget.decoded_bytes`, however long the stream is.
    pub fn visit_blocks_from_end(
        &mut self,
        len: u64,
        budget: TailReadBudget,
        mut visit: impl FnMut(Vec<Record>) -> io::Result<std::ops::ControlFlow<()>>,
    ) -> io::Result<TailVisitEnd> {
        if len == 0 {
            return Ok(TailVisitEnd::ReachedStart);
        }
        let window_start = len.saturating_sub(budget.file_bytes);
        let window_len = usize::try_from(len - window_start).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the tail window does not fit in memory",
            )
        })?;
        self.file.seek(SeekFrom::Start(window_start))?;
        let mut window = vec![0u8; window_len];
        self.file.read_exact(&mut window)?;
        let walk = TailWalk::new(&window, window_start);

        // The block that ends at the end of the stream; failing that, the
        // stream ends in a block cut short, and the walk starts where that
        // block starts: at the latest magic where a complete block ends.
        let mut boundary = len;
        let mut cursor = walk.candidates.len();
        let mut found = walk.block_ending_at(boundary, &mut cursor);
        if found.is_none() {
            for &torn in walk.candidates.iter().rev().take(TORN_TAIL_TRIES) {
                let mut torn_cursor = walk.candidates.partition_point(|&at| at < torn);
                if let Some(block) = walk.block_ending_at(torn, &mut torn_cursor) {
                    boundary = torn;
                    cursor = torn_cursor;
                    found = Some(block);
                    break;
                }
            }
        }
        let mut decoded = 0u64;
        loop {
            let Some((offset, header)) = found else {
                // No block ends at `boundary` within the window: it starts
                // before the window, or the stream cannot be walked back.
                return Ok(if window_start > 0 {
                    TailVisitEnd::BudgetSpent
                } else {
                    TailVisitEnd::NoChain
                });
            };
            decoded = decoded.saturating_add(u64::from(header.uncompressed_len));
            if decoded > budget.decoded_bytes {
                return Ok(TailVisitEnd::BudgetSpent);
            }
            // Both lie within the window: `offset` is a candidate in it, and
            // `boundary` is the window's end or an earlier block's offset.
            let payload_start = (offset - window_start) as usize + BLOCK_HEADER_WIRE_SIZE;
            let payload_end = (boundary - window_start) as usize;
            let decompressed = self.decompress_block(
                &window[payload_start..payload_end],
                header.uncompressed_len as usize,
            )?;
            let records = parse_block_records(&decompressed, header.record_count, offset)?;
            drop(decompressed);
            if visit(records)?.is_break() {
                return Ok(TailVisitEnd::Stopped);
            }
            boundary = offset;
            if boundary == 0 {
                return Ok(TailVisitEnd::ReachedStart);
            }
            found = walk.block_ending_at(boundary, &mut cursor);
        }
    }
}

/// The records of a decoded block segment, checked against the
/// `record_count` its header states. `offset` names the block in errors.
fn parse_block_records(segment: &[u8], record_count: u32, offset: u64) -> io::Result<Vec<Record>> {
    let mut records = Vec::with_capacity(record_count as usize);
    let mut at = 0;
    while at < segment.len() {
        let (record, consumed) = Record::parse_from_bytes(&segment[at..])?;
        if consumed == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "record parser consumed zero bytes",
            ));
        }
        at += consumed;
        records.push(record);
    }
    if records.len() != record_count as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the block at {offset} states {record_count} records and holds {}",
                records.len()
            ),
        ));
    }
    Ok(records)
}

/// How much of a stream's end [`AhrReader::visit_blocks_from_end`] may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailReadBudget {
    /// The bytes at the end of the stream read, at most: the window the
    /// blocks are found in.
    pub file_bytes: u64,
    /// The bytes decoded, at most: the sum of the visited blocks'
    /// `uncompressed_len`.
    pub decoded_bytes: u64,
}

/// Why [`AhrReader::visit_blocks_from_end`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailVisitEnd {
    /// The visitor asked to stop.
    Stopped,
    /// Every complete block of the stream was visited, back to its first.
    ReachedStart,
    /// The next block back lies beyond the budget: it starts before the
    /// window, or decoding it would exceed the decoded bytes allowed.
    BudgetSpent,
    /// No block ends where the walk needs one, in a window that starts at the
    /// start of the stream: not a block stream that can be walked back
    /// (damaged, sealed in an envelope, or not AHR).
    NoChain,
}

/// How many magic positions closest to the end are tried as the start of a
/// block cut short ([`AhrReader::visit_blocks_from_end`]). A torn block's
/// header is the latest magic in the file unless its payload holds the magic
/// by chance, so a few tries find it, and a window full of magic bytes cannot
/// make the search quadratic.
const TORN_TAIL_TRIES: usize = 16;

/// The bytes a block header's fields occupy in the stream. The header's
/// `header_len` states the aligned C structure's size ([`BLOCK_HEADER_SIZE`],
/// 48), while its fields are encoded in 44 bytes, after which the payload
/// starts (`AhrBlockHeader::write_to`; the writer's tail recovery reads it the
/// same way).
const BLOCK_HEADER_WIRE_SIZE: usize = 44;

/// The block boundaries a window at the end of a stream may hold.
struct TailWalk<'a> {
    window: &'a [u8],
    /// The stream offset of `window[0]`.
    start: u64,
    /// The stream offsets in the window that hold the block magic, ascending.
    candidates: Vec<u64>,
}

impl<'a> TailWalk<'a> {
    fn new(window: &'a [u8], start: u64) -> Self {
        let magic = AHR_MAGIC.to_le_bytes();
        let candidates = window
            .windows(magic.len())
            .enumerate()
            .filter(|(_, bytes)| *bytes == magic)
            .map(|(at, _)| start + at as u64)
            .collect();
        Self {
            window,
            start,
            candidates,
        }
    }

    /// The header at stream offset `at`, when it lies whole in the window
    /// and its fields are those of a block this format writes: a supported
    /// version, the stated header length of 48, no flag but `is_last_block`, and
    /// zero reserved bytes.
    fn header_at(&self, at: u64) -> Option<AhrBlockHeader> {
        let from = usize::try_from(at.checked_sub(self.start)?).ok()?;
        let bytes = self.window.get(from..from.checked_add(BLOCK_HEADER_WIRE_SIZE)?)?;
        let header = AhrBlockHeader::read_from(bytes).ok()?;
        let valid = (1..=AHR_VERSION).contains(&header.version)
            && usize::from(header.header_len) == BLOCK_HEADER_SIZE
            && header.flags & !0x01 == 0
            && header.reserved == [0; 7];
        valid.then_some(header)
    }

    /// The block that ends exactly at `boundary`: the latest candidate below
    /// `cursor` whose header is valid and whose payload ends there. Candidates
    /// passed over are inside the block found (or there is none), so the
    /// next, earlier boundary resumes from where this search stopped.
    fn block_ending_at(&self, boundary: u64, cursor: &mut usize) -> Option<(u64, AhrBlockHeader)> {
        while *cursor > 0 {
            *cursor -= 1;
            let at = self.candidates[*cursor];
            if at >= boundary {
                continue;
            }
            let Some(header) = self.header_at(at) else {
                continue;
            };
            let end = at + BLOCK_HEADER_WIRE_SIZE as u64 + u64::from(header.compressed_len);
            if end == boundary {
                return Some((at, header));
            }
        }
        None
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

/// Walking a stream back from its end
/// (`specs/ah-agent-record.md` § 5.1.4 "Reading from the end").
#[cfg(test)]
mod tail_walk_tests {
    use super::*;
    use crate::format::{EVENT_TAG_TOOL_EXECUTION, RecAgentEvent};
    use crate::writer::{AhrWriter, WriterConfig};
    use std::ops::ControlFlow;
    use std::sync::atomic::Ordering;

    /// A stream at `path` with `blocks` blocks of `per_block` agent events,
    /// numbered in order across the stream.
    fn stream(path: &Path, blocks: u32, per_block: u32) {
        let mut writer = AhrWriter::create(path, WriterConfig::default()).unwrap();
        for index in 0..blocks * per_block {
            writer
                .append_record(Record::AgentEvent(RecAgentEvent::new(
                    1_000 + u64::from(index),
                    index,
                    EVENT_TAG_TOOL_EXECUTION,
                    format!("event {index}").into_bytes(),
                )))
                .unwrap();
            if (index + 1) % per_block == 0 {
                writer.flush_current_block().unwrap();
            }
        }
        writer.finalize().unwrap();
    }

    fn indexes(records: &[Record]) -> Vec<u32> {
        records
            .iter()
            .filter_map(|record| match record {
                Record::AgentEvent(event) => Some(event.event_idx),
                _ => None,
            })
            .collect()
    }

    const UNBOUNDED: TailReadBudget = TailReadBudget {
        file_bytes: u64::MAX,
        decoded_bytes: u64::MAX,
    };

    /// Walk `bytes` back from its end, collecting every visited block's
    /// event indexes until `stop_after` blocks.
    fn walk(
        path: &Path,
        len: u64,
        budget: TailReadBudget,
        stop_after: usize,
    ) -> (Vec<Vec<u32>>, TailVisitEnd) {
        let mut seen = Vec::new();
        let end = AhrReader::new(path)
            .unwrap()
            .visit_blocks_from_end(len, budget, |records| {
                seen.push(indexes(&records));
                Ok(if seen.len() == stop_after {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                })
            })
            .unwrap();
        (seen, end)
    }

    /// The walk visits exactly the blocks a forward read holds, newest first,
    /// and says when it reached the first one or was told to stop.
    #[test]
    fn the_walk_visits_every_block_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.ahr");
        stream(&path, 6, 5);
        let len = std::fs::metadata(&path).unwrap().len();
        let (seen, end) = walk(&path, len, UNBOUNDED, usize::MAX);
        assert_eq!(end, TailVisitEnd::ReachedStart);
        let expected: Vec<Vec<u32>> =
            (0..6).rev().map(|block| (block * 5..block * 5 + 5).collect()).collect();
        assert_eq!(seen, expected);

        let (seen, end) = walk(&path, len, UNBOUNDED, 2);
        assert_eq!(end, TailVisitEnd::Stopped);
        assert_eq!(seen, expected[..2]);
    }

    /// The walk reads only its window and decodes only within its budget:
    /// a block before the window, or one past the decoded budget, ends it as
    /// spent, and nothing beyond what it visited is decompressed.
    #[test]
    fn the_walk_stays_within_its_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.ahr");
        stream(&path, 50, 20);
        let len = std::fs::metadata(&path).unwrap().len();
        let spans = AhrReader::new(&path).unwrap().block_spans(len).unwrap();
        let last_three = len - spans[spans.len() - 3].offset;
        DECOMPRESSED_BLOCKS.store(0, Ordering::Relaxed);
        let (seen, end) = walk(
            &path,
            len,
            TailReadBudget {
                file_bytes: last_three + 10,
                decoded_bytes: u64::MAX,
            },
            usize::MAX,
        );
        assert_eq!(end, TailVisitEnd::BudgetSpent);
        assert_eq!(seen.len(), 3, "the three blocks inside the window");
        assert_eq!(DECOMPRESSED_BLOCKS.load(Ordering::Relaxed), 3);

        // Exactly the last two blocks' decoded size: the third is past it.
        let last_two: u64 = spans[spans.len() - 2..]
            .iter()
            .map(|span| u64::from(span.uncompressed_len))
            .sum();
        let (seen, end) = walk(
            &path,
            len,
            TailReadBudget {
                file_bytes: u64::MAX,
                decoded_bytes: last_two,
            },
            usize::MAX,
        );
        assert_eq!(end, TailVisitEnd::BudgetSpent);
        assert_eq!(seen.len(), 2);
    }

    /// A stream that ends in a block cut short (cut in its payload or in its
    /// header) is walked from the last complete block, as a forward read
    /// stops before the cut block.
    #[test]
    fn a_block_cut_short_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.ahr");
        stream(&path, 4, 5);
        let whole = std::fs::read(&path).unwrap();
        let spans = AhrReader::new(&path).unwrap().block_spans(whole.len() as u64).unwrap();
        let last = spans[3];
        for cut in [last.offset + 20, last.end - 3] {
            std::fs::write(&path, &whole[..cut as usize]).unwrap();
            let (seen, end) = walk(&path, cut, UNBOUNDED, usize::MAX);
            assert_eq!(end, TailVisitEnd::ReachedStart, "cut at {cut}");
            assert_eq!(seen.len(), 3, "cut at {cut}");
            assert_eq!(seen[0], (10..15).collect::<Vec<_>>(), "cut at {cut}");
        }
    }

    /// Bytes that are not a block stream (a sealed envelope, damage) give no
    /// walk at all; an empty stream has been walked whole.
    #[test]
    fn a_stream_without_a_block_chain_is_not_walked() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.ahr");
        std::fs::write(&path, b"AHRE\x01 not a block stream at all").unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        let (seen, end) = walk(&path, len, UNBOUNDED, usize::MAX);
        assert_eq!(end, TailVisitEnd::NoChain);
        assert!(seen.is_empty());
        let (_, end) = walk(&path, 0, UNBOUNDED, usize::MAX);
        assert_eq!(end, TailVisitEnd::ReachedStart);
    }
}
